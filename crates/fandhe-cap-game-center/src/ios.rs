//! iOS のサインイン実装（GameKit）。`ios/fandhe_ios_game_center.m` の開始を C ABI で呼び、結果を受け口で受ける。
//! `driver` の dispatch から呼ばれ、契約は `contract`。戻りコードの写像 [`result_from_code`] と
//! 要求のまとめ役 [`Coordinator`] はホストでも試験できるよう、モジュールは `cfg(any(ios, test))`。
//!
//! - 前提: App ID に Game Center の capability を付けたプロファイルで署名し、App Store Connect にアプリがある。
//!   無ければ GameKit が `GKErrorGameUnrecognized` を返し `NotConfigured` になる
//! - entitlement `com.apple.developer.game-center` は `Cargo.toml` の宣言から生成側が載せる

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::error::GameCenterError;

/// `.m` の「未サインイン」。期限切れもこれで返す（`contract` の doc）。
const CODE_NOT_SIGNED_IN: i32 = 2;

/// `.m` の「その他の失敗」。main thread からの呼び出しもこれで返す。
const CODE_INTERNAL: i32 = 5;

/// 待ちの上限。`Condvar` の期限計算が桁あふれしない範囲に抑える。
const MAX_WAIT: Duration = Duration::from_secs(u32::MAX as u64);

/// `.m` の戻りコードを契約の結果へ写す唯一の箇所。未知のコードは `Internal` に倒し成功を作らない。
pub(crate) fn result_from_code(code: i32) -> Result<(), GameCenterError> {
    match code {
        0 => Ok(()),
        1 => Err(GameCenterError::Unsupported),
        2 => Err(GameCenterError::NotSignedIn),
        3 => Err(GameCenterError::NotConfigured),
        4 => Err(GameCenterError::Restricted),
        _ => Err(GameCenterError::Internal),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// サインイン 1 回分。待つ側はそれぞれ `Arc` を持ち、差し替え後も自分の結果を読める。
struct Flight {
    id: u64,
    state: Mutex<FlightState>,
    done: Condvar,
}

struct FlightState {
    waiters: usize,
    phase: Phase,
}

/// 要求の状態（`contract` の「同時の呼び出しと状態」）。移るのは「待ち → 開始済み → 完了」、
/// 画面の表示の間の「開始済み → 表示中 → 開始済み・完了」、全員期限切れの「待ち・開始済み → 期限切れ」だけ。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Waiting,
    Started,
    /// main queue で画面を出している間。完了・期限切れへ移さず、届いた OS の結果（最後の 1 つ）を持つだけ。
    Presenting(Option<i32>),
    /// 結果と確定した時刻。各呼び出しは自分の期限と `at` を比べる。
    Done {
        code: i32,
        at: Instant,
    },
    Expired,
}

/// 進行中のサインインをプロセス内で 1 つにまとめる（`authenticateHandler` がプロセスに 1 つのため）。
///
/// - 進行中（待ち・開始済み・表示中）に呼ばれたら新しく始めず、同じ結果を自分の期限まで待つ
/// - 状態の判定と遷移（開始・表示・完了・期限切れ）はどれも同じ要求のロックの中で 1 回で行う
pub(crate) struct Coordinator {
    next_id: AtomicU64,
    current: Mutex<Option<Arc<Flight>>>,
}

impl Coordinator {
    pub(crate) const fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            current: Mutex::new(None),
        }
    }

    /// サインインを待ち、`.m` の戻りコードを返す。`timeout` 以内に戻る。
    /// - `on_main_thread`: 真なら要求に加わらず 5 を返す（待つと main を塞ぎ、ほかの呼び出しも巻き込む）
    /// - `start`: 新しく要求を作ったときだけ id を受けて呼ばれ、開始を積む
    pub(crate) fn sign_in(
        &self,
        timeout: Duration,
        on_main_thread: bool,
        start: impl FnOnce(u64),
    ) -> i32 {
        if on_main_thread {
            return CODE_INTERNAL;
        }
        let began = Instant::now();
        let (flight, is_new) = self.join_or_create();
        if is_new {
            start(flight.id);
        }
        let (state, _) = flight
            .done
            .wait_timeout_while(lock(&flight.state), timeout.min(MAX_WAIT), |s| {
                !matches!(s.phase, Phase::Done { .. })
            })
            .unwrap_or_else(PoisonError::into_inner);
        // 表示中は期限切れも完了も確定しない。main での表示 1 回が終わるまで待つ（`contract` の「表示」）。
        let mut state = flight
            .done
            .wait_while(state, |s| matches!(s.phase, Phase::Presenting(_)))
            .unwrap_or_else(PoisonError::into_inner);
        state.waiters -= 1;
        match state.phase {
            // 期限は呼び出しの開始から数え、確定の時点と比べる。期限後の成功は返さない。
            Phase::Done { code, at } if at.saturating_duration_since(began) <= timeout => code,
            Phase::Done { .. } => CODE_NOT_SIGNED_IN,
            _ => {
                if state.waiters == 0 {
                    state.phase = Phase::Expired;
                }
                CODE_NOT_SIGNED_IN
            }
        }
    }

    fn join_or_create(&self) -> (Arc<Flight>, bool) {
        let mut current = lock(&self.current);
        if let Some(flight) = current.as_ref() {
            let mut state = lock(&flight.state);
            if matches!(
                state.phase,
                Phase::Waiting | Phase::Started | Phase::Presenting(_)
            ) {
                state.waiters += 1;
                return (Arc::clone(flight), false);
            }
        }
        let flight = Arc::new(Flight {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(FlightState {
                waiters: 1,
                phase: Phase::Waiting,
            }),
            done: Condvar::new(),
        });
        *current = Some(Arc::clone(&flight));
        (flight, true)
    }

    /// 要求 `id` の状態を同じロックの中で `f` に渡す。古い id は `false`。移したら待つ側を起こす。
    fn with_phase(&self, id: u64, f: impl FnOnce(&mut Phase) -> bool) -> bool {
        let current = lock(&self.current);
        let Some(flight) = current.as_ref().filter(|f| f.id == id) else {
            return false;
        };
        let mut state = lock(&flight.state);
        let moved = f(&mut state.phase);
        if moved {
            flight.done.notify_all();
        }
        moved
    }

    /// 「待ち → 開始済み」へ移せたときだけ真。`.m` は真のときだけ OS のサインインを始める。
    pub(crate) fn try_begin(&self, id: u64) -> bool {
        self.with_phase(id, |p| {
            let ok = *p == Phase::Waiting;
            if ok {
                *p = Phase::Started;
            }
            ok
        })
    }

    /// 「開始済み → 表示中」へ移せたときだけ真。`.m` は真のときだけ画面を出し、出した後に [`Self::end_present`] を呼ぶ。
    /// main thread 以外は偽（UIKit の表示は main queue だけ）。
    pub(crate) fn try_present(&self, id: u64, on_main_thread: bool) -> bool {
        on_main_thread
            && self.with_phase(id, |p| {
                let ok = *p == Phase::Started;
                if ok {
                    *p = Phase::Presenting(None);
                }
                ok
            })
    }

    /// 表示を終えた。保留した結果があれば今の時刻で確定し、無ければ出せたら「開始済み」へ戻して OS の結果を待ち、
    /// 出せなかったら未サインインで確定する。
    pub(crate) fn end_present(&self, id: u64, presented: bool) {
        self.with_phase(id, |p| {
            let Phase::Presenting(pending) = *p else {
                return false;
            };
            *p = match pending {
                Some(code) => done(code),
                None if presented => Phase::Started,
                None => done(CODE_NOT_SIGNED_IN),
            };
            true
        });
    }

    /// 「開始済み → 完了」。表示中は結果を保留する。それ以外（期限切れ・完了済み・古い id）の結果は捨てる。
    pub(crate) fn finish(&self, id: u64, code: i32) {
        self.with_phase(id, |p| match *p {
            Phase::Started => {
                *p = done(code);
                true
            }
            Phase::Presenting(_) => {
                *p = Phase::Presenting(Some(code));
                true
            }
            _ => false,
        });
    }
}

fn done(code: i32) -> Phase {
    Phase::Done {
        code,
        at: Instant::now(),
    }
}

#[cfg(target_os = "ios")]
static COORDINATOR: Coordinator = Coordinator::new();

#[cfg(target_os = "ios")]
mod ffi {
    // SAFETY: `ios/fandhe_ios_game_center.m`（`build.rs` が iOS でだけコンパイルする）が定義する C ABI。契約は `.m` 冒頭。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_game_center_start(request_id: u64);
    }

    #[allow(unsafe_code)]
    pub(super) fn start(request_id: u64) {
        // SAFETY: 値の引数だけで、`.m` はポインタを受け取らず保持しない。
        unsafe { fandhe_ios_game_center_start(request_id) }
    }
}

/// `.m` が OS のサインインを始める直前に呼ぶ受け口（main queue 上）。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
// SAFETY: 記号名は `fandhe_rust_game_center_` 接頭辞でこの crate にだけ定義し、ほかの記号と衝突しない。
// C ABI の引数・戻り値は値型だけでポインタを受けず、中身はロックを短く取るだけで panic しない。
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_game_center_try_begin(request_id: u64) -> bool {
    COORDINATOR.try_begin(request_id)
}

/// `.m` が画面を出す直前に呼ぶ受け口（main queue 上）。main thread 以外からは偽。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
// SAFETY: 記号名は `fandhe_rust_game_center_` 接頭辞でこの crate にだけ定義し、ほかの記号と衝突しない。
// C ABI の引数・戻り値は値型だけでポインタを受けず、中身はロックを短く取るだけで panic しない。
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_game_center_try_present(request_id: u64) -> bool {
    COORDINATOR.try_present(request_id, fandhe_platform_apple::is_main_thread())
}

/// `.m` が画面を出し終えた（`presented` は出せたか）ときの受け口（main queue 上）。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
// SAFETY: 記号名は `fandhe_rust_game_center_` 接頭辞でこの crate にだけ定義し、ほかの記号と衝突しない。
// C ABI の引数・戻り値は値型だけでポインタを受けず、中身はロックを短く取るだけで panic しない。
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_game_center_end_present(request_id: u64, presented: bool) {
    COORDINATOR.end_present(request_id, presented);
}

/// `.m` が結果を確定したときの受け口（`authenticateHandler` から。main 以外のスレッドもある）。待つ側は `Condvar` で起きる。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
// SAFETY: 記号名は `fandhe_rust_game_center_` 接頭辞でこの crate にだけ定義し、ほかの記号と衝突しない。
// C ABI の引数・戻り値は値型だけでポインタを受けず、中身はロックを短く取るだけで panic しない。
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_game_center_finish(request_id: u64, code: i32) {
    COORDINATOR.finish(request_id, code);
}

#[cfg(target_os = "ios")]
struct IosGameCenter;

#[cfg(target_os = "ios")]
impl crate::contract::GameCenter for IosGameCenter {
    fn sign_in(&self, timeout: Duration) -> Result<(), GameCenterError> {
        result_from_code(COORDINATOR.sign_in(
            timeout,
            fandhe_platform_apple::is_main_thread(),
            ffi::start,
        ))
    }
}

/// iOS の実装を返す（`driver` の dispatch から呼ばれる）。
#[cfg(target_os = "ios")]
pub(crate) fn implementation() -> std::sync::Arc<dyn crate::contract::GameCenter> {
    std::sync::Arc::new(IosGameCenter)
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Instant;

    use super::*;

    /// 条件が成り立つまで待つ（成り立たないまま 5 秒たてば失敗）。
    fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond() {
            assert!(Instant::now() < deadline, "{what} にならない");
            thread::yield_now();
        }
    }

    fn waiters(c: &Coordinator) -> usize {
        lock(&c.current)
            .as_ref()
            .map_or(0, |f| lock(&f.state).waiters)
    }

    #[test]
    fn code_table() {
        assert_eq!(result_from_code(0), Ok(()));
        assert_eq!(result_from_code(1), Err(GameCenterError::Unsupported));
        assert_eq!(result_from_code(2), Err(GameCenterError::NotSignedIn));
        assert_eq!(result_from_code(3), Err(GameCenterError::NotConfigured));
        assert_eq!(result_from_code(4), Err(GameCenterError::Restricted));
        for code in [5, 6, -1, i32::MAX] {
            assert_eq!(result_from_code(code), Err(GameCenterError::Internal));
        }
    }

    /// 要求を 1 つ作って開始の id を返す（呼び出しは `timeout` で抜ける）。
    fn spawn_call(c: &Arc<Coordinator>, timeout: Duration) -> thread::JoinHandle<i32> {
        let c = Arc::clone(c);
        thread::spawn(move || c.sign_in(timeout, false, |_| {}))
    }

    fn current_id(c: &Coordinator) -> u64 {
        lock(&c.current).as_ref().map(|f| f.id).expect("進行中")
    }

    #[test]
    fn expired_request_is_never_started_afterwards() {
        let c = Coordinator::new();
        let mut queued = None;
        assert_eq!(
            c.sign_in(Duration::ZERO, false, |id| queued = Some(id)),
            CODE_NOT_SIGNED_IN
        );
        // main へ積んだ開始が期限切れの確定の後に走っても、開始しない。
        let id = queued.expect("開始を積む");
        assert!(!c.try_begin(id));
        // 遅れて届いた結果は捨て、次の呼び出しは新しく始める。
        c.finish(id, 0);
        let mut next = None;
        c.sign_in(Duration::ZERO, false, |id| next = Some(id));
        assert!(next.is_some_and(|n| n != id));
    }

    #[test]
    fn os_result_before_deadline_is_returned_as_is() {
        // 未サインイン（閉じた・拒否）・非対応は、期限を待たずにその結果で確定する。
        for (code, want) in [
            (CODE_NOT_SIGNED_IN, GameCenterError::NotSignedIn),
            (1, GameCenterError::Unsupported),
        ] {
            let c = Coordinator::new();
            let got = c.sign_in(Duration::from_secs(30), false, |id| {
                assert!(c.try_begin(id));
                c.finish(id, code);
            });
            assert_eq!(result_from_code(got), Err(want));
            let phase = lock(&c.current).as_ref().map(|f| lock(&f.state).phase);
            assert!(
                matches!(phase, Some(Phase::Done { code: c, .. }) if c == code),
                "期限切れではなく OS の結果"
            );
        }
    }

    #[test]
    fn expiry_after_start_discards_the_result() {
        let c = Arc::new(Coordinator::new());
        let call = spawn_call(&c, Duration::from_millis(10));
        wait_until("1 人目が待つ", || waiters(&c) == 1);
        let id = current_id(&c);
        assert!(c.try_begin(id));
        assert_eq!(call.join().expect("期限切れ"), CODE_NOT_SIGNED_IN);
        // 開始済みの後に期限が切れたら、遅れて届いた結果は捨てる。
        c.finish(id, 0);
        assert!(
            lock(&c.current)
                .as_ref()
                .is_some_and(|f| lock(&f.state).phase == Phase::Expired)
        );
    }

    #[test]
    fn concurrent_calls_share_one_start_and_one_result() {
        let c = Arc::new(Coordinator::new());
        let starts = Arc::new(Mutex::new(Vec::new()));
        let call = || {
            let (c, starts) = (Arc::clone(&c), Arc::clone(&starts));
            thread::spawn(move || {
                c.sign_in(Duration::from_secs(30), false, |id| lock(&starts).push(id))
            })
        };
        let first = call();
        wait_until("1 人目が待つ", || waiters(&c) == 1);
        let id = lock(&starts)[0];
        assert!(c.try_begin(id));
        assert!(!c.try_begin(id), "開始は 1 回だけ");
        let second = call();
        wait_until("2 人目が同じ要求を待つ", || waiters(&c) == 2);
        c.finish(id, 0);
        assert_eq!(first.join().expect("1 人目"), 0);
        assert_eq!(second.join().expect("2 人目"), 0);
        assert_eq!(lock(&starts).len(), 1);
    }

    #[test]
    fn concurrent_calls_each_return_by_their_own_deadline() {
        let c = Arc::new(Coordinator::new());
        let long = spawn_call(&c, Duration::from_secs(30));
        wait_until("1 人目が待つ", || waiters(&c) == 1);
        let short = spawn_call(&c, Duration::from_millis(10));
        assert_eq!(short.join().expect("短い期限"), CODE_NOT_SIGNED_IN);
        // 短い側が抜けても長い側の要求は生きている。
        let id = current_id(&c);
        assert!(c.try_begin(id));
        c.finish(id, 3);
        assert_eq!(long.join().expect("長い期限"), 3);
    }

    #[test]
    fn main_thread_call_is_rejected_without_joining() {
        let c = Arc::new(Coordinator::new());
        let worker = spawn_call(&c, Duration::from_secs(30));
        wait_until("worker が待つ", || waiters(&c) == 1);
        let mut started = false;
        assert_eq!(
            c.sign_in(Duration::from_secs(30), true, |_| started = true),
            CODE_INTERNAL
        );
        assert!(!started);
        assert_eq!(waiters(&c), 1, "main thread の呼び出しは要求に加わらない");
        let id = current_id(&c);
        assert!(c.try_begin(id));
        c.finish(id, 0);
        assert_eq!(worker.join().expect("worker"), 0);
    }

    fn phase(c: &Coordinator) -> Option<Phase> {
        lock(&c.current).as_ref().map(|f| lock(&f.state).phase)
    }

    #[test]
    fn expired_request_is_never_presented() {
        let c = Coordinator::new();
        let mut started = None;
        let got = c.sign_in(Duration::ZERO, false, |id| {
            assert!(c.try_begin(id));
            started = Some(id);
        });
        assert_eq!(got, CODE_NOT_SIGNED_IN);
        // `NotSignedIn` を返した後に main へ積んだ表示が走っても、画面は出さない。
        assert!(!c.try_present(started.expect("開始済み"), true));
        assert_eq!(phase(&c), Some(Phase::Expired));
    }

    #[test]
    fn expiry_is_not_confirmed_while_presenting() {
        let c = Arc::new(Coordinator::new());
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // 期限 0 で、開始と表示を済ませたまま main が表示を終えていない状態にする。
        let got = c.sign_in(Duration::ZERO, false, |id| {
            assert!(c.try_begin(id));
            assert!(c.try_present(id, true));
            let (c, ended) = (Arc::clone(&c), Arc::clone(&ended));
            thread::spawn(move || {
                ended.store(true, Ordering::SeqCst);
                c.end_present(id, true);
            });
        });
        assert!(
            ended.load(Ordering::SeqCst),
            "表示を終える前に期限切れを返した"
        );
        assert_eq!(got, CODE_NOT_SIGNED_IN);
        assert_eq!(phase(&c), Some(Phase::Expired));
    }

    #[test]
    fn presentation_happens_only_on_main_thread() {
        let c = Coordinator::new();
        c.sign_in(Duration::ZERO, false, |id| {
            assert!(c.try_begin(id));
            assert!(!c.try_present(id, false), "main 以外では出さない");
            assert!(c.try_present(id, true));
            assert!(!c.try_present(id, true), "表示は 1 回だけ");
            c.end_present(id, true);
        });
    }

    #[cfg(target_os = "ios")]
    #[test]
    fn handler_thread_is_not_main_on_ios() {
        // 試験はワーカースレッドで走る。main 以外から来た handler の表示判定が偽になることを実機の判定で確かめる。
        let c = Coordinator::new();
        c.sign_in(Duration::ZERO, false, |id| {
            assert!(c.try_begin(id));
            assert!(!c.try_present(id, fandhe_platform_apple::is_main_thread()));
        });
    }

    #[test]
    fn concurrent_calls_share_one_presentation_and_its_result() {
        let c = Arc::new(Coordinator::new());
        let first = spawn_call(&c, Duration::from_secs(30));
        wait_until("1 人目が待つ", || waiters(&c) == 1);
        let id = current_id(&c);
        assert!(c.try_begin(id));
        assert!(c.try_present(id, true));
        let second = spawn_call(&c, Duration::from_secs(30));
        wait_until("2 人目が表示中の要求を待つ", || {
            waiters(&c) == 2
        });
        assert!(!c.try_present(id, true), "表示中にもう 1 枚出さない");
        c.end_present(id, true);
        c.finish(id, 0);
        assert_eq!(first.join().expect("1 人目"), 0);
        assert_eq!(second.join().expect("2 人目"), 0);
    }

    #[test]
    fn result_during_presentation_is_kept() {
        let c = Coordinator::new();
        let got = c.sign_in(Duration::from_secs(30), false, |id| {
            assert!(c.try_begin(id));
            assert!(c.try_present(id, true));
            c.finish(id, 0);
            c.end_present(id, true);
        });
        assert_eq!(got, 0);
    }

    #[test]
    fn no_place_to_present_is_not_signed_in_without_waiting() {
        let c = Coordinator::new();
        let got = c.sign_in(Duration::from_secs(30), false, |id| {
            assert!(c.try_begin(id));
            assert!(c.try_present(id, true));
            c.end_present(id, false);
        });
        assert_eq!(got, CODE_NOT_SIGNED_IN);
        assert!(matches!(
            phase(&c),
            Some(Phase::Done {
                code: CODE_NOT_SIGNED_IN,
                ..
            })
        ));
    }

    fn is_done(c: &Coordinator) -> bool {
        matches!(phase(c), Some(Phase::Done { .. }))
    }

    #[test]
    fn success_after_deadline_during_presentation_is_not_returned() {
        let c = Arc::new(Coordinator::new());
        // 期限 0 の呼び出しが表示中に期限を過ぎ、その後に成功が届いても、期限後の成功は返さない。
        let got = c.sign_in(Duration::ZERO, false, |id| {
            assert!(c.try_begin(id));
            assert!(c.try_present(id, true));
            let c = Arc::clone(&c);
            thread::spawn(move || {
                c.finish(id, 0);
                c.end_present(id, true);
            });
        });
        assert_eq!(got, CODE_NOT_SIGNED_IN);
    }

    #[test]
    fn result_before_presenting_is_held_until_presentation_ends() {
        let c = Arc::new(Coordinator::new());
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // 表示の判定の後・表示の前に別スレッドから結果が届いても、表示を終えるまで確定しない。
        let got = c.sign_in(Duration::from_secs(30), false, |id| {
            assert!(c.try_begin(id));
            assert!(c.try_present(id, true));
            c.finish(id, CODE_NOT_SIGNED_IN);
            assert!(!is_done(&c), "表示中に完了へ移した");
            let (c, ended) = (Arc::clone(&c), Arc::clone(&ended));
            thread::spawn(move || {
                ended.store(true, Ordering::SeqCst);
                c.end_present(id, true);
            });
        });
        assert!(ended.load(Ordering::SeqCst), "表示を終える前に結果を返した");
        assert_eq!(got, CODE_NOT_SIGNED_IN);
    }
}

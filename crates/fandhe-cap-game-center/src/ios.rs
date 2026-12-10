//! iOS のサインイン実装（GameKit）。`ios/fandhe_ios_game_center.m` の開始を C ABI で呼び、結果を受け口で受ける。
//! `driver` の dispatch から呼ばれ、契約は `contract`。戻りコードの写像 [`result_from_code`] と
//! 要求のまとめ役 [`Coordinator`] はホストでも試験できるよう、モジュールは `cfg(any(ios, test))`。
//!
//! - 前提: App ID に Game Center の capability を付けたプロファイルで署名し、App Store Connect にアプリがある。
//!   無ければ GameKit が `GKErrorGameUnrecognized` を返し `NotConfigured` になる
//! - entitlement `com.apple.developer.game-center` は `Cargo.toml` の宣言から生成側が載せる

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::error::GameCenterError;

/// `.m` の「未サインイン」。期限切れもこれで返す（`contract` の doc）。
const CODE_NOT_SIGNED_IN: i32 = 2;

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

#[derive(Default)]
struct FlightState {
    waiters: usize,
    code: Option<i32>,
}

impl FlightState {
    /// まだ結果を待つ呼び出しがいるか。偽なら `.m` は開始も画面の表示もしない。
    fn wanted(&self) -> bool {
        self.waiters > 0 && self.code.is_none()
    }
}

/// 進行中のサインインをプロセス内で 1 つにまとめる（`authenticateHandler` がプロセスに 1 つのため）。
///
/// - 進行中に呼ばれたら新しく始めず、同じ結果を自分の期限まで待つ
/// - 期限切れは待つ側を外すのと同じロックで確定し、開始の判定 [`Coordinator::wanted`] と排他にする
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
    /// `start` は新しく始めるときだけ要求 id を受けて呼ばれ、開始を積めなければ非 0 のコードを返す。
    pub(crate) fn sign_in(&self, timeout: Duration, start: impl FnOnce(u64) -> i32) -> i32 {
        let (flight, is_new) = self.join_or_create();
        if is_new {
            let code = start(flight.id);
            if code != 0 {
                self.finish(flight.id, code);
            }
        }
        let (mut state, _) = flight
            .done
            .wait_timeout_while(lock(&flight.state), timeout.min(MAX_WAIT), |s| {
                s.code.is_none()
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.waiters -= 1;
        state.code.unwrap_or(CODE_NOT_SIGNED_IN)
    }

    fn join_or_create(&self) -> (Arc<Flight>, bool) {
        let mut current = lock(&self.current);
        if let Some(flight) = current.as_ref() {
            let mut state = lock(&flight.state);
            if state.wanted() {
                state.waiters += 1;
                return (Arc::clone(flight), false);
            }
        }
        let flight = Arc::new(Flight {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(FlightState {
                waiters: 1,
                code: None,
            }),
            done: Condvar::new(),
        });
        *current = Some(Arc::clone(&flight));
        (flight, true)
    }

    /// 要求 `id` がまだ結果を待たれているか（`.m` が開始・画面の表示の直前に見る）。
    pub(crate) fn wanted(&self, id: u64) -> bool {
        lock(&self.current)
            .as_ref()
            .is_some_and(|f| f.id == id && lock(&f.state).wanted())
    }

    /// 要求 `id` の結果を置く。最初の 1 回だけ採り、古い id・2 回目以降は捨てる。
    pub(crate) fn finish(&self, id: u64, code: i32) {
        let current = lock(&self.current);
        if let Some(flight) = current.as_ref().filter(|f| f.id == id) {
            let mut state = lock(&flight.state);
            if state.code.is_none() {
                state.code = Some(code);
                flight.done.notify_all();
            }
        }
    }
}

#[cfg(target_os = "ios")]
static COORDINATOR: Coordinator = Coordinator::new();

#[cfg(target_os = "ios")]
mod ffi {
    // SAFETY: `ios/fandhe_ios_game_center.m`（`build.rs` が iOS でだけコンパイルする）が定義する C ABI。契約は `.m` 冒頭。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_game_center_start(request_id: u64) -> i32;
    }

    #[allow(unsafe_code)]
    pub(super) fn start(request_id: u64) -> i32 {
        // SAFETY: 値の引数だけで、`.m` はポインタを受け取らず保持しない。
        unsafe { fandhe_ios_game_center_start(request_id) }
    }
}

/// `.m` が開始・画面の表示の直前に呼ぶ受け口（main queue 上）。ロックを短く取るだけで panic しない。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_game_center_wanted(request_id: u64) -> bool {
    COORDINATOR.wanted(request_id)
}

/// `.m` が結果を確定したときの受け口（main queue 上）。待つ側は `Condvar` で起きる。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_game_center_finish(request_id: u64, code: i32) {
    COORDINATOR.finish(request_id, code);
}

#[cfg(target_os = "ios")]
struct IosGameCenter;

#[cfg(target_os = "ios")]
impl crate::contract::GameCenter for IosGameCenter {
    fn sign_in(&self, timeout: Duration) -> Result<(), GameCenterError> {
        result_from_code(COORDINATOR.sign_in(timeout, ffi::start))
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

    #[test]
    fn expired_request_is_never_started_afterwards() {
        let c = Coordinator::new();
        let mut queued = None;
        assert_eq!(
            c.sign_in(Duration::ZERO, |id| {
                queued = Some(id);
                0
            }),
            CODE_NOT_SIGNED_IN
        );
        // main へ積んだ開始が期限切れの後に走っても、`.m` はこれを見て handler を設定しない。
        let id = queued.expect("開始を積む");
        assert!(!c.wanted(id));
        // 遅れて届いた成功は期限切れの呼び出しへ返らず、次の呼び出しは新しく始める。
        c.finish(id, 0);
        let mut next = None;
        c.sign_in(Duration::ZERO, |id| {
            next = Some(id);
            0
        });
        assert!(next.is_some_and(|n| n != id));
    }

    #[test]
    fn concurrent_calls_share_one_start_and_one_result() {
        let c = Arc::new(Coordinator::new());
        let starts = Arc::new(Mutex::new(Vec::new()));
        let call = || {
            let (c, starts) = (Arc::clone(&c), Arc::clone(&starts));
            thread::spawn(move || {
                c.sign_in(Duration::from_secs(30), |id| {
                    lock(&starts).push(id);
                    0
                })
            })
        };
        let first = call();
        wait_until("1 人目が待つ", || waiters(&c) == 1);
        let second = call();
        wait_until("2 人目が同じ要求を待つ", || waiters(&c) == 2);
        let id = lock(&starts)[0];
        assert!(c.wanted(id));
        c.finish(id, 0);
        assert_eq!(first.join().expect("1 人目"), 0);
        assert_eq!(second.join().expect("2 人目"), 0);
        assert_eq!(lock(&starts).len(), 1);
    }

    #[test]
    fn concurrent_calls_each_return_by_their_own_deadline() {
        let c = Arc::new(Coordinator::new());
        let call = |timeout| {
            let c = Arc::clone(&c);
            thread::spawn(move || c.sign_in(timeout, |_| 0))
        };
        let long = call(Duration::from_secs(30));
        wait_until("1 人目が待つ", || waiters(&c) == 1);
        let short = call(Duration::from_millis(10));
        assert_eq!(short.join().expect("短い期限"), CODE_NOT_SIGNED_IN);
        // 短い側が抜けても長い側の要求は生きている。
        let id = lock(&c.current).as_ref().map(|f| f.id).expect("進行中");
        assert!(c.wanted(id));
        c.finish(id, 3);
        assert_eq!(long.join().expect("長い期限"), 3);
    }

    #[test]
    fn start_failure_reaches_the_caller() {
        let c = Coordinator::new();
        assert_eq!(c.sign_in(Duration::from_secs(30), |_| 5), 5);
    }
}

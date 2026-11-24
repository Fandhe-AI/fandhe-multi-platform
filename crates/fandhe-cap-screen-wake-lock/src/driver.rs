//! Phase 11（親 #1129）型サンプル「画面スリープの抑止」（Issue #1278）の effect ドライバ。
//! `fandhe_core::screens::wake_lock_toggle`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::ScreenWakeLock` で抑止を取る / 外し、直後に
//! [`ScreenWakeLock::is_held`] で実際に効いているかを読み戻して `CompletionSender` 経由で
//! 返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`fandhe_runtime::EffectFn` 参照）。
//! 契約（冪等・エラー種別・守る範囲）の SSOT は `crate::contract`。
//!
//! # スレッド
//!
//! 全 OS とも呼ばれたスレッド（egui の update ループ = UI スレッド）で同期に呼び、
//! ワーカースレッドは作らない。Windows の `SetThreadExecutionState` は呼んだスレッドに
//! 紐づくため、取得と解除を同じスレッドで対にする必要がある（haptics の Windows ワーカー経路は
//! 踏襲しない）。
//!
//! # 対応 OS と後続
//!
//! macOS: `macos`、Windows: `windows`、iOS（#1279）:
//! `ios`。Android（#1280）: `android`。
//! dispatch・共通コア画面は本 PR で最終形にしてある。それ以外（Linux・wasm32）は
//! `UnsupportedScreenWakeLock` 固定。
//!
//! # Web（wasm32）
//!
//! 公開入口の [`begin_screen_wake_lock`] / [`poll_screen_wake_lock`] / [`discard_screen_wake_lock`] /
//! [`screen_wake_lock_held`] と、DOM 出力の画面用の同名の wasm32 版 `wake_lock_toggle_effect`
//! （`fandhe_platform_web::Applier` を受け取る）が本 crate の `web.rs`（#1512 で `fandhe-web-dom` から移した）を使う。
//! 両者は sentinel と slot を共有しない（公開入口は `web::PUBLIC_KEY`、画面はマウントの id。`contract` の「Web（wasm32）」）。
//! ネイティブ版の effect と `drive` は wasm32 から外す。

use std::sync::Arc;

use crate::contract::ScreenWakeLock;
use crate::error::ScreenWakeLockError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::wake_lock_toggle::{
    WakeLockFailure, WakeLockToggleState, finish, mark_applying, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた `ScreenWakeLock` 実装を返す（プロセスで 1 個）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える。Web（wasm32）は `Unsupported` で、
/// [`begin_screen_wake_lock`] 系と [`screen_wake_lock_held`] を使う（取得の成否が Promise でしか分からないため）。
pub fn platform_screen_wake_lock() -> Arc<dyn ScreenWakeLock> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn ScreenWakeLock>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                crate::macos::implementation()
            }
            #[cfg(target_os = "windows")]
            {
                crate::windows::implementation()
            }
            #[cfg(target_os = "ios")]
            {
                crate::ios::implementation()
            }
            #[cfg(target_os = "android")]
            {
                crate::android::implementation()
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "ios",
                target_os = "android"
            )))]
            {
                Arc::new(crate::contract::UnsupportedScreenWakeLock)
            }
        })
        .clone()
}

#[cfg(not(target_arch = "wasm32"))]
/// `ScreenWakeLockError` を画面の失敗種別へ写す。`Unsupported` 以外は `Display` の文言のみを転送する
/// （OS のエラーコードを画面・ログへ出さない、security.md A09）。
fn to_failure(e: ScreenWakeLockError) -> WakeLockFailure {
    match e {
        ScreenWakeLockError::Unsupported => WakeLockFailure::Unsupported,
        other => WakeLockFailure::Failed(other.to_string()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 要求 1 件を処理して完了を送る（テストから任意の実装を差し込めるよう切り出す）。
fn drive(
    state: &WakeLockToggleState,
    sender: &CompletionSender<WakeLockToggleState>,
    lock: Arc<dyn ScreenWakeLock>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;

    // 次の再描画から `take_request` が `None` を返すようにし、二重に OS へ渡さない。
    // 受信側のドロップ（アプリ終了中）による送信失敗は無視してよい。
    let _ = sender.send(Box::new(mark_applying));

    let result = lock.set_keep_awake(request.keep).map_err(to_failure);
    // 成否に関わらず、結果を届ける前に実際の状態を読み戻す（嘘の成功の禁止）。
    let held = lock.is_held();
    let _ = sender.send(Box::new(move |s: &mut WakeLockToggleState| {
        finish(s, generation, result, held);
    }));
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `wake_lock_toggle` 画面用に配線される effect ドライバ。
pub fn wake_lock_toggle_effect(
    state: &WakeLockToggleState,
    sender: &CompletionSender<WakeLockToggleState>,
) {
    drive(state, sender, platform_screen_wake_lock());
}

/// DOM 出力の画面の拒否・例外時の固定文言（移す前の `fandhe-web-dom` と同じ）。
#[cfg(any(target_arch = "wasm32", test))]
const WEB_REJECTED: &str = "ブラウザが画面スリープの抑止を拒否しました";

/// `web.rs` の結果を画面の `finish` へ渡す `(結果, held)` へ写す（画面の型を参照するのは `driver` だけ、
/// `consumer-app-structure.md` §8.1）。`Ok` で効いていない取得は `Ok` のまま返し、`finish` が失敗へ畳む。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_screen_outcome(
    (result, held): crate::web::Outcome,
) -> (
    Result<(), fandhe_core::screens::wake_lock_toggle::WakeLockFailure>,
    bool,
) {
    use fandhe_core::screens::wake_lock_toggle::WakeLockFailure;
    let result = result.map_err(|e| match e {
        ScreenWakeLockError::Unsupported => WakeLockFailure::Unsupported,
        ScreenWakeLockError::Internal => WakeLockFailure::Failed(WEB_REJECTED.to_string()),
    });
    (result, held)
}

/// `web.rs` の結果を公開入口の結果へ写す。取得（`keep`）の `Ok` で効いていなければ `Err(Internal)`（嘘の成功にしない）。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn public_outcome(
    keep: bool,
    (result, held): crate::web::Outcome,
) -> Result<(), ScreenWakeLockError> {
    match result {
        Ok(()) if keep && !held => Err(ScreenWakeLockError::Internal),
        other => other,
    }
}

/// 公開入口の要求の記録（pull 型、`RequestSlot` の facade。Web だけに置く）。
///
/// 画面と共有しない公開入口だけの slot（`consumer-app-structure.md` §8.2 の例外）。ホストのテストでも slot の扱いを
/// 確かめるため、`test` でもコンパイルする。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::error::ScreenWakeLockError;
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 公開入口の結果。`poll_screen_wake_lock` がそのまま返す。
    pub(crate) type Outcome = Result<(), ScreenWakeLockError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面は slot を使わないため、`PublicEntry::begin` へ渡す画面の印は常に空。
    static NO_SCREEN: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 開始。途中の要求と未取得の結果があれば `Err(Internal)`（busy）。登録できたら `start` でブラウザへ依頼し、
    /// 依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), ScreenWakeLockError>,
    ) -> Result<u64, ScreenWakeLockError> {
        let request_id = PUBLIC
            .begin(&SLOT, &NO_SCREEN)
            .ok_or(ScreenWakeLockError::Internal)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 要求が確定したときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済みなら置かずに slot を空ける。
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }
}

/// 公開入口の依頼（wasm32）。記録を作り（`visibilitychange` の購読はページの寿命まで）、API を同期区間で呼んでから戻る。
/// 確定したら結果を slot へ置いて再描画を起こす。
#[cfg(target_arch = "wasm32")]
fn start_public(request_id: u64, keep: bool) -> Result<(), ScreenWakeLockError> {
    use crate::web::{self, PUBLIC_KEY, Step};
    if !web::has_api() {
        return Err(ScreenWakeLockError::Unsupported);
    }
    web::ensure(
        PUBLIC_KEY,
        std::rc::Rc::new(|_| fandhe_runtime::request_repaint()),
    );
    // 途中の要求は slot が断るため、ここでは取り直しの途中でも予約できる（世代で古い取り直しの結果を捨てる）。
    web::reserve(PUBLIC_KEY, keep, false);
    let settle = move |outcome| {
        web::end(PUBLIC_KEY);
        bridge::settle_public(request_id, public_outcome(keep, outcome));
        fandhe_runtime::request_repaint();
    };
    match web::start(PUBLIC_KEY, keep) {
        Ok(Step::Done(outcome)) => settle(outcome),
        Ok(Step::Wait(wait)) => {
            wasm_bindgen_futures::spawn_local(async move { settle(wait.await) })
        }
        Err(e) => {
            web::end(PUBLIC_KEY);
            return Err(e);
        }
    }
    Ok(())
}

/// Web の公開入口。`keep = true` で抑止を取り、`false` で外す要求を出して要求 id を返す（`contract` の「Web（wasm32）」）。
/// API は同期区間で呼んでから戻る。secure context の外・`navigator.wakeLock` か `request` が無い → `Err(Unsupported)`、
/// 同期例外 → `Err(Internal)`（どちらも結果は届かない）。公開入口の要求が途中・結果が未取得なら `Err(Internal)`（busy）。
/// 結果は [`poll_screen_wake_lock`] で 1 度だけ受け取る。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_screen_wake_lock`] を使う）。
pub fn begin_screen_wake_lock(keep: bool) -> Result<u64, ScreenWakeLockError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(|request_id| start_public(request_id, keep))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = keep;
        Err(ScreenWakeLockError::Unsupported)
    }
}

/// [`begin_screen_wake_lock`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// 取得の成功は resolve した sentinel が効いているとき。reject・resolve 時点で解放済みは `Err(Internal)`。
/// 解除の reject で sentinel がまだ効いていれば保持し直して `Err(Internal)`。wasm32 以外は常に `None`。
pub fn poll_screen_wake_lock(request_id: u64) -> Option<Result<(), ScreenWakeLockError>> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || {
            Err(ScreenWakeLockError::Internal)
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_screen_wake_lock`] の要求を捨てる。捨てたら `true`。途中の取得は取り消す（Promise は取り消せないので、
/// resolve した sentinel を保持せずすぐ解放し、抑止の希望も外す）。途中の解除はそのまま進む。確定まで次の begin は busy で、
/// 確定した結果は id で照合して捨てる。取得が済んだ後の discard は抑止を外さない（外すのは `begin_screen_wake_lock(false)`）。
/// wasm32 以外は常に `false`。
pub fn discard_screen_wake_lock(request_id: u64) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let discarded = bridge::PUBLIC.discard(&bridge::SLOT, request_id);
        if discarded {
            crate::web::abandon(crate::web::PUBLIC_KEY);
        }
        discarded
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// 公開入口の抑止がいま効いているか（[`ScreenWakeLock::is_held`] の Web 版）。公開入口の sentinel の `released` で答え、
/// タブが隠れてブラウザが解放すると偽になる（希望が残っていれば可視に戻ったとき取り直す）。画面の sentinel は見ない。
/// wasm32 以外は常に `false`（同期の [`platform_screen_wake_lock`] の `is_held` を使う）。
pub fn screen_wake_lock_held() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        crate::web::held(crate::web::PUBLIC_KEY)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 挙動は移す前の `fandhe-web-dom` と同じ: マウントごとに sentinel を持ち、取得・解除・可視復帰の取り直しの途中は
/// 次の要求を始めない（終わった後の再描画で観測し直す）。マウント破棄で sentinel と購読を解放する（`on_mount_release`）。
#[cfg(target_arch = "wasm32")]
pub fn wake_lock_toggle_effect(
    state: &fandhe_core::screens::wake_lock_toggle::WakeLockToggleState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::wake_lock_toggle::WakeLockToggleState,
    >,
) {
    use crate::web::{self, Step};
    use fandhe_core::screens::wake_lock_toggle::{apply_held, finish, mark_applying, take_request};

    fandhe_platform_web::on_mount_release("screen-wake-lock", web::forget);
    // 要求が無ければ何もしない（再描画ループ防止）。
    let Some(request) = take_request(state) else {
        return;
    };
    let id = applier.mount_id();
    let notify = applier.clone();
    web::ensure(
        id,
        std::rc::Rc::new(move |held| notify.apply(move |s| apply_held(s, held))),
    );
    if !web::reserve(id, request.keep, true) {
        return;
    }
    let applier = applier.clone();
    wasm_bindgen_futures::spawn_local(async move {
        applier.apply(mark_applying);
        let outcome = match web::start(id, request.keep) {
            Ok(Step::Done(outcome)) => outcome,
            Ok(Step::Wait(wait)) => wait.await,
            Err(e) => (Err(e), web::held(id)),
        };
        // 状態を確定させてから結果を届ける（契約表 2）。
        web::end(id);
        let (result, held) = web_screen_outcome(outcome);
        applier.apply(move |s| finish(s, request.generation, result, held));
    });
}

/// `SetThreadExecutionState` の戻り値（直前の状態。失敗時は 0）を契約のエラー種別へ写す。
/// ホストでも検証できるよう OS 非依存の純関数にしてある。
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn exec_state_result(prev: u32) -> Result<(), ScreenWakeLockError> {
    if prev == 0 {
        Err(ScreenWakeLockError::Internal)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedScreenWakeLock;
    use fandhe_core::screens::wake_lock_toggle::{
        FAILED_PREFIX, HELD_STATUS, RELEASED_STATUS, UNSUPPORTED_STATUS, WakeLockPhase, turn_off,
        turn_on,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<WakeLockToggleState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<WakeLockToggleState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    /// 成功なら `held` を要求どおりに更新し、失敗なら変えない Fake。
    struct Fake {
        held: AtomicBool,
        fail: Option<fn() -> ScreenWakeLockError>,
        /// `Ok` を返すのに `held` を変えない（嘘の成功の再現）。
        ignore: bool,
    }

    impl ScreenWakeLock for Fake {
        fn set_keep_awake(&self, keep: bool) -> Result<(), ScreenWakeLockError> {
            if let Some(f) = self.fail {
                return Err(f());
            }
            if !self.ignore {
                self.held.store(keep, Ordering::SeqCst);
            }
            Ok(())
        }
        fn is_held(&self) -> bool {
            self.held.load(Ordering::SeqCst)
        }
    }

    fn fake(fail: Option<fn() -> ScreenWakeLockError>, ignore: bool) -> Arc<Fake> {
        Arc::new(Fake {
            held: AtomicBool::new(false),
            fail,
            ignore,
        })
    }

    /// 要求を立てて `drive` し、届いた完了（mark_applying + finish）をすべて適用する。
    fn run(
        state: &mut WakeLockToggleState,
        lock: Arc<dyn ScreenWakeLock>,
        on: impl Fn(&mut WakeLockToggleState),
    ) {
        let (sender, rx) = sender_with_channel();
        on(state);
        drive(state, &sender, lock);
        for _ in 0..2 {
            let c = rx.try_recv().expect("mark_applying と完了が届く");
            c(state);
        }
    }

    #[test]
    fn drive_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        drive(&WakeLockToggleState::default(), &sender, fake(None, false));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn acquire_then_release_round_trip() {
        let lock = fake(None, false);
        let mut state = WakeLockToggleState::default();
        run(&mut state, lock.clone(), turn_on);
        assert_eq!(
            fandhe_core::screens::wake_lock_toggle::status_text(&state),
            HELD_STATUS
        );
        run(&mut state, lock, turn_off);
        assert_eq!(
            fandhe_core::screens::wake_lock_toggle::status_text(&state),
            RELEASED_STATUS
        );
        assert_eq!(state.phase, WakeLockPhase::Idle);
    }

    #[test]
    fn ok_without_effect_is_failure_not_held() {
        let mut state = WakeLockToggleState::default();
        run(&mut state, fake(None, true), turn_on);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert!(!state.held);
    }

    #[test]
    fn unsupported_is_failure_not_success() {
        let mut state = WakeLockToggleState::default();
        run(&mut state, Arc::new(UnsupportedScreenWakeLock), turn_on);
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert!(!state.held);
    }

    #[test]
    fn internal_error_is_failure_with_prefix() {
        let mut state = WakeLockToggleState::default();
        let lock = fake(Some(|| ScreenWakeLockError::Internal), false);
        run(&mut state, lock, turn_on);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert!(!state.held);
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    )))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        assert!(matches!(
            platform_screen_wake_lock().set_keep_awake(true),
            Err(ScreenWakeLockError::Unsupported)
        ));
    }

    #[test]
    fn web_screen_outcome_matches_the_dom_screen_before_the_move() {
        use fandhe_core::screens::wake_lock_toggle::WakeLockFailure;
        assert_eq!(
            web_screen_outcome((Err(ScreenWakeLockError::Unsupported), false)),
            (Err(WakeLockFailure::Unsupported), false)
        );
        assert_eq!(
            web_screen_outcome((Err(ScreenWakeLockError::Internal), true)),
            (Err(WakeLockFailure::Failed(WEB_REJECTED.to_string())), true)
        );
        assert_eq!(web_screen_outcome((Ok(()), false)), (Ok(()), false));
        assert_eq!(web_screen_outcome((Ok(()), true)), (Ok(()), true));
    }

    #[test]
    fn public_outcome_never_fakes_success() {
        assert!(matches!(
            public_outcome(true, (Ok(()), false)),
            Err(ScreenWakeLockError::Internal)
        ));
        assert!(public_outcome(true, (Ok(()), true)).is_ok());
        assert!(public_outcome(false, (Ok(()), false)).is_ok());
        assert!(matches!(
            public_outcome(false, (Err(ScreenWakeLockError::Internal), true)),
            Err(ScreenWakeLockError::Internal)
        ));
    }

    /// 公開入口の slot: 途中は busy、依頼の失敗は記録を残さない、discard 後の確定は捨てる。
    #[test]
    fn public_slot_round_trip() {
        bridge::SLOT.reset();
        let failed = bridge::begin_public(|_| Err(ScreenWakeLockError::Unsupported));
        assert!(matches!(failed, Err(ScreenWakeLockError::Unsupported)));

        let id = bridge::begin_public(|_| Ok(())).expect("空なら始まる");
        assert!(matches!(
            bridge::begin_public(|_| Ok(())),
            Err(ScreenWakeLockError::Internal)
        ));
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(())), None);
        bridge::settle_public(id, Ok(()));
        assert!(matches!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, || Err(ScreenWakeLockError::Internal)),
            Some(Ok(()))
        ));
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(())), None);

        let id = bridge::begin_public(|_| Ok(())).expect("取得済みなら始まる");
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert!(
            matches!(
                bridge::begin_public(|_| Ok(())),
                Err(ScreenWakeLockError::Internal)
            ),
            "確定まで busy"
        );
        bridge::settle_public(id, Ok(()));
        let next = bridge::begin_public(|_| Ok(())).expect("確定後は始まる");
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(())), None);
        bridge::settle_public(next, Ok(()));
        assert!(
            bridge::PUBLIC
                .poll(&bridge::SLOT, next, || Ok(()))
                .is_some()
        );
    }

    #[test]
    fn public_entry_is_unsupported_off_the_web() {
        assert!(matches!(
            begin_screen_wake_lock(true),
            Err(ScreenWakeLockError::Unsupported)
        ));
        assert_eq!(poll_screen_wake_lock(1), None);
        assert!(!discard_screen_wake_lock(1));
        assert!(!screen_wake_lock_held());
    }

    #[test]
    fn exec_state_result_maps_zero_to_internal() {
        assert!(matches!(
            exec_state_result(0),
            Err(ScreenWakeLockError::Internal)
        ));
        assert!(exec_state_result(0x8000_0000).is_ok());
        assert!(exec_state_result(1).is_ok());
    }
}

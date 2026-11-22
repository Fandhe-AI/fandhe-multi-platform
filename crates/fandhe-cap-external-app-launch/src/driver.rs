//! Phase 11（親 #176）型サンプル「電話発信・地図など他アプリの起動」（Issue #861）の effect ドライバ。
//! `fandhe_core::screens::external_app_launch_show`（端末依存ゼロ）の要求を観測し、操作を
//! `crate::contract::LaunchTarget` へ写して OS へ渡し、結果を
//! `CompletionSender` 経由で返す（`screens/registry.rs` の `effect` 区画から呼ばれる契約、
//! `crates/fandhe-cap-open-system-settings/src/driver.rs` と同型）。契約と守る範囲は `crate::contract` の
//! モジュール doc を参照。
//!
//! - macOS・Windows: [`ExternalAppLaunch`] を UI スレッドで同期に呼ぶ
//! - iOS / Android: コールバック型のため pull 型 [`bridge`]（`RequestSlot` の facade）で毎フレーム
//!   `drive_callback` が結果を反映する。iOS は実装済み（#862）、Android は (b-android) が埋めるまでスタブ
//!   （`Unsupported`）。**dispatch はここで最終形にしてあり、後続 issue は OS 別モジュールだけを埋める**
//! - Web（wasm32）: `web.rs` の `WebExternalAppLaunch`（`location.href` へ固定の URI、#864。#1490 で `fandhe-web-dom` から
//!   移した）を同期に呼ぶ。DOM 出力（`fandhe-web-dom` の `mount_with_effect`）には wasm32 版の effect（`Applier` 版）を渡す
//! - Linux・それ以外: `UnsupportedExternalAppLaunch` で「非対応」を表示する

use crate::contract::{LaunchOutcome, LaunchTarget};
use crate::error::ExternalAppLaunchError;
use fandhe_core::screens::external_app_launch_show::{
    CoreOutcome, ExternalAppLaunchState, ExternalLaunchFailure, LaunchKind,
};

use crate::contract::ExternalAppLaunch;
#[cfg(any(target_os = "ios", target_os = "android"))]
use fandhe_core::screens::external_app_launch_show::take_request;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use fandhe_core::screens::external_app_launch_show::{finish_launch, mark_launching, take_request};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `ExternalAppLaunchError` を画面用の結果へ写像する。内部構造は出さず固定文言だけにする（security.md A09）。
fn to_outcome(
    result: Result<LaunchOutcome, ExternalAppLaunchError>,
) -> Result<CoreOutcome, ExternalLaunchFailure> {
    match result {
        Ok(LaunchOutcome::HandedOff) => Ok(CoreOutcome::HandedOff),
        Ok(LaunchOutcome::NoHandler) => Ok(CoreOutcome::NoHandler),
        Ok(LaunchOutcome::Cancelled) => Ok(CoreOutcome::Cancelled),
        Ok(LaunchOutcome::TargetUnavailable) => Ok(CoreOutcome::TargetUnavailable),
        Err(ExternalAppLaunchError::Unsupported(_)) => Ok(CoreOutcome::Unsupported),
        Err(_) => Err(ExternalLaunchFailure::Failed(
            "他のアプリを開けませんでした".to_string(),
        )),
    }
}

/// 画面の操作を device の操作へ写す。
fn to_target(kind: LaunchKind) -> LaunchTarget {
    match kind {
        LaunchKind::Phone => LaunchTarget::Phone,
        LaunchKind::Map => LaunchTarget::Map,
    }
}

/// iOS の結果コード表（SSOT。`.m` の定数と一致させる）。未知のコードは失敗に倒す。
#[cfg_attr(not(target_os = "ios"), allow(dead_code))] // iOS の結果受け口が使う
pub(crate) fn outcome_from_ios_code(code: i32) -> Result<LaunchOutcome, ExternalAppLaunchError> {
    match code {
        0 => Ok(LaunchOutcome::HandedOff),
        1 => Ok(LaunchOutcome::NoHandler),
        2 => Err(ExternalAppLaunchError::Internal("external app present")),
        _ => Err(ExternalAppLaunchError::Internal("external app outcome")),
    }
}

/// Android の結果コード表（SSOT。Java 側の定数と一致させる）。未知のコードは失敗に倒す。
#[allow(dead_code)] // (b-android) が結果受け口から使う
pub(crate) fn outcome_from_android_code(
    code: i32,
) -> Result<LaunchOutcome, ExternalAppLaunchError> {
    match code {
        0 => Ok(LaunchOutcome::HandedOff),
        1 => Ok(LaunchOutcome::NoHandler),
        2 => Err(ExternalAppLaunchError::Internal("external app background")),
        3 => Err(ExternalAppLaunchError::Internal("external app present")),
        _ => Err(ExternalAppLaunchError::Internal("external app outcome")),
    }
}

/// OS 側コールバックとの橋渡し（iOS / Android、pull 型、`RequestSlot` の facade）。
/// 他機能とは共有しない本機能専用の [`SLOT`](bridge::SLOT)。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) mod bridge {
    use crate::contract::LaunchOutcome;
    use crate::error::ExternalAppLaunchError;

    use fandhe_runtime::request_slot::{RequestSlot, SlotOwner};

    pub(crate) type Outcome = Result<LaunchOutcome, ExternalAppLaunchError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    /// 依頼直前に呼ぶ。戻り値の `request_id` を OS へ渡す。
    /// 画面の effect が登録した要求の印。公開入口の要求を置き換えたり、その結果を取り出したりしないために使う。
    pub(crate) static SCREEN: SlotOwner = SlotOwner::new();

    /// 画面用の登録。公開入口の進行中の要求・未取得の結果があれば `None`（置き換えて落とさない）。
    pub(crate) fn begin() -> Option<u64> {
        SCREEN.begin_keeping_foreign(&SLOT)
    }

    /// OS からの結果を契約のまま置く（画面用への写像は effect ドライバ側、公開入口は生の結果を返す）。`request_id` 不一致・未登録・既に結果ありは
    /// 捨てて `false`（先に届いたものだけを採る）。
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))] // iOS（#862）/ Android（b-android）の受け口が使う
    pub(crate) fn deliver(
        request_id: u64,
        result: Result<LaunchOutcome, ExternalAppLaunchError>,
    ) -> bool {
        SLOT.deliver(request_id, result)
    }

    /// Android: Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ばれる。保留中の要求は復元せず破棄し、
    /// 以後届く旧 `request_id` の [`deliver`] を無視させる。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn reset() {
        SLOT.reset()
    }
}

/// 登録表（`fandhe_runtime::teardown`）（Activity 再生成）から呼ぶ薄いエイリアス（[`bridge::reset`] 参照）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
}

/// OS へ起動を依頼する。`Ok` は受理済みで結果は後から [`bridge::deliver`] で届く。
/// `Err` は依頼自体の失敗（呼び出し元がその場で `deliver` する）。
#[cfg(target_os = "ios")]
fn begin_launch(request_id: u64, target: LaunchTarget) -> Result<(), ExternalAppLaunchError> {
    crate::ios::begin_launch(request_id, target)
}

#[cfg(target_os = "android")]
fn begin_launch(request_id: u64, target: LaunchTarget) -> Result<(), ExternalAppLaunchError> {
    crate::android::begin_launch(request_id, target)
}

/// iOS / Android 版の effect ドライバ本体。
#[cfg(any(target_os = "ios", target_os = "android"))]
fn drive_callback(
    state: &ExternalAppLaunchState,
    sender: &CompletionSender<ExternalAppLaunchState>,
) {
    use fandhe_core::screens::external_app_launch_show::{
        ExternalLaunchPhase, finish_launch, mark_launching,
    };

    if let Some(view) = take_request(state) {
        let _ = sender.send(Box::new(mark_launching));
        let Some(request_id) = bridge::begin() else {
            // 公開入口の要求が進行中・未取得。置き換えず、画面へ「処理中」の失敗を返す。
            let generation = view.generation;
            let outcome = to_outcome(Err(ExternalAppLaunchError::Internal(
                "external app launch busy",
            )));
            let _ = sender.send(Box::new(move |s: &mut ExternalAppLaunchState| {
                finish_launch(s, generation, outcome);
            }));
            return;
        };
        if let Err(e) = begin_launch(request_id, to_target(view.kind)) {
            bridge::deliver(request_id, Err(e));
        }
        return;
    }

    if state.phase != ExternalLaunchPhase::Launching {
        return;
    }
    let generation = state.generation;
    let mine = bridge::SCREEN.current();
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &bridge::SCREEN,
        sender,
        |_request_id| {},
        move |s: &mut ExternalAppLaunchState, result| {
            // 反映できたとき（`Idle` へ戻っていないとき）だけ `true` を返す。
            if s.phase != ExternalLaunchPhase::Idle {
                finish_launch(s, generation, to_outcome(result));
                true
            } else {
                // 反映できない完了は捨てる（残すと次の要求が置き換えるまで未取得のまま残る）。
                bridge::SLOT.clear(mine);
                false
            }
        },
        // 自分の要求が失われた（Activity 再生成の `reset` 等）。失敗を確定して画面を処理中のまま残さない。
        move |s: &mut ExternalAppLaunchState| {
            let outcome = to_outcome(Err(ExternalAppLaunchError::Internal(
                "external app launch lost",
            )));
            finish_launch(s, generation, outcome);
        },
    );
}

/// `registry.rs` から `external_app_launch_show` 画面用に配線される effect ドライバ（iOS / Android）。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn external_app_launch_show_effect(
    state: &ExternalAppLaunchState,
    sender: &CompletionSender<ExternalAppLaunchState>,
) {
    register_teardown();
    drive_callback(state, sender);
}

/// 他アプリの起動を OS へ依頼し、結果を [`poll_external_app_launch`] で受け取るための要求 id を返す（iOS・Android）。
///
/// 画面の状態型に依存しない非同期の入口で、フレームワークの外のアプリも使える。1 プロセスに 1 要求で、
/// 進行中の要求があるうちは `Internal`（busy）で断る。依頼自体の失敗は `Err`（結果は届かない）。
/// macOS・Windows・Web は同期の [`platform_external_app_launch`] を使う。Linux は `Unsupported`。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn begin_external_app_launch(target: LaunchTarget) -> Result<u64, ExternalAppLaunchError> {
    register_teardown();
    let request_id = bridge::SLOT
        .try_begin_unless(|_| true)
        .ok_or(ExternalAppLaunchError::Internal("external app launch busy"))?;
    if let Err(e) = begin_launch(request_id, target) {
        bridge::SLOT.clear(request_id);
        return Err(e);
    }
    Ok(request_id)
}

/// iOS・Android 以外では OS コールバック型の実装がない（成功へは倒さず `Unsupported`）。
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn begin_external_app_launch(_target: LaunchTarget) -> Result<u64, ExternalAppLaunchError> {
    register_teardown();
    Err(ExternalAppLaunchError::Unsupported("external-app-launch"))
}

/// [`begin_external_app_launch`] の結果を取り出す。届いていれば 1 度だけ `Some`、未着・旧 id・取り出し済みは `None`。
pub fn poll_external_app_launch(
    request_id: u64,
) -> Option<Result<LaunchOutcome, ExternalAppLaunchError>> {
    register_teardown();
    #[cfg(any(target_os = "ios", target_os = "android"))]
    return bridge::SLOT.take_ready(request_id);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let _ = request_id;
        None
    }
}

/// 同期経路（macOS・Windows・Linux）: [`ExternalAppLaunch`] を呼ぶ。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
fn drive(
    state: &ExternalAppLaunchState,
    sender: &CompletionSender<ExternalAppLaunchState>,
    launcher: &dyn ExternalAppLaunch,
) {
    let Some(view) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_launching));
    let outcome = to_outcome(launcher.launch(to_target(view.kind)));
    let generation = view.generation;
    let _ = sender.send(Box::new(move |s: &mut ExternalAppLaunchState| {
        finish_launch(s, generation, outcome);
    }));
}

/// 現在のプラットフォームの同期の [`ExternalAppLaunch`] 実装を返す。iOS・Android はコールバック型で trait を通らず、
/// 実装の無い OS と同じく `Unsupported` を返す（成功へは倒さない）。
///
/// 画面の状態型に依存しない入口で、フレームワークの外のアプリも契約を直接呼べる。
pub fn platform_external_app_launch() -> Box<dyn ExternalAppLaunch> {
    register_teardown();
    #[cfg(target_os = "macos")]
    return crate::macos::implementation();
    #[cfg(target_os = "windows")]
    return crate::windows::implementation();
    #[cfg(target_arch = "wasm32")]
    return Box::new(crate::web::WebExternalAppLaunch);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
    return Box::new(crate::contract::UnsupportedExternalAppLaunch);
}

/// `registry.rs` から配線される effect ドライバ（macOS・Windows・Linux）。
///
/// ponytail: 他アプリの起動は OS への URI 1 回の軽い呼び出しなので UI スレッドで同期に呼ぶ
/// （macOS は main thread 必須）。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
pub fn external_app_launch_show_effect(
    state: &ExternalAppLaunchState,
    sender: &CompletionSender<ExternalAppLaunchState>,
) {
    register_teardown();
    if take_request(state).is_none() {
        return;
    }
    drive(state, sender, platform_external_app_launch().as_ref());
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。要求の世代ごとに 1 回だけ、
/// クリックから同期に繋がる中で遷移させ、`finish_launch` が世代を照合して反映する。
#[cfg(target_arch = "wasm32")]
pub fn external_app_launch_show_effect(
    state: &ExternalAppLaunchState,
    applier: &fandhe_platform_web::Applier<ExternalAppLaunchState>,
) {
    register_teardown();
    let Some(view) = take_request(state) else {
        return;
    };
    let generation = view.generation;
    if !crate::web::first_dispatch(applier.mount_id(), generation) {
        return;
    }
    applier.apply(mark_launching);
    let outcome = to_outcome(platform_external_app_launch().launch(to_target(view.kind)));
    applier.apply(move |s| finish_launch(s, generation, outcome));
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("external-app-launch")
            .on_android_recreate(crate::reset_pending_tracking),
    );
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    /// 起床しないだけの口（受信側で完了を直接確かめる）。使う側の同期経路のテスト（`sync_path`）が iOS・Android では外れるため、
    /// そこでは未使用を許す。
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1490）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("return Box::new(crate::web::", "WebExternalAppLaunch)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    #[test]
    fn to_outcome_covers_all_arms() {
        assert_eq!(
            to_outcome(Ok(LaunchOutcome::HandedOff)),
            Ok(CoreOutcome::HandedOff)
        );
        assert_eq!(
            to_outcome(Ok(LaunchOutcome::NoHandler)),
            Ok(CoreOutcome::NoHandler)
        );
        assert_eq!(
            to_outcome(Ok(LaunchOutcome::Cancelled)),
            Ok(CoreOutcome::Cancelled)
        );
        assert_eq!(
            to_outcome(Ok(LaunchOutcome::TargetUnavailable)),
            Ok(CoreOutcome::TargetUnavailable)
        );
        assert_eq!(
            to_outcome(Err(ExternalAppLaunchError::Unsupported(
                "external app launch"
            ))),
            Ok(CoreOutcome::Unsupported)
        );
        assert!(matches!(
            to_outcome(Err(ExternalAppLaunchError::Internal("external app os"))),
            Err(ExternalLaunchFailure::Failed(m)) if !m.contains("os")
        ));
    }

    #[test]
    fn code_tables_never_turn_unknown_codes_into_success() {
        for c in [-1, 3, 99, i32::MAX] {
            assert!(outcome_from_ios_code(c).is_err());
        }
        for c in [-1, 4, 99, i32::MAX] {
            assert!(outcome_from_android_code(c).is_err());
        }
        assert_eq!(outcome_from_ios_code(0).unwrap(), LaunchOutcome::HandedOff);
        assert_eq!(outcome_from_ios_code(1).unwrap(), LaunchOutcome::NoHandler);
        assert!(outcome_from_ios_code(2).is_err());
        assert_eq!(
            outcome_from_android_code(0).unwrap(),
            LaunchOutcome::HandedOff
        );
        assert_eq!(
            outcome_from_android_code(1).unwrap(),
            LaunchOutcome::NoHandler
        );
        assert!(outcome_from_android_code(2).is_err() && outcome_from_android_code(3).is_err());
    }

    #[test]
    fn to_target_maps_each_kind() {
        assert_eq!(to_target(LaunchKind::Phone), LaunchTarget::Phone);
        assert_eq!(to_target(LaunchKind::Map), LaunchTarget::Map);
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    mod sync_path {
        use super::*;
        use crate::contract::UnsupportedExternalAppLaunch;
        use fandhe_core::screens::external_app_launch_show as screen;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU32, Ordering};

        type LaunchFn = fn() -> Result<LaunchOutcome, ExternalAppLaunchError>;

        /// 呼び出し回数と受けた操作を記録し、決めた結果を返す偽実装。
        struct Fake {
            calls: AtomicU32,
            last: Mutex<Option<LaunchTarget>>,
            result: fn() -> Result<LaunchOutcome, ExternalAppLaunchError>,
        }

        impl ExternalAppLaunch for Fake {
            fn launch(
                &self,
                target: LaunchTarget,
            ) -> Result<LaunchOutcome, ExternalAppLaunchError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                *self.last.lock().unwrap() = Some(target);
                (self.result)()
            }
        }

        fn fake(result: fn() -> Result<LaunchOutcome, ExternalAppLaunchError>) -> Fake {
            Fake {
                calls: AtomicU32::new(0),
                last: Mutex::new(None),
                result,
            }
        }

        /// 押下して 1 回ドライバを回し、反映後の状態を返す。
        fn run(phone: bool, launcher: &dyn ExternalAppLaunch) -> ExternalAppLaunchState {
            let mut s = ExternalAppLaunchState::default();
            if phone {
                screen::open_phone(&mut s);
            } else {
                screen::open_map(&mut s);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive(&s, &sender, launcher);
            while let Ok(apply) = rx.try_recv() {
                apply(&mut s);
            }
            s
        }

        #[test]
        fn no_request_never_calls_os() {
            let f = fake(|| Ok(LaunchOutcome::HandedOff));
            let s = ExternalAppLaunchState::default();
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive(&s, &sender, &f);
            assert!(rx.try_recv().is_err());
            assert_eq!(f.calls.load(Ordering::SeqCst), 0);
        }

        #[test]
        fn each_outcome_shows_its_own_status() {
            let cases: [(LaunchFn, &str); 4] = [
                (|| Ok(LaunchOutcome::HandedOff), screen::HANDED_OFF_STATUS),
                (|| Ok(LaunchOutcome::NoHandler), screen::NO_HANDLER_STATUS),
                (|| Ok(LaunchOutcome::Cancelled), screen::CANCELLED_STATUS),
                (
                    || Ok(LaunchOutcome::TargetUnavailable),
                    screen::TARGET_UNAVAILABLE_STATUS,
                ),
            ];
            for (result, expected) in cases {
                let s = run(true, &fake(result));
                assert_eq!(s.status, expected);
                assert!(s.error.is_empty());
            }
        }

        #[test]
        fn target_passed_to_os_matches_pressed_button() {
            let f = fake(|| Ok(LaunchOutcome::HandedOff));
            run(true, &f);
            assert_eq!(*f.last.lock().unwrap(), Some(LaunchTarget::Phone));
            run(false, &f);
            assert_eq!(*f.last.lock().unwrap(), Some(LaunchTarget::Map));
            assert_eq!(f.calls.load(Ordering::SeqCst), 2);
        }

        #[test]
        fn unsupported_shows_unsupported_not_success() {
            let s = run(false, &UnsupportedExternalAppLaunch);
            assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
            assert!(s.error.is_empty());
            assert_ne!(s.status, screen::HANDED_OFF_STATUS);
        }

        #[test]
        fn failure_goes_to_error_with_fixed_label() {
            let f = fake(|| Err(ExternalAppLaunchError::Internal("external app shell")));
            let s = run(false, &f);
            assert!(s.status.is_empty());
            assert!(s.error.starts_with(screen::FAILED_PREFIX));
            assert!(!s.error.contains("shell"));
        }

        #[test]
        fn stale_generation_completion_is_dropped() {
            let mut s = ExternalAppLaunchState::default();
            screen::open_phone(&mut s);
            screen::mark_launching(&mut s);
            let stale = s.generation.wrapping_sub(1);
            screen::finish_launch(&mut s, stale, Ok(CoreOutcome::HandedOff));
            assert!(s.status.is_empty());
            assert_eq!(s.phase, screen::ExternalLaunchPhase::Launching);
        }
    }
}

#[cfg(all(test, any(target_os = "ios", target_os = "android")))]
mod bridge_tests {
    use super::bridge;
    use super::*;

    #[test]
    fn stale_request_id_is_dropped_and_second_deliver_ignored() {
        let id = bridge::begin().expect("begin");
        assert!(!bridge::deliver(id + 1000, Ok(LaunchOutcome::HandedOff)));
        assert!(bridge::SLOT.snapshot().is_some_and(|(_, r)| r.is_none()));
        assert!(bridge::deliver(id, Ok(LaunchOutcome::NoHandler)));
        assert!(!bridge::deliver(id, Ok(LaunchOutcome::HandedOff)));
        let (_, ready) = bridge::SLOT.snapshot().expect("begin 済み");
        assert_eq!(ready, Some(Ok(LaunchOutcome::NoHandler)));
        bridge::SLOT.clear(id);
    }
}

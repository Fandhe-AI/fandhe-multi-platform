//! 「集中モードの状態」の effect ドライバ。
//! `crate::contract::FocusStatusSource` を一定間隔で読み、結果を
//! `fandhe_core::screens::focus_mode_status_show`（端末依存ゼロ）へ注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる）。
//!
//! **間隔つき pull**（`fandhe-cap-system-accent-color` の `driver.rs` と同型）: 最終読取から `READ_INTERVAL` 未満なら
//! OS を読まない。状態が変わらなければ送信を省くが、次の読み取りまでの再描画を必ず予約する
//! （入力が無いと egui が描画せずポーリングが止まる、契約表 4）。
//!
//! dispatch（`implementation`）: Windows は
//! 本 crate の `windows.rs`、Android は本 crate の `android.rs`（JNI の同期 pull）、iOS は `ios.rs`（C ABI の同期 pull）、
//! それ以外（macOS / Linux を含む）は `UnsupportedFocusStatus`。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(not(any(target_os = "windows", target_os = "android", target_os = "ios")))]
use crate::contract::UnsupportedFocusStatus;
use crate::contract::{FocusStatusSource, READ_INTERVAL};
use crate::error::FocusModeStatusError;
use fandhe_core::screens::focus_mode_status_show::{
    FocusModeStatusShowState, ReadFailure, apply_read,
};

use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す。フレームワークの外のアプリも直接使える入口。
pub fn platform_focus_mode_status() -> Arc<dyn FocusStatusSource> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(crate::windows::WindowsFocusStatus)
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_os = "ios")]
    {
        Arc::new(crate::ios::IosFocusStatus)
    }
    #[cfg(not(any(target_os = "windows", target_os = "android", target_os = "ios")))]
    {
        Arc::new(UnsupportedFocusStatus)
    }
}

/// 契約の結果を画面の入力へ写す。失敗は固定文言へ畳み、OS 固有値を画面へ漏らさない
/// （security.md A09）。
fn to_result(r: Result<bool, FocusModeStatusError>) -> Result<bool, ReadFailure> {
    match r {
        Ok(v) => Ok(v),
        Err(FocusModeStatusError::Unsupported) => Err(ReadFailure::Unsupported),
        Err(FocusModeStatusError::PermissionDenied) => Err(ReadFailure::PermissionDenied),
        Err(FocusModeStatusError::AwaitingPermission) => Err(ReadFailure::AwaitingPermission),
        Err(FocusModeStatusError::Internal) => {
            Err(ReadFailure::Failed("集中モードの取得".to_string()))
        }
    }
}

/// 最終読取の時刻（プロセス全体で 1 つ）。
#[derive(Default)]
struct Timing {
    last_read: Option<Instant>,
}

static TIMING: Mutex<Timing> = Mutex::new(Timing { last_read: None });

/// 間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
fn drive(
    state: &FocusModeStatusShowState,
    sender: &CompletionSender<FocusModeStatusShowState>,
    src: &dyn FocusStatusSource,
    now: Instant,
    timing: &mut Timing,
) {
    let due = timing
        .last_read
        .is_none_or(|prev| now.saturating_duration_since(prev) >= READ_INTERVAL);
    let result = if due {
        timing.last_read = Some(now);
        Some(to_result(src.read()))
    } else {
        None
    };
    // 送信を省く分岐でも次回の読み取りを予約する（契約表 4）。
    let since_read = timing
        .last_read
        .map_or(Duration::ZERO, |p| now.saturating_duration_since(p));
    sender.request_repaint_after(READ_INTERVAL.saturating_sub(since_read));

    let Some(result) = result else { return };
    let mut next = state.clone();
    apply_read(&mut next, result.clone());
    // 失敗状態のまま毎フレーム送らない。
    if next == *state {
        return;
    }
    let _ = sender.send(Box::new(move |s: &mut FocusModeStatusShowState| {
        apply_read(s, result.clone())
    }));
}

/// `registry.rs` の `effect` 区画から `focus_mode_status_show` 画面用に配線される effect ドライバ。
pub fn focus_mode_status_show_effect(
    state: &FocusModeStatusShowState,
    sender: &CompletionSender<FocusModeStatusShowState>,
) {
    let mut timing = TIMING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    drive(
        state,
        sender,
        platform_focus_mode_status().as_ref(),
        Instant::now(),
        &mut timing,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedFocusStatus as Unsupported;
    use fandhe_core::screens::focus_mode_status_show::FocusView;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<FocusModeStatusShowState>>;

    fn sender_with_channel() -> (CompletionSender<FocusModeStatusShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    struct Fake {
        result: Result<bool, FocusModeStatusError>,
        reads: AtomicUsize,
    }

    impl Fake {
        fn new(result: Result<bool, FocusModeStatusError>) -> Self {
            Self {
                result,
                reads: AtomicUsize::new(0),
            }
        }
    }

    impl FocusStatusSource for Fake {
        fn read(&self) -> Result<bool, FocusModeStatusError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.result
        }
    }

    fn apply_all(rx: &Rx, s: &mut FocusModeStatusShowState) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            c(s);
            n += 1;
        }
        n
    }

    #[test]
    fn skips_os_read_within_interval() {
        let (tx, _rx) = sender_with_channel();
        let fake = Fake::new(Ok(true));
        let state = FocusModeStatusShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(&state, &tx, &fake, t0, &mut timing);
        drive(
            &state,
            &tx,
            &fake,
            t0 + Duration::from_millis(500),
            &mut timing,
        );
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        drive(&state, &tx, &fake, t0 + READ_INTERVAL, &mut timing);
        assert_eq!(fake.reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn same_value_is_not_sent_but_change_is() {
        let (tx, rx) = sender_with_channel();
        let mut state = FocusModeStatusShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(&state, &tx, &Fake::new(Ok(true)), t0, &mut timing);
        assert_eq!(apply_all(&rx, &mut state), 1);
        drive(
            &state,
            &tx,
            &Fake::new(Ok(true)),
            t0 + READ_INTERVAL,
            &mut timing,
        );
        assert!(rx.try_recv().is_err());
        drive(
            &state,
            &tx,
            &Fake::new(Ok(false)),
            t0 + READ_INTERVAL * 2,
            &mut timing,
        );
        assert_eq!(apply_all(&rx, &mut state), 1);
        assert_eq!(state.view, FocusView::Off);
    }

    #[test]
    fn failures_never_become_read() {
        for r in [
            Err(FocusModeStatusError::Unsupported),
            Err(FocusModeStatusError::Internal),
            Err(FocusModeStatusError::PermissionDenied),
            Err(FocusModeStatusError::AwaitingPermission),
        ] {
            let (tx, rx) = sender_with_channel();
            let mut state = FocusModeStatusShowState::default();
            drive(
                &state,
                &tx,
                &Fake::new(r),
                Instant::now(),
                &mut Timing::default(),
            );
            apply_all(&rx, &mut state);
            assert!(!matches!(state.view, FocusView::On | FocusView::Off));
        }
    }

    #[test]
    fn previous_value_is_not_kept_after_failure() {
        let (tx, rx) = sender_with_channel();
        let mut state = FocusModeStatusShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(&state, &tx, &Fake::new(Ok(true)), t0, &mut timing);
        apply_all(&rx, &mut state);
        assert_eq!(state.view, FocusView::On);
        let failing = Fake::new(Err(FocusModeStatusError::Internal));
        drive(&state, &tx, &failing, t0 + READ_INTERVAL, &mut timing);
        apply_all(&rx, &mut state);
        assert!(!matches!(state.view, FocusView::On | FocusView::Off));
    }

    #[test]
    fn unsupported_impl_reports_unsupported() {
        let (tx, rx) = sender_with_channel();
        let mut state = FocusModeStatusShowState::default();
        drive(
            &state,
            &tx,
            &Unsupported,
            Instant::now(),
            &mut Timing::default(),
        );
        apply_all(&rx, &mut state);
        assert_eq!(state.view, FocusView::Unsupported);
    }
}

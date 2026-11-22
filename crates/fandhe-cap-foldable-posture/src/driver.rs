//! Phase 11 の拡充ループ（親 #141、Issue #723）「折りたたみの姿勢」の effect ドライバ。
//! `crate::contract::FoldablePostureSource` を一定間隔で読み、結果を
//! `fandhe_core::screens::foldable_posture_show`（端末依存ゼロ）へ注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる）。
//!
//! **間隔つき pull**（`fandhe-cap-safe-area-insets` の `driver.rs` と同型）: 最終読取から `READ_INTERVAL` 未満なら
//! 読まない。状態が変わらなければ送信を省くが、次の読み取りまでの再描画は予約する
//! （入力が無いと egui が描画せずポーリングが止まる、契約表 4）。ただし直近の結果が
//! `Unsupported` のときは予約しない（ネイティブの非対応はプロセス中に変わらず、
//! 失敗状態のまま再描画し続けないため）。
//!
//! `Ok(None)`（未受信）は画面を「読み取り中」に戻し、再描画を予約する。
//!
//! dispatch（[`platform_foldable_posture`]）は**最終形**。Android は `crate::android`
//! （#1098 で実装済み）、他のネイティブ OS は対応表で未評価・対象外・できないのため
//! `UnsupportedFoldablePosture` に固定する。iOS が `possible` になったら別の (a) で分岐を足す。
//! Web は `web.rs`（#724。#1485 で `fandhe-web-dom` から移した）が返す。
//!
//! wasm32 の画面 effect は、DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、間隔は
//! `web.rs` の `setInterval` が刻む（`std::time::Instant` は wasm32 で panic するため、下の間隔つき pull は native に限る）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use crate::contract::READ_INTERVAL;
use crate::contract::{self as dev, FoldablePostureSource};
use crate::error::FoldablePostureError;
use fandhe_core::screens::foldable_posture_show::{
    self as core_screen, FAILED_LABEL, FoldablePostureShowState, ReadFailure, apply_pending,
    apply_read,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す。Android・Web 以外は非対応。
pub fn platform_foldable_posture() -> Arc<dyn FoldablePostureSource> {
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebFoldablePosture)
    }
    #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
    {
        Arc::new(crate::contract::UnsupportedFoldablePosture)
    }
}

fn map_posture(p: dev::Posture) -> core_screen::Posture {
    match p {
        dev::Posture::Flat => core_screen::Posture::Flat,
        dev::Posture::Folded => core_screen::Posture::Folded,
    }
}

fn map_fold(f: dev::FoldInfo) -> core_screen::FoldInfo {
    match f {
        dev::FoldInfo::Unknown => core_screen::FoldInfo::Unknown,
        dev::FoldInfo::Known(f) => core_screen::FoldInfo::Known(core_screen::Fold {
            orientation: match f.orientation {
                dev::FoldOrientation::Vertical => core_screen::FoldOrientation::Vertical,
                dev::FoldOrientation::Horizontal => core_screen::FoldOrientation::Horizontal,
            },
            start: f.start,
            thickness: f.thickness,
            extent: f.extent,
        }),
    }
}

/// 契約の結果を画面の入力へ写す。`Unsupported` 以外の失敗は固定文言へ畳み、
/// OS 固有値を画面へ漏らさない（security.md A09）。
/// `Ok(None)`（未受信）は `Ok(None)` のまま返し、呼び出し側が「読み取り中」へ戻す。
fn to_result(
    r: Result<Option<dev::PostureReading>, FoldablePostureError>,
) -> Result<Option<core_screen::PostureReading>, ReadFailure> {
    match r {
        Ok(None) => Ok(None),
        Ok(Some(r)) => Ok(Some(core_screen::PostureReading {
            posture: map_posture(r.posture),
            fold: map_fold(r.fold),
        })),
        Err(FoldablePostureError::Unsupported(_)) => Err(ReadFailure::Unsupported),
        Err(_) => Err(ReadFailure::Failed(FAILED_LABEL.to_string())),
    }
}

/// 読み取り結果を画面状態へ反映する。未受信は「読み取り中」へ戻す。
fn apply(
    s: &mut FoldablePostureShowState,
    r: Result<Option<core_screen::PostureReading>, ReadFailure>,
) {
    match r {
        Ok(None) => apply_pending(s),
        Ok(Some(v)) => apply_read(s, Ok(v)),
        Err(e) => apply_read(s, Err(e)),
    }
}

/// 最終読取の時刻と直近の結果が非対応だったか（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Timing {
    last_read: Option<Instant>,
    unsupported: bool,
}

#[cfg(not(target_arch = "wasm32"))]
static TIMING: Mutex<Timing> = Mutex::new(Timing {
    last_read: None,
    unsupported: false,
});

/// 間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
/// 次に読み直すまでの待ち時間を返す（予約しないときは `None`）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &FoldablePostureShowState,
    sender: &CompletionSender<FoldablePostureShowState>,
    src: &dyn FoldablePostureSource,
    now: Instant,
    timing: &mut Timing,
) -> Option<Duration> {
    // 非対応だった後は間隔を待たずに毎回読む（読みは固定の Unsupported を返すだけで軽い）。
    // 画面を離れて間隔内に戻ると状態は「読み取り中」へ戻るが、非対応では再描画を予約しないため、
    // 間隔で読みを省くと次の入力まで「読み取り中」のまま止まる。
    let due = timing.unsupported
        || timing
            .last_read
            .is_none_or(|prev| now.saturating_duration_since(prev) >= READ_INTERVAL);
    let result = if due {
        timing.last_read = Some(now);
        let r = to_result(src.read());
        timing.unsupported = matches!(r, Err(ReadFailure::Unsupported));
        Some(r)
    } else {
        None
    };
    // 送信を省く分岐でも次回の読み取りを予約する（契約表 4）。非対応は変わらないので予約しない。
    let wait = if timing.unsupported {
        None
    } else {
        let since_read = timing
            .last_read
            .map_or(Duration::ZERO, |p| now.saturating_duration_since(p));
        Some(READ_INTERVAL.saturating_sub(since_read))
    };

    if let Some(result) = result {
        let mut next = state.clone();
        apply(&mut next, result.clone());
        // 同じ状態のまま毎フレーム送らない。
        if next != *state {
            let _ = sender.send(Box::new(move |s: &mut FoldablePostureShowState| {
                apply(s, result.clone())
            }));
        }
    }
    wait
}

/// `registry.rs` の `effect` 区画から `foldable_posture_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn foldable_posture_show_effect(
    state: &FoldablePostureShowState,
    sender: &CompletionSender<FoldablePostureShowState>,
) {
    let wait = {
        let mut timing = TIMING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        drive(
            state,
            sender,
            platform_foldable_posture().as_ref(),
            Instant::now(),
            &mut timing,
        )
    };
    if let Some(wait) = wait {
        sender.request_repaint_after(wait);
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。マウントごとに 1 度だけ
/// `web.rs` のタイマーを張り、最初の値と変化だけを画面へ書き戻す。
#[cfg(target_arch = "wasm32")]
pub fn foldable_posture_show_effect(
    _state: &FoldablePostureShowState,
    applier: &fandhe_platform_web::Applier<FoldablePostureShowState>,
) {
    let mount_id = applier.mount_id();
    let applier = applier.clone();
    crate::web::start_screen(mount_id, move |r| {
        let result = to_result(r);
        applier.apply(move |s| apply(s, result));
    });
}

// native の間隔つき pull（`drive`）のテスト。wasm32 の道は `web.rs` の純関数のテストが受け持つ。
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedFoldablePosture;
    use core_screen::FoldablePostureView as View;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1485）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebFoldablePosture)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    /// 画面の失敗文言は端末の値（数字）を含まない（security.md A09。#1485 で Web の経路から移した）。
    #[test]
    fn failed_label_has_no_digits() {
        assert!(!FAILED_LABEL.chars().any(|c| c.is_ascii_digit()));
    }

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<FoldablePostureShowState>>;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    fn sender_with_channel() -> (CompletionSender<FoldablePostureShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    struct Fake {
        result: Result<Option<dev::PostureReading>, FoldablePostureError>,
        reads: AtomicUsize,
    }

    impl Fake {
        fn new(result: Result<Option<dev::PostureReading>, FoldablePostureError>) -> Self {
            Self {
                result,
                reads: AtomicUsize::new(0),
            }
        }
        fn reading(posture: dev::Posture) -> Self {
            Self::new(Ok(Some(dev::PostureReading {
                posture,
                fold: dev::FoldInfo::Unknown,
            })))
        }
    }

    impl FoldablePostureSource for Fake {
        fn read(&self) -> Result<Option<dev::PostureReading>, FoldablePostureError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            match &self.result {
                Ok(r) => Ok(*r),
                Err(FoldablePostureError::Unsupported(n)) => {
                    Err(FoldablePostureError::Unsupported(n))
                }
                Err(FoldablePostureError::Cancelled(n)) => Err(FoldablePostureError::Cancelled(n)),
                Err(FoldablePostureError::PermissionDenied(n)) => {
                    Err(FoldablePostureError::PermissionDenied(n))
                }
                Err(_) => Err(FoldablePostureError::Internal("x")),
            }
        }
    }

    fn apply_all(rx: &Rx, s: &mut FoldablePostureShowState) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            c(s);
            n += 1;
        }
        n
    }

    #[test]
    fn skips_read_within_interval() {
        let (tx, _rx) = sender_with_channel();
        let fake = Fake::reading(dev::Posture::Flat);
        let state = FoldablePostureShowState::default();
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
    fn same_value_is_not_sent_but_change_is_and_next_read_is_scheduled() {
        let (tx, rx) = sender_with_channel();
        let mut state = FoldablePostureShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        let w = drive(
            &state,
            &tx,
            &Fake::reading(dev::Posture::Flat),
            t0,
            &mut timing,
        );
        assert_eq!(w, Some(READ_INTERVAL));
        assert_eq!(apply_all(&rx, &mut state), 1);
        let w = drive(
            &state,
            &tx,
            &Fake::reading(dev::Posture::Flat),
            t0 + READ_INTERVAL,
            &mut timing,
        );
        assert!(rx.try_recv().is_err());
        assert!(w.is_some());
        drive(
            &state,
            &tx,
            &Fake::reading(dev::Posture::Folded),
            t0 + READ_INTERVAL * 2,
            &mut timing,
        );
        assert_eq!(apply_all(&rx, &mut state), 1);
        assert!(matches!(
            state.view,
            View::Read(r) if r.posture == core_screen::Posture::Folded
        ));
    }

    #[test]
    fn failures_never_become_read() {
        for e in [
            FoldablePostureError::Unsupported("foldable_posture"),
            FoldablePostureError::Internal("x"),
            FoldablePostureError::Cancelled("x"),
            FoldablePostureError::PermissionDenied("x"),
        ] {
            let (tx, rx) = sender_with_channel();
            let mut state = FoldablePostureShowState::default();
            drive(
                &state,
                &tx,
                &Fake::new(Err(e)),
                Instant::now(),
                &mut Timing::default(),
            );
            apply_all(&rx, &mut state);
            assert!(matches!(state.view, View::Unsupported | View::Failed(_)));
        }
    }

    #[test]
    fn previous_value_is_not_kept_after_failure() {
        let (tx, rx) = sender_with_channel();
        let mut state = FoldablePostureShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(
            &state,
            &tx,
            &Fake::reading(dev::Posture::Folded),
            t0,
            &mut timing,
        );
        apply_all(&rx, &mut state);
        let failing = Fake::new(Err(FoldablePostureError::Internal("x")));
        drive(&state, &tx, &failing, t0 + READ_INTERVAL, &mut timing);
        apply_all(&rx, &mut state);
        assert!(!matches!(state.view, View::Read(_)));
    }

    #[test]
    fn unsupported_impl_reports_unsupported_and_does_not_reschedule() {
        let (tx, rx) = sender_with_channel();
        let mut state = FoldablePostureShowState::default();
        let w = drive(
            &state,
            &tx,
            &UnsupportedFoldablePosture,
            Instant::now(),
            &mut Timing::default(),
        );
        apply_all(&rx, &mut state);
        assert_eq!(state.view, View::Unsupported);
        assert_eq!(w, None);
    }

    #[test]
    fn revisit_within_interval_after_unsupported_reads_again() {
        // 非対応を見た後に画面を離れ、間隔内に戻る（状態は既定の読み取り中へ戻る）。
        let (tx, rx) = sender_with_channel();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        let mut first = FoldablePostureShowState::default();
        drive(&first, &tx, &UnsupportedFoldablePosture, t0, &mut timing);
        apply_all(&rx, &mut first);
        let mut revisit = FoldablePostureShowState::default();
        drive(
            &revisit,
            &tx,
            &UnsupportedFoldablePosture,
            t0 + Duration::from_millis(200),
            &mut timing,
        );
        apply_all(&rx, &mut revisit);
        assert_eq!(revisit.view, View::Unsupported);
    }

    #[test]
    fn pending_returns_to_reading_and_reschedules() {
        let (tx, rx) = sender_with_channel();
        let mut state = FoldablePostureShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(
            &state,
            &tx,
            &Fake::reading(dev::Posture::Folded),
            t0,
            &mut timing,
        );
        apply_all(&rx, &mut state);
        assert!(matches!(state.view, View::Read(_)));
        let w = drive(
            &state,
            &tx,
            &Fake::new(Ok(None)),
            t0 + READ_INTERVAL,
            &mut timing,
        );
        apply_all(&rx, &mut state);
        assert_eq!(state.view, View::Reading);
        assert!(w.is_some());
    }

    #[test]
    fn pending_while_reading_sends_nothing() {
        let (tx, rx) = sender_with_channel();
        let state = FoldablePostureShowState::default();
        let w = drive(
            &state,
            &tx,
            &Fake::new(Ok(None)),
            Instant::now(),
            &mut Timing::default(),
        );
        assert!(rx.try_recv().is_err());
        assert!(w.is_some());
    }

    #[test]
    fn internal_failure_reschedules() {
        let (tx, _rx) = sender_with_channel();
        let state = FoldablePostureShowState::default();
        let w = drive(
            &state,
            &tx,
            &Fake::new(Err(FoldablePostureError::Internal("x"))),
            Instant::now(),
            &mut Timing::default(),
        );
        assert!(w.is_some());
    }

    #[test]
    fn known_fold_is_mapped() {
        let r = dev::PostureReading {
            posture: dev::Posture::Folded,
            fold: dev::FoldInfo::Known(dev::Fold {
                orientation: dev::FoldOrientation::Horizontal,
                start: 1.0,
                thickness: 2.0,
                extent: 3.0,
            }),
        };
        let out = to_result(Ok(Some(r))).unwrap().unwrap();
        assert_eq!(out.posture, core_screen::Posture::Folded);
        assert!(matches!(
            out.fold,
            core_screen::FoldInfo::Known(f)
                if f.orientation == core_screen::FoldOrientation::Horizontal
                    && f.start == 1.0 && f.thickness == 2.0 && f.extent == 3.0
        ));
    }
}

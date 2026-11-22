//! Phase 11 の拡充ループ（親 #1132、Issue #1308）「アクセシビリティ設定の追従」の effect ドライバ。
//! `crate::contract::AccessibilityPrefsSource` を一定間隔で読み、結果を
//! `fandhe_core::screens::accessibility_prefs_show`（端末依存ゼロ）へ注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる）。
//!
//! **間隔つき pull**（`fandhe-cap-network-status` の `driver.rs` と同型）: 最終読取から `READ_INTERVAL` 未満なら OS を
//! 読まない。丸を動かしているあいだは毎フレーム送信して連続描画にする。止めているとき
//! （視差軽減オン）は状態が変わらなければ送信を省くが、次の読み取りまでの再描画を必ず予約する
//! （入力が無いと egui が描画せずポーリングが止まる、契約表 4）。
//!
//! dispatch（[`platform_accessibility_prefs`]）は全対象 OS の最終形。iOS は本 crate の `ios.rs`
//! （#1309）、Android は本 crate の `android.rs`（#1310）、Web は本 crate の `web.rs`（#1311。#1485 で
//! `fandhe-web-dom` から移した）が返す。
//!
//! wasm32 の画面 effect は、DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、tick は
//! `web.rs` の `setInterval` が刻み、経過時間は `performance.now()` で測る（`std::time::Instant` は wasm32 で
//! panic するため、下の間隔つき pull は native に限る）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedAccessibilityPrefs;
use crate::contract::{AccessibilityPrefs, AccessibilityPrefsSource, READ_INTERVAL};
use crate::error::AccessibilityPrefsError;
use fandhe_core::screens::accessibility_prefs_show::{
    AccessibilityPrefsShowState, Prefs, ReadFailure, advance_phase, animates, apply_read,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 1 フレームで進める時間の上限（バックグラウンド復帰などの飛び対策）。
const MAX_DT: f32 = 0.1;
/// 初回フレームの時間幅。
const DEFAULT_DT: f32 = 1.0 / 60.0;

/// 現在のプラットフォームに応じた実装を返す。
pub fn platform_accessibility_prefs() -> Arc<dyn AccessibilityPrefsSource> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(crate::windows::WindowsAccessibilityPrefs)
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::apple::AppleAccessibilityPrefs)
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebAccessibilityPrefs)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        Arc::new(UnsupportedAccessibilityPrefs)
    }
}

/// 契約の結果を画面の入力へ写す。失敗は固定文言へ畳み、OS 固有値を画面へ漏らさない
/// （security.md A09）。
fn to_result(r: Result<AccessibilityPrefs, AccessibilityPrefsError>) -> Result<Prefs, ReadFailure> {
    match r {
        Ok(p) => Ok(Prefs {
            reduce_motion: p.reduce_motion,
            increase_contrast: p.increase_contrast,
        }),
        Err(AccessibilityPrefsError::Unsupported) => Err(ReadFailure::Unsupported),
        Err(_) => Err(ReadFailure::Failed("設定の取得".to_string())),
    }
}

/// 最終読取・最終フレームの時刻（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Timing {
    last_read: Option<Instant>,
    last_tick: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
static TIMING: Mutex<Timing> = Mutex::new(Timing {
    last_read: None,
    last_tick: None,
});

/// 間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &AccessibilityPrefsShowState,
    sender: &CompletionSender<AccessibilityPrefsShowState>,
    src: &dyn AccessibilityPrefsSource,
    now: Instant,
    timing: &mut Timing,
) {
    let dt = match timing.last_tick {
        Some(prev) => now
            .saturating_duration_since(prev)
            .as_secs_f32()
            .clamp(0.0, MAX_DT),
        None => DEFAULT_DT,
    };
    timing.last_tick = Some(now);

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

    let step = move |s: &mut AccessibilityPrefsShowState| {
        if let Some(r) = result.clone() {
            apply_read(s, r);
        }
        if animates(s) {
            advance_phase(s, dt);
        }
    };
    let mut next = state.clone();
    step(&mut next);
    // 動かしているあいだは連続描画のため常に送る。止めているときだけ同値の送信を省く。
    if !animates(&next) && next == *state {
        return;
    }
    let _ = sender.send(Box::new(step));
}

/// `registry.rs` の `effect` 区画から `accessibility_prefs_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn accessibility_prefs_show_effect(
    state: &AccessibilityPrefsShowState,
    sender: &CompletionSender<AccessibilityPrefsShowState>,
) {
    let mut timing = TIMING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    drive(
        state,
        sender,
        platform_accessibility_prefs().as_ref(),
        Instant::now(),
        &mut timing,
    );
}

/// 読み取り結果で丸が動くか。core の `animates` に判定を任せる（ロジックを複製しない）。
#[cfg(target_arch = "wasm32")]
fn moving(r: &Result<Prefs, ReadFailure>) -> bool {
    let mut s = AccessibilityPrefsShowState::default();
    apply_read(&mut s, r.clone());
    animates(&s)
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。マウントごとに 1 度だけ
/// `web.rs` のタイマーを張り、tick ごとに丸の位相を進め、`READ_INTERVAL` ごとに読み直す。新しい値が無く丸が
/// 止まっているときは `apply` を省く（次の読み取りは同じタイマーが担う）。タイマーを張れなければ、最初の値を
/// 出し続けず失敗表示にする（嘘の成功を避ける）。
#[cfg(target_arch = "wasm32")]
pub fn accessibility_prefs_show_effect(
    _state: &AccessibilityPrefsShowState,
    applier: &fandhe_platform_web::Applier<AccessibilityPrefsShowState>,
) {
    use crate::web::{frame_dt, now_ms, read, read_due, start_ticker, ticking};

    let mount_id = applier.mount_id();
    if ticking(mount_id) {
        return;
    }
    let initial = to_result(read());
    let mut last = initial.clone();
    let mut last_read_ms = now_ms();
    let mut last_tick_ms = None;
    let tick_applier = applier.clone();
    let started = start_ticker(mount_id, move || {
        let now = now_ms();
        // 時計が無いときは 0 に固定せず、毎 tick 読み取り・dt は既定値で動かす。
        let dt = now.map_or(DEFAULT_DT, |n| {
            frame_dt(last_tick_ms, n, DEFAULT_DT, MAX_DT)
        });
        last_tick_ms = now;
        let mut fresh = None;
        if now.is_none_or(|n| read_due(last_read_ms, n, READ_INTERVAL.as_millis() as f64)) {
            last_read_ms = now;
            let r = to_result(read());
            if r != last {
                last = r.clone();
                fresh = Some(r);
            }
        }
        if fresh.is_none() && !moving(&last) {
            return;
        }
        tick_applier.apply(move |s| {
            if let Some(r) = fresh {
                apply_read(s, r);
            }
            if animates(s) {
                advance_phase(s, dt);
            }
        });
    });
    if started {
        applier.apply(move |s| apply_read(s, initial));
    } else {
        applier.apply(|s| apply_read(s, Err(ReadFailure::Failed("設定の取得".to_string()))));
    }
}

// native の間隔つき pull（`drive`）のテスト。wasm32 の道は `web.rs` の純関数のテストが受け持つ。
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use super::*;
    use crate::contract::UnsupportedAccessibilityPrefs as Unsupported;
    use fandhe_core::screens::accessibility_prefs_show::{PrefsView, status_text};
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<AccessibilityPrefsShowState>>;

    fn sender_with_channel() -> (CompletionSender<AccessibilityPrefsShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1485）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebAccessibilityPrefs)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    struct Fake {
        result: Result<AccessibilityPrefs, AccessibilityPrefsError>,
        reads: AtomicUsize,
    }

    impl Fake {
        fn new(result: Result<AccessibilityPrefs, AccessibilityPrefsError>) -> Self {
            Self {
                result,
                reads: AtomicUsize::new(0),
            }
        }
        fn prefs(rm: Option<bool>, ic: Option<bool>) -> Self {
            Self::new(Ok(AccessibilityPrefs {
                reduce_motion: rm,
                increase_contrast: ic,
            }))
        }
    }

    impl AccessibilityPrefsSource for Fake {
        fn read(&self) -> Result<AccessibilityPrefs, AccessibilityPrefsError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            match &self.result {
                Ok(p) => Ok(*p),
                Err(AccessibilityPrefsError::Unsupported) => {
                    Err(AccessibilityPrefsError::Unsupported)
                }
                Err(_) => Err(AccessibilityPrefsError::Internal),
            }
        }
    }

    fn apply_all(rx: &Rx, s: &mut AccessibilityPrefsShowState) -> usize {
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
        let fake = Fake::prefs(Some(false), Some(false));
        let state = AccessibilityPrefsShowState::default();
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
    fn stopped_ball_with_same_value_is_not_sent() {
        let (tx, rx) = sender_with_channel();
        let fake = Fake::prefs(Some(true), Some(false));
        let mut state = AccessibilityPrefsShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(&state, &tx, &fake, t0, &mut timing);
        assert_eq!(apply_all(&rx, &mut state), 1);
        let phase = state.phase;
        // 読まない間隔内・同値の読み取り直後のどちらも送信しない。
        drive(
            &state,
            &tx,
            &fake,
            t0 + Duration::from_millis(300),
            &mut timing,
        );
        drive(&state, &tx, &fake, t0 + READ_INTERVAL, &mut timing);
        assert!(rx.try_recv().is_err());
        assert_eq!(state.phase, phase);
    }

    #[test]
    fn moving_ball_is_sent_every_frame() {
        let (tx, rx) = sender_with_channel();
        let fake = Fake::prefs(Some(false), Some(false));
        let mut state = AccessibilityPrefsShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        for i in 0..3u32 {
            drive(
                &state,
                &tx,
                &fake,
                t0 + Duration::from_millis(16 * i as u64),
                &mut timing,
            );
            assert_eq!(apply_all(&rx, &mut state), 1);
        }
        assert!(state.phase > 0.0);
    }

    #[test]
    fn ball_moves_again_after_reduce_motion_is_turned_off() {
        let (tx, rx) = sender_with_channel();
        let mut state = AccessibilityPrefsShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(&state, &tx, &Fake::prefs(Some(true), None), t0, &mut timing);
        apply_all(&rx, &mut state);
        assert!(!animates(&state));
        drive(
            &state,
            &tx,
            &Fake::prefs(Some(false), None),
            t0 + READ_INTERVAL,
            &mut timing,
        );
        apply_all(&rx, &mut state);
        assert!(animates(&state));
        let phase = state.phase;
        drive(
            &state,
            &tx,
            &Fake::prefs(Some(false), None),
            t0 + READ_INTERVAL + Duration::from_millis(16),
            &mut timing,
        );
        apply_all(&rx, &mut state);
        assert!(state.phase != phase);
    }

    #[test]
    fn failures_never_become_on() {
        for r in [
            Err(AccessibilityPrefsError::Unsupported),
            Err(AccessibilityPrefsError::Internal),
        ] {
            let (tx, rx) = sender_with_channel();
            let mut state = AccessibilityPrefsShowState::default();
            drive(
                &state,
                &tx,
                &Fake::new(r),
                Instant::now(),
                &mut Timing::default(),
            );
            apply_all(&rx, &mut state);
            assert!(!status_text(&state).contains("オン"));
            assert!(matches!(
                state.view,
                PrefsView::Unsupported | PrefsView::Failed(_)
            ));
            assert!(animates(&state));
        }
    }

    #[test]
    fn previous_value_is_not_kept_after_failure() {
        let (tx, rx) = sender_with_channel();
        let mut state = AccessibilityPrefsShowState::default();
        let t0 = Instant::now();
        let mut timing = Timing::default();
        drive(
            &state,
            &tx,
            &Fake::prefs(Some(true), Some(true)),
            t0,
            &mut timing,
        );
        apply_all(&rx, &mut state);
        let failing = Fake::new(Err(AccessibilityPrefsError::Internal));
        drive(&state, &tx, &failing, t0 + READ_INTERVAL, &mut timing);
        apply_all(&rx, &mut state);
        assert!(!matches!(state.view, PrefsView::Read(_)));
    }

    #[test]
    fn unsupported_impl_reports_unsupported() {
        let (tx, rx) = sender_with_channel();
        let mut state = AccessibilityPrefsShowState::default();
        drive(
            &state,
            &tx,
            &Unsupported,
            Instant::now(),
            &mut Timing::default(),
        );
        apply_all(&rx, &mut state);
        assert_eq!(state.view, PrefsView::Unsupported);
    }
}

//! Phase 11 の拡充ループ（親 #90、Issue #307）「AR 表示」の effect ドライバ。
//! `fandhe_core::screens::ar_show`（端末依存ゼロ）の `wanted` の立ち上がりで
//! `crate::contract::ArTracking::start`、立ち下がりで `stop` を呼び、実行中は
//! [`READ_INTERVAL`] ごとに `read` して結果を注入する（`registry.rs` の `effect` 区画から
//! 毎フレーム同期に呼ばれる）。`fandhe-cap-compass-heading` の `driver.rs` と同型の間隔つき pull。
//!
//! 読んだら送信を省く分岐でも次回を必ず予約する（契約表 4）。失敗（開始失敗・読み取り失敗・期限切れ）
//! を確定する前に必ず `stop()` する（契約表 3・9）。期限は単調時計（`Instant`）由来のミリ秒だけで測る。
//! 差分: [`ArSample::AwaitingPermission`]（権限ダイアログ待ち）は期限に数えず、起点を捨てて待つ。
//!
//! 映像は `Reading` を得た読み取りでだけ `read_frame` で読み、検査して同じ世代の `apply_frame` で送る。
//! 背景では映像を消す。
//!
//! dispatch（[`platform_ar`]）は全対象 OS の最終形。iOS は `ios.rs`（ARKit、Issue #308。
//! 非対応端末は `Unsupported`）、Android は `android.rs`（ARCore、Issue #1702。ARCore の無い・非対応の端末は
//! `Unsupported`）、Web（wasm32）は `src/web.rs` の `WebAr`（#1520 で `fandhe-web-dom` から移した）、
//! 他 OS は対象外で `UnsupportedAr` 固定。
//!
//! wasm32 の画面 effect は DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、
//! `setInterval(READ_INTERVAL)` で `WebAr` を読み、期限は `performance.now()` で測る
//! （`std::time::Instant` は wasm32 で panic するため、上の `drive` と `ar_show_effect` は native に限る）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
use crate::contract::UnsupportedAr;
use crate::contract::{ArFailure, ArReading, ArTracking, LimitedReason, Tracking};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{ArSample, READ_INTERVAL};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::RgbaPixels;
use fandhe_core::screens::ar_show::{
    ArFailureView, ArReadingView, LimitedReasonView, TrackingView,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::ar_show::{
    ArShowState, ArView, apply_failure, apply_frame, apply_reading, reading_lines,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_device::camera_preview_stream::{PREVIEW_MAX_SIDE, ScaledFrame};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_device::compass::WaitTracker;

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す（プロセスで 1 個。セッションを二重に作らないため
/// `OnceLock` で保持する）。画面の状態型に依存しないため、フレームワークの外のアプリも使える。
pub fn platform_ar() -> Arc<dyn ArTracking> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn ArTracking>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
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
                Arc::new(crate::web::WebAr)
            }
            #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
            {
                Arc::new(UnsupportedAr)
            }
        })
        .clone()
}

fn to_view(r: ArReading) -> ArReadingView {
    ArReadingView {
        tracking: match r.tracking {
            Tracking::NotAvailable => TrackingView::NotAvailable,
            Tracking::Normal => TrackingView::Normal,
            Tracking::Limited(why) => TrackingView::Limited(match why {
                LimitedReason::Initializing => LimitedReasonView::Initializing,
                LimitedReason::ExcessiveMotion => LimitedReasonView::ExcessiveMotion,
                LimitedReason::InsufficientFeatures => LimitedReasonView::InsufficientFeatures,
                LimitedReason::Relocalizing => LimitedReasonView::Relocalizing,
                LimitedReason::Other => LimitedReasonView::Other,
            }),
        },
        position: r.position,
        horizontal_planes: r.horizontal_planes,
    }
}

/// 契約の失敗を画面の入力へ写す。OS 固有値は画面へ漏らさない（security.md A09）。
fn to_failure(f: ArFailure) -> ArFailureView {
    match f {
        ArFailure::Unsupported => ArFailureView::Unsupported,
        ArFailure::PermissionDenied => ArFailureView::PermissionDenied,
        ArFailure::Failed => ArFailureView::Failed,
    }
}

/// OS 由来の映像を検査して画面の画素にする。寸法・長さが外れたら `None`（映像なし）。
#[cfg(not(target_arch = "wasm32"))]
fn to_pixels(f: ScaledFrame) -> Option<RgbaPixels> {
    if f.width.max(f.height) > PREVIEW_MAX_SIDE {
        return None;
    }
    RgbaPixels::new(f.width, f.height, f.rgba)
}

/// driver の記憶（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct DriverState {
    /// OS のセッションを開始済みの世代。
    started_session: Option<u64>,
    /// 失敗を送信済みの世代（画面側が反映するまで再 `start` しない）。
    failed_session: Option<u64>,
    /// セッションを始めた時刻（経過ミリ秒の基準）。
    epoch: Option<Instant>,
    last_read: Option<Instant>,
    /// 反映済みの復帰回数。
    resume_seen: u64,
    /// 背景中は読み取りも待機の計測も止める（復帰で起点を引き直す）。
    background: bool,
    tracker: WaitTracker,
}

#[cfg(not(target_arch = "wasm32"))]
static DRIVER: Mutex<Option<DriverState>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn send_failure(sender: &CompletionSender<ArShowState>, session: u64, f: ArFailureView) {
    let _ = sender.send(Box::new(move |s: &mut ArShowState| {
        apply_failure(s, session, f);
    }));
}

/// 背景からの復帰回数。プラットフォームが復帰イベントで増やし、ドライバは増えたときだけ
/// 待機の起点を引き直す。
#[cfg(not(target_arch = "wasm32"))]
static RESUME_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 背景中か。背景中は `NoReading` の待機を進めない。
#[cfg(not(target_arch = "wasm32"))]
static BACKGROUND: AtomicBool = AtomicBool::new(false);

/// 背景遷移を記録する。本 crate の `ios.rs` の受け口（`DidEnterBackground` 由来）と `android.rs` の受け口
/// （ホストの `onPause` 由来）が呼ぶ。
#[cfg(all(
    any(target_os = "ios", target_os = "android", test),
    not(target_arch = "wasm32")
))]
#[cfg_attr(target_os = "ios", allow(dead_code))]
pub(crate) fn note_backgrounded() {
    BACKGROUND.store(true, Ordering::SeqCst);
}

/// 背景からの復帰を記録する。本 crate の `ios.rs`・`android.rs` の前景復帰の受け口が呼ぶ。
/// 復帰回数を先に増やしてから背景フラグを下ろす。
#[cfg(all(
    any(target_os = "ios", target_os = "android", test),
    not(target_arch = "wasm32")
))]
#[cfg_attr(target_os = "ios", allow(dead_code))]
pub(crate) fn note_resumed() {
    RESUME_EPOCH.fetch_add(1, Ordering::SeqCst);
    BACKGROUND.store(false, Ordering::SeqCst);
}

/// 開始・停止・間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &ArShowState,
    sender: &CompletionSender<ArShowState>,
    ar: &dyn ArTracking,
    now: Instant,
    resume_epoch: u64,
    ds: &mut DriverState,
) {
    if !state.wanted {
        // 立ち下がり: セッションを止める。待機では再描画を予約しない。
        if ds.started_session.take().is_some() {
            ar.stop();
        }
        ds.failed_session = None;
        ds.epoch = None;
        ds.last_read = None;
        ds.tracker.reset();
        return;
    }
    let session = state.session;
    if ds.failed_session == Some(session) {
        return;
    }
    if ds.background {
        // 契約: 背景では映像を捨てる（復帰直後に古い映像を出さない）。
        if state.frame.is_some() {
            let _ = sender.send(Box::new(move |s: &mut ArShowState| {
                apply_frame(s, session, None);
            }));
        }
        return;
    }
    if ds.started_session != Some(session) {
        // 立ち上がり（または世代交代）: 古いセッションを先に止めてから開始する。
        if ds.started_session.take().is_some() {
            ar.stop();
        }
        if let Err(e) = ar.start() {
            ar.stop();
            ds.failed_session = Some(session);
            send_failure(sender, session, to_failure(e));
            return;
        }
        ds.started_session = Some(session);
        ds.epoch = Some(now);
        ds.last_read = None;
        ds.tracker.begin(0.0);
        ds.resume_seen = resume_epoch;
    }

    // 復帰の記録は起点を引き直す読み取りまで消費しない（間隔待ちの early return で失わない）。
    let resumed = ds.resume_seen != resume_epoch;
    // 背景中に drive が走らず映像を捨てそびれた場合の保険。復帰を観測したら間隔判定より前に一度捨てる。
    if resumed && state.frame.is_some() {
        let _ = sender.send(Box::new(move |s: &mut ArShowState| {
            apply_frame(s, session, None);
        }));
    }
    if let Some(prev) = ds.last_read {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < READ_INTERVAL {
            sender.request_repaint_after(READ_INTERVAL - elapsed);
            return;
        }
    }
    ds.last_read = Some(now);
    ds.resume_seen = resume_epoch;
    // 送信を省略する分岐でも次回の読み取りを予約する。
    sender.request_repaint_after(READ_INTERVAL);

    let now_ms = ds.epoch.map_or(0.0, |e| {
        now.saturating_duration_since(e).as_secs_f64() * 1000.0
    });
    if resumed {
        ds.tracker.begin(now_ms);
    }
    let mut frame: Option<RgbaPixels> = None;
    let next: Option<ArReadingView> = match ar.read() {
        Ok(ArSample::Reading(r)) => {
            ds.tracker.observe(true, now_ms);
            frame = ar.read_frame().and_then(to_pixels);
            Some(to_view(r))
        }
        Ok(ArSample::AwaitingPermission) => {
            // 権限ダイアログ待ちは期限に数えない。応答後の最初の `Waiting` が新しい起点になる。
            ds.tracker.reset();
            None
        }
        Ok(ArSample::Waiting) => {
            if ds.tracker.observe(false, now_ms) {
                ar.stop();
                ds.started_session = None;
                ds.failed_session = Some(session);
                send_failure(sender, session, ArFailureView::NoReading);
                return;
            }
            None
        }
        Err(e) => {
            ar.stop();
            ds.started_session = None;
            ds.failed_session = Some(session);
            send_failure(sender, session, to_failure(e));
            return;
        }
    };

    // 表示 3 行が同じなら送らない。
    let shown = match (&state.view, &next) {
        (ArView::Live(cur), Some(n)) => reading_lines(cur) == reading_lines(n),
        (ArView::Starting, None) => true,
        _ => false,
    };
    if !shown {
        let _ = sender.send(Box::new(move |s: &mut ArShowState| {
            apply_reading(s, session, next);
        }));
    }
    // 映像は 3 行とは別に送る。`apply_reading` の後に積むので Live の後に届く。
    // ponytail: 毎回 Arc を確保して送る（10 fps・長辺 320 なら許容）。負荷が出たら差分送信へ。
    if frame.is_some() || state.frame.is_some() {
        let _ = sender.send(Box::new(move |s: &mut ArShowState| {
            apply_frame(s, session, frame);
        }));
    }
}

/// `registry.rs` の `effect` 区画から `ar_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn ar_show_effect(state: &ArShowState, sender: &CompletionSender<ArShowState>) {
    let mut guard = DRIVER.lock().unwrap_or_else(|p| p.into_inner());
    let ds = guard.get_or_insert_with(DriverState::default);
    ds.background = BACKGROUND.load(Ordering::SeqCst);
    drive(
        state,
        sender,
        platform_ar().as_ref(),
        Instant::now(),
        RESUME_EPOCH.load(Ordering::SeqCst),
        ds,
    );
}

/// DOM 出力の画面の `p`（主表示・位置・水平面の 3 行）に出す文。値の反映は全再構築せずこれだけを書き換える（#844）。
/// Web は映像を `apply_frame` で送らないため、`p` の前に `img` は出ない。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::ar_show::ArShowState) -> Vec<String> {
    use fandhe_core::screens::ar_show::{main_text, planes_text, position_text};
    vec![main_text(s), position_text(s), planes_text(s)]
}

/// DOM 出力の画面の 1 回の tick の判定（`setInterval` から呼ばれる。時刻は `performance.now()` の ms）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Default)]
struct ScreenTick {
    tracker: fandhe_device::compass::WaitTracker,
    /// 反映済みの可視復帰の回数。
    resume_seen: u64,
    /// 反映済みのブラウザ側の終了の回数。
    ended_seen: u64,
    /// 最後に画面へ送った表示行（外側 `None` は未送信、内側 `None` は値なし）。
    last_sent: Option<Option<[String; 3]>>,
}

/// [`ScreenTick::step`] の結果。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, PartialEq)]
enum Step {
    /// 表示が変わらない。送らない。
    Skip,
    /// 画面へ送る値（`None` は値なし）。
    Send(Option<ArReadingView>),
    /// セッションを止めてから失敗を確定する。
    Fail(ArFailureView),
    /// ブラウザ側で終わった（戻る操作）。失敗にせず待機へ戻す。
    Ended,
}

#[cfg(any(target_arch = "wasm32", test))]
impl ScreenTick {
    /// 開始時。`resumed`・`ended` は `web::screen_signals()` の回数。
    fn begin(&mut self, now_ms: f64, resumed: u64, ended: u64) {
        self.tracker.begin(now_ms);
        self.resume_seen = resumed;
        self.ended_seen = ended;
        self.last_sent = None;
    }

    /// 非表示中・開始中（`AwaitingPermission`）は期限を数えない。可視へ戻ったら起点を引き直す。
    fn step(
        &mut self,
        read: Result<crate::contract::ArSample, ArFailure>,
        hidden: bool,
        resumed: u64,
        ended: u64,
        now_ms: f64,
    ) -> Step {
        use crate::contract::ArSample;
        if ended != self.ended_seen {
            return Step::Ended;
        }
        let (pending, latest) = match read {
            Err(f) => return Step::Fail(to_failure(f)),
            Ok(ArSample::AwaitingPermission) => (true, None),
            Ok(ArSample::Waiting) => (false, None),
            Ok(ArSample::Reading(r)) => (false, Some(to_view(r))),
        };
        if hidden {
            self.tracker.reset();
        } else if pending || resumed != self.resume_seen {
            self.resume_seen = resumed;
            self.tracker.begin(now_ms);
        } else if self.tracker.observe(latest.is_some(), now_ms) {
            return Step::Fail(ArFailureView::NoReading);
        }
        let key = latest
            .as_ref()
            .map(fandhe_core::screens::ar_show::reading_lines);
        if self.last_sent.as_ref() == Some(&key) {
            return Step::Skip;
        }
        self.last_sent = Some(key);
        Step::Send(latest)
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面が使う、マウントごとの状態。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use wasm_bindgen::prelude::*;

    use super::{ScreenTick, Step, paragraphs, to_failure};
    use crate::contract::{ArFailure, ArTracking, READ_INTERVAL};
    use crate::web::{WebAr, screen_signals, start_on};
    use fandhe_core::screens::ar_show::{
        ArFailureView, ArShowState, apply_ended, apply_failure, apply_reading,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release, root_of};

    /// closure は 1 度だけ作り、世代の切り替えでは set/clear だけを行う（tick の中で失敗を確定すると
    /// apply → effect が同期で進むため、実行中の closure を drop しない。drop は `release_mount` だけ）。
    struct Entry {
        /// 動かしている世代。`None` は停止。
        session: Option<u64>,
        interval: Option<i32>,
        tick: ScreenTick,
        ticker: Closure<dyn FnMut()>,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    fn now_ms() -> Option<f64> {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
    }

    /// interval とセッションを止める（冪等）。
    fn halt(e: &mut Entry) {
        if let Some(h) = e.interval.take()
            && let Some(w) = web_sys::window()
        {
            w.clear_interval_with_handle(h);
        }
        WebAr.stop();
    }

    fn new_entry(mount_id: u64, applier: &Applier<ArShowState>) -> Entry {
        let applier = applier.clone();
        let ticker = Closure::<dyn FnMut()>::new(move || {
            if !is_live(mount_id) {
                return;
            }
            let now = now_ms();
            let read = WebAr.read();
            let (hidden, resumed, ended) = screen_signals();
            // ENTRIES の borrow は apply の前に落とす（apply → effect が再び借りるため）。
            let action = ENTRIES.with(|m| {
                let mut m = m.borrow_mut();
                let e = m.get_mut(&mount_id)?;
                let session = e.session?;
                // 単調時計を失ったら期限を数えられない。待ち続けず失敗で確定する。
                let step = match now {
                    Some(now) => e.tick.step(read, hidden, resumed, ended, now),
                    None => Step::Fail(ArFailureView::Failed),
                };
                if matches!(step, Step::Fail(_) | Step::Ended) {
                    // 失敗の確定より前にセッションを終える。
                    halt(e);
                    e.session = None;
                }
                Some((session, step))
            });
            match action {
                Some((session, Step::Fail(v))) => {
                    applier.apply(move |s| apply_failure(s, session, v));
                }
                Some((session, Step::Ended)) => applier.apply(move |s| apply_ended(s, session)),
                Some((session, Step::Send(v))) => {
                    // 全再構築すると「停止」の click が成立しないため、3 行の文だけを書き換える（#844）。
                    // 値の反映は `wanted` を変えず、ボタンは入れ替わらない。
                    applier.apply_in_place(
                        move |s| apply_reading(s, session, v),
                        |root, s| fandhe_platform_web::patch_paragraphs(root, &paragraphs(s)),
                    );
                }
                _ => {}
            }
        });
        Entry {
            session: None,
            interval: None,
            tick: ScreenTick::default(),
            ticker,
        }
    }

    fn release_mount(mount_id: u64) {
        if let Some(mut e) = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id))
            && e.session.is_some()
        {
            halt(&mut e);
        }
    }

    /// 再描画のたびに呼ばれ、`wanted` の立ち上がり・立ち下がり・世代の切り替えでだけ動く。
    pub(super) fn effect(state: &ArShowState, applier: &Applier<ArShowState>) {
        on_mount_release("ar", release_mount);
        let mount_id = applier.mount_id();
        let session = state.session;
        let started = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            let e = m
                .entry(mount_id)
                .or_insert_with(|| new_entry(mount_id, applier));
            if !state.wanted {
                if e.session.take().is_some() {
                    halt(e);
                }
                return None;
            }
            if e.session == Some(session) {
                return None;
            }
            if e.session.is_some() {
                halt(e);
            }
            e.session = Some(session);
            // 「開始」押下の同期区間で呼ぶ（transient activation）。dom-overlay の root はマウント先。
            let result = start_on(root_of(mount_id).map(JsValue::from)).and_then(|()| {
                let w = web_sys::window().ok_or(ArFailure::Failed)?;
                let now = now_ms().ok_or(ArFailure::Failed)?;
                let h = w
                    .set_interval_with_callback_and_timeout_and_arguments_0(
                        e.ticker.as_ref().unchecked_ref(),
                        READ_INTERVAL.as_millis() as i32,
                    )
                    .map_err(|_| ArFailure::Failed)?;
                e.interval = Some(h);
                let (_, resumed, ended) = screen_signals();
                e.tick.begin(now, resumed, ended);
                Ok(())
            });
            if result.is_err() {
                halt(e);
                e.session = None;
            }
            Some(result)
        });
        if let Some(Err(f)) = started {
            let v = to_failure(f);
            applier.apply(move |s| apply_failure(s, session, v));
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。
/// `wanted` の立ち上がりで、マウント先を `dom-overlay` の root にして Web の実装（`web.rs` の `WebAr`）のセッションを始め、
/// `setInterval(READ_INTERVAL)` で読む。マウントの破棄は `on_mount_release` に登録した解放で止める。
#[cfg(target_arch = "wasm32")]
pub fn ar_show_effect(
    state: &fandhe_core::screens::ar_show::ArShowState,
    applier: &fandhe_platform_web::Applier<fandhe_core::screens::ar_show::ArShowState>,
) {
    web_screen::effect(state, applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedAr as Unsupported;
    use fandhe_core::screens::ar_show::{main_text, start, stop};
    use fandhe_device::compass::NO_READING_TIMEOUT_MS;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<ArShowState>>;

    fn channel() -> (CompletionSender<ArShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn apply_all(rx: &Rx, s: &mut ArShowState) {
        while let Ok(c) = rx.try_recv() {
            c(s);
        }
    }

    struct Fake {
        start: Result<(), ArFailure>,
        read: StdMutex<Result<ArSample, ArFailure>>,
        starts: AtomicUsize,
        reads: AtomicUsize,
        frame: StdMutex<Option<ScaledFrame>>,
        frame_reads: AtomicUsize,
        stops: AtomicUsize,
    }

    impl Fake {
        fn new(read: Result<ArSample, ArFailure>) -> Self {
            Self {
                start: Ok(()),
                read: StdMutex::new(read),
                starts: AtomicUsize::new(0),
                reads: AtomicUsize::new(0),
                frame: StdMutex::new(None),
                frame_reads: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
            }
        }
        fn counts(&self) -> (usize, usize, usize) {
            (
                self.starts.load(Ordering::SeqCst),
                self.reads.load(Ordering::SeqCst),
                self.stops.load(Ordering::SeqCst),
            )
        }
    }

    impl ArTracking for Fake {
        fn start(&self) -> Result<(), ArFailure> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.start
        }
        fn read(&self) -> Result<ArSample, ArFailure> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            *self.read.lock().unwrap()
        }
        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
        fn read_frame(&self) -> Option<ScaledFrame> {
            self.frame_reads.fetch_add(1, Ordering::SeqCst);
            self.frame.lock().unwrap().clone()
        }
    }

    fn sf(w: u32, h: u32, len: usize) -> ScaledFrame {
        ScaledFrame {
            width: w,
            height: h,
            rgba: vec![0; len],
        }
    }

    fn set_frame(fake: &Fake, f: Option<ScaledFrame>) {
        *fake.frame.lock().unwrap() = f;
    }

    fn reading(x: f64) -> ArSample {
        ArSample::Reading(ArReading {
            tracking: Tracking::Normal,
            position: Some([x, 0.0, 0.0]),
            horizontal_planes: Some(1),
        })
    }

    fn wanted() -> ArShowState {
        let mut s = ArShowState::default();
        start(&mut s);
        s
    }

    fn at(t0: Instant, ms: f64) -> Instant {
        t0 + Duration::from_secs_f64(ms / 1000.0)
    }

    /// 値の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    #[test]
    fn reading_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::ar_show::current_screen;
        let mut before = ArShowState::default();
        start(&mut before);
        let live = ArReadingView {
            tracking: TrackingView::Normal,
            position: Some([1.0, 0.0, -2.0]),
            horizontal_planes: None,
        };
        for v in [Some(live), None] {
            let mut after = before.clone();
            apply_reading(&mut after, before.session, v);
            let texts = paragraphs(&after);
            let shown = render_headless(&current_screen(&before), &before);
            let mut patched = vec![shown[0].clone()];
            patched.extend(texts.iter().cloned());
            patched.extend(shown.into_iter().skip(1 + texts.len()));
            assert_eq!(render_headless(&current_screen(&after), &after), patched);
            before = after;
        }
    }

    #[test]
    fn start_once_stop_once_and_live() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        assert_eq!(fake.counts(), (1, 2, 0));
        assert_eq!(main_text(&s), "追跡: 良好");
        stop(&mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 2, 0, &mut ds);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 3, 0, &mut ds);
        assert_eq!(fake.counts(), (1, 2, 1));
    }

    #[test]
    fn idle_never_reads_or_starts() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.0)));
        let state = ArShowState::default();
        drive(
            &state,
            &tx,
            &fake,
            Instant::now(),
            0,
            &mut DriverState::default(),
        );
        assert_eq!(fake.counts(), (0, 0, 0));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn start_failures_never_become_live_and_do_not_retry() {
        for f in [
            ArFailure::Unsupported,
            ArFailure::PermissionDenied,
            ArFailure::Failed,
        ] {
            let (tx, rx) = channel();
            let mut fake = Fake::new(Ok(reading(0.0)));
            fake.start = Err(f);
            let mut s = wanted();
            let mut ds = DriverState::default();
            let t0 = Instant::now();
            drive(&s, &tx, &fake, t0, 0, &mut ds);
            drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
            apply_all(&rx, &mut s);
            assert!(!s.wanted);
            assert!(matches!(s.view, ArView::Failed(_)));
            assert_eq!(fake.counts(), (1, 0, 1));
        }
    }

    #[test]
    fn read_error_stops_then_fails() {
        let (tx, rx) = channel();
        let fake = Fake::new(Err(ArFailure::PermissionDenied));
        let mut s = wanted();
        drive(
            &s,
            &tx,
            &fake,
            Instant::now(),
            0,
            &mut DriverState::default(),
        );
        apply_all(&rx, &mut s);
        assert_eq!(fake.counts(), (1, 1, 1));
        assert_eq!(s.view, ArView::Failed(ArFailureView::PermissionDenied));
    }

    #[test]
    fn no_value_for_timeout_stops_then_no_reading() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(ArSample::Waiting));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(s.view, ArView::Starting);
        let mut ms = 500.0;
        while ms <= NO_READING_TIMEOUT_MS {
            drive(&s, &tx, &fake, at(t0, ms), 0, &mut ds);
            ms += 500.0;
        }
        apply_all(&rx, &mut s);
        assert_eq!((s.view, fake.counts().2), (ArView::Starting, 0));
        drive(
            &s,
            &tx,
            &fake,
            at(t0, NO_READING_TIMEOUT_MS + 200.0),
            0,
            &mut ds,
        );
        apply_all(&rx, &mut s);
        assert_eq!(fake.counts().2, 1);
        assert_eq!(s.view, ArView::Failed(ArFailureView::NoReading));
    }

    #[test]
    fn awaiting_permission_does_not_expire_then_waiting_does() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(ArSample::AwaitingPermission));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        let mut ms = 0.0;
        while ms <= 10_000.0 {
            drive(&s, &tx, &fake, at(t0, ms), 0, &mut ds);
            ms += 500.0;
        }
        apply_all(&rx, &mut s);
        assert_eq!((s.view, fake.counts().2), (ArView::Starting, 0));
        // 許可後に Waiting へ変わった時点が新しい起点。そこから 3 秒ちょうどでは失敗しない。
        *fake.read.lock().unwrap() = Ok(ArSample::Waiting);
        drive(&s, &tx, &fake, at(t0, 11_000.0), 0, &mut ds);
        drive(
            &s,
            &tx,
            &fake,
            at(t0, 11_000.0 + NO_READING_TIMEOUT_MS),
            0,
            &mut ds,
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.view, ArView::Starting);
        drive(
            &s,
            &tx,
            &fake,
            at(t0, 11_000.0 + NO_READING_TIMEOUT_MS + 200.0),
            0,
            &mut ds,
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.view, ArView::Failed(ArFailureView::NoReading));
    }

    #[test]
    fn long_gap_without_resume_still_times_out() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(ArSample::Waiting));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        drive(&s, &tx, &fake, t0 + Duration::from_secs(10), 0, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(s.view, ArView::Failed(ArFailureView::NoReading));
    }

    #[test]
    fn resume_during_interval_is_not_lost() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(ArSample::Waiting));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        drive(&s, &tx, &fake, t0 + ms(2900), 0, &mut ds);
        drive(&s, &tx, &fake, t0 + ms(2950), 1, &mut ds);
        drive(&s, &tx, &fake, t0 + ms(3100), 1, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!((s.view, fake.counts().2), (ArView::Starting, 0));
    }

    #[test]
    fn background_pauses_wait_and_resume_restarts_it() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(ArSample::Waiting));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        note_backgrounded();
        ds.background = BACKGROUND.load(Ordering::SeqCst);
        drive(&s, &tx, &fake, t0 + Duration::from_secs(10), 0, &mut ds);
        note_resumed();
        ds.background = BACKGROUND.load(Ordering::SeqCst);
        drive(&s, &tx, &fake, t0 + Duration::from_secs(10), 1, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!((s.view, fake.counts().2), (ArView::Starting, 0));
    }

    #[test]
    fn same_display_is_not_sent_but_changed_is() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.501)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(50), 0, &mut ds);
        assert_eq!(fake.counts().1, 1);
        // 表示上同じ 0.50 m なら送らない。
        *fake.read.lock().unwrap() = Ok(reading(0.499));
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        assert!(rx.try_recv().is_err());
        *fake.read.lock().unwrap() = Ok(reading(0.7));
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 2, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(matches!(&s.view, ArView::Live(r) if r.position == Some([0.7, 0.0, 0.0])));
    }

    #[test]
    fn stale_session_completion_is_not_live() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(1.0)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        drive(&s, &tx, &fake, Instant::now(), 0, &mut ds);
        stop(&mut s);
        start(&mut s);
        apply_all(&rx, &mut s);
        assert_eq!(s.view, ArView::Starting);
    }

    #[test]
    fn new_session_stops_old_before_start() {
        let (tx, _rx) = channel();
        let fake = Fake::new(Ok(ArSample::Waiting));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        stop(&mut s);
        start(&mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        assert_eq!((fake.counts().0, fake.counts().2), (2, 1));
    }

    #[test]
    fn unsupported_impl_never_becomes_live() {
        let (tx, rx) = channel();
        let mut s = wanted();
        drive(
            &s,
            &tx,
            &Unsupported,
            Instant::now(),
            0,
            &mut DriverState::default(),
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.view, ArView::Failed(ArFailureView::Unsupported));
    }

    #[test]
    fn frame_sent_only_with_reading() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        set_frame(&fake, Some(sf(2, 2, 16)));
        let mut s = wanted();
        drive(
            &s,
            &tx,
            &fake,
            Instant::now(),
            0,
            &mut DriverState::default(),
        );
        apply_all(&rx, &mut s);
        assert!(s.frame.is_some());
        assert_eq!(fake.frame_reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn frame_not_read_without_reading() {
        let cases = [
            Ok(ArSample::Waiting),
            Ok(ArSample::AwaitingPermission),
            Err(ArFailure::PermissionDenied),
            Err(ArFailure::Failed),
        ];
        for c in cases {
            let (tx, rx) = channel();
            let fake = Fake::new(c);
            set_frame(&fake, Some(sf(2, 2, 16)));
            let mut s = wanted();
            drive(
                &s,
                &tx,
                &fake,
                Instant::now(),
                0,
                &mut DriverState::default(),
            );
            apply_all(&rx, &mut s);
            assert_eq!(fake.frame_reads.load(Ordering::SeqCst), 0);
            assert!(s.frame.is_none());
        }
        // 期限切れ
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(ArSample::Waiting));
        set_frame(&fake, Some(sf(2, 2, 16)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        drive(
            &s,
            &tx,
            &fake,
            at(t0, NO_READING_TIMEOUT_MS + 200.0),
            0,
            &mut ds,
        );
        apply_all(&rx, &mut s);
        assert_eq!(fake.frame_reads.load(Ordering::SeqCst), 0);
        assert!(s.frame.is_none());
    }

    #[test]
    fn invalid_frame_is_no_video_and_clears_previous() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        set_frame(&fake, Some(sf(2, 2, 16)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_some());
        for (i, bad) in [sf(321, 1, 321 * 4), sf(2, 2, 15), sf(0, 2, 0)]
            .into_iter()
            .enumerate()
        {
            set_frame(&fake, Some(bad));
            drive(
                &s,
                &tx,
                &fake,
                t0 + READ_INTERVAL * (i as u32 * 2 + 1),
                0,
                &mut ds,
            );
            apply_all(&rx, &mut s);
            assert!(s.frame.is_none());
            set_frame(&fake, Some(sf(2, 2, 16)));
            drive(
                &s,
                &tx,
                &fake,
                t0 + READ_INTERVAL * (i as u32 * 2 + 2),
                0,
                &mut ds,
            );
            apply_all(&rx, &mut s);
            assert!(s.frame.is_some());
        }
    }

    #[test]
    fn frame_updates_even_if_lines_unchanged() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_none());
        set_frame(&fake, Some(sf(1, 1, 4)));
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_some());
    }

    #[test]
    fn frame_cleared_when_reading_has_no_frame() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        set_frame(&fake, Some(sf(1, 1, 4)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_some());
        set_frame(&fake, None);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_none());
    }

    #[test]
    fn stale_session_frame_is_dropped() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        set_frame(&fake, Some(sf(1, 1, 4)));
        let mut s = wanted();
        drive(
            &s,
            &tx,
            &fake,
            Instant::now(),
            0,
            &mut DriverState::default(),
        );
        stop(&mut s);
        start(&mut s);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_none());
    }

    #[test]
    fn background_clears_frame() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        set_frame(&fake, Some(sf(1, 1, 4)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_some());
        ds.background = true;
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_none());
    }

    #[test]
    fn resume_without_background_drive_clears_stale_frame() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(reading(0.5)));
        set_frame(&fake, Some(sf(1, 1, 4)));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_some());
        // 背景中は drive が走らず、復帰後の最初の drive が間隔待ちでも古い映像を捨てる。
        set_frame(&fake, None);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(50), 1, &mut ds);
        apply_all(&rx, &mut s);
        assert!(s.frame.is_none());
    }

    #[test]
    fn unsupported_impl_never_shows_frame() {
        let (tx, rx) = channel();
        let mut s = wanted();
        drive(
            &s,
            &tx,
            &Unsupported,
            Instant::now(),
            0,
            &mut DriverState::default(),
        );
        apply_all(&rx, &mut s);
        assert!(s.frame.is_none());
    }

    fn live(x: f64) -> Option<ArReadingView> {
        match reading(x) {
            ArSample::Reading(r) => Some(to_view(r)),
            _ => None,
        }
    }

    /// DOM 出力の画面: 非表示は期限を数えず、値なしが期限を超えたら失敗。同じ表示は送らない。
    #[test]
    fn screen_tick_hidden_and_expiry() {
        let mut t = ScreenTick::default();
        t.begin(0.0, 0, 0);
        let w = Ok(ArSample::Waiting);
        assert_eq!(t.step(w, false, 0, 0, 0.0), Step::Send(None));
        assert_eq!(t.step(w, true, 0, 0, 10_000.0), Step::Skip);
        assert_eq!(t.step(w, false, 0, 0, 10_000.0), Step::Skip);
        assert_eq!(
            t.step(w, false, 0, 0, 10_000.0 + NO_READING_TIMEOUT_MS + 1.0),
            Step::Fail(ArFailureView::NoReading)
        );
        let mut t = ScreenTick::default();
        t.begin(0.0, 0, 0);
        assert_eq!(
            t.step(Ok(reading(0.5)), false, 0, 0, 1.0),
            Step::Send(live(0.5))
        );
        assert_eq!(t.step(Ok(reading(0.5)), false, 0, 0, 2.0), Step::Skip);
        assert_eq!(t.step(w, false, 0, 0, 3.0), Step::Send(None));
    }

    /// 可視へ戻ったら起点を引き直す。開始中（権限ダイアログ待ち）は期限に数えない。
    #[test]
    fn screen_tick_restarts_on_resume_and_while_pending() {
        let mut t = ScreenTick::default();
        t.begin(0.0, 0, 0);
        let w = Ok(ArSample::Waiting);
        let p = Ok(ArSample::AwaitingPermission);
        assert_eq!(t.step(p, false, 0, 0, 0.0), Step::Send(None));
        assert_eq!(
            t.step(p, false, 0, 0, NO_READING_TIMEOUT_MS * 3.0),
            Step::Skip
        );
        let base = NO_READING_TIMEOUT_MS * 3.0;
        assert_eq!(
            t.step(w, false, 0, 0, base + NO_READING_TIMEOUT_MS),
            Step::Skip
        );
        // 可視復帰（回数が増えた）で起点が引き直され、期限切れにならない。
        let later = base + NO_READING_TIMEOUT_MS * 2.0;
        assert_eq!(t.step(w, false, 1, 0, later), Step::Skip);
        assert_eq!(
            t.step(w, false, 1, 0, later + NO_READING_TIMEOUT_MS + 1.0),
            Step::Fail(ArFailureView::NoReading)
        );
    }

    /// 開始の失敗は失敗として、ブラウザ側の終了は失敗でなく待機として返す。
    #[test]
    fn screen_tick_failure_and_ended() {
        let mut t = ScreenTick::default();
        t.begin(0.0, 0, 3);
        assert_eq!(
            t.step(Err(ArFailure::PermissionDenied), false, 0, 3, 1.0),
            Step::Fail(ArFailureView::PermissionDenied)
        );
        assert_eq!(t.step(Ok(ArSample::Waiting), false, 0, 4, 1.0), Step::Ended);
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebAr)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }
}

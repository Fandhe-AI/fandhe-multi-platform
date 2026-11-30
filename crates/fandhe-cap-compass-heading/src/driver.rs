//! Phase 11 の拡充ループ（親 #1154、Issue #1404）「方位（コンパス）」の effect ドライバ。
//! `fandhe_core::screens::compass_show`（端末依存ゼロ）の `wanted` の立ち上がりで
//! `crate::contract::Compass::start`、立ち下がりで `stop` を呼び、購読中は
//! [`READ_INTERVAL`] ごとに `read` して結果を注入する（`registry.rs` の `effect` 区画から
//! 毎フレーム同期に呼ばれる）。
//!
//! **間隔つき pull**（`fandhe-cap-network-status` の `driver.rs` と同型）: 最終読取から `READ_INTERVAL` 未満なら OS を
//! 読まず残り時間で再描画を予約する。読んだら送信を省く分岐でも次回を必ず予約する
//! （入力が無いと egui が描画せずポーリングが止まる、契約表 4）。待機（購読なし）では予約しない。
//!
//! 失敗（開始失敗・読み取り失敗・期限切れ）を確定する前に必ず `stop()` する（契約表 3・9）。
//! 期限は単調時計（`Instant`）由来のミリ秒だけで測る。完了は読み取り時の `session` を持たせ、
//! 古い世代の完了は画面側で捨てられる。
//!
//! dispatch（[`implementation`]）は全対象 OS の最終形。Windows は `src/windows.rs`、iOS は `src/ios.rs`、Android は
//! `src/android.rs`、Web（wasm32）は `src/web.rs` の `WebCompass`（#1506 で `fandhe-web-dom` から移した）、
//! macOS・Linux は非対応。
//!
//! wasm32 の画面 effect は DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、
//! `setInterval(READ_INTERVAL)` で `WebCompass` を読み、期限は `performance.now()` で測る
//! （`std::time::Instant` は wasm32 で panic するため、上の `drive` と `compass_show_effect` は native に限る）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(any(
    target_os = "windows",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedCompass;
use crate::contract::{Accuracy, Compass, CompassFailure, Heading};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{READ_INTERVAL, WaitTracker};
use fandhe_core::screens::compass_show::{
    AccuracyView, CompassFailureView, CompassShowState, HeadingView,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::compass_show::{CompassView, apply_failure, apply_reading};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す（プロセスで 1 個。購読を二重に作らないため
/// `OnceLock` で保持する）。
pub fn platform_compass_heading() -> Arc<dyn Compass> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn Compass>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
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
            #[cfg(target_arch = "wasm32")]
            {
                Arc::new(crate::web::WebCompass)
            }
            #[cfg(not(any(
                target_os = "windows",
                target_os = "ios",
                target_os = "android",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(UnsupportedCompass)
            }
        })
        .clone()
}

fn to_view(h: Heading) -> HeadingView {
    HeadingView {
        degrees: h.degrees,
        accuracy: match h.accuracy {
            Accuracy::Unknown => AccuracyView::Unknown,
            Accuracy::Unreliable => AccuracyView::Unreliable,
            Accuracy::Approximate => AccuracyView::Approximate,
            Accuracy::High => AccuracyView::High,
        },
    }
}

/// 契約の失敗を画面の入力へ写す。OS 固有値は画面へ漏らさない（security.md A09）。
fn to_failure(f: CompassFailure) -> CompassFailureView {
    match f {
        CompassFailure::Unsupported => CompassFailureView::Unsupported,
        CompassFailure::PermissionDenied => CompassFailureView::PermissionDenied,
        CompassFailure::Failed => CompassFailureView::Failed,
    }
}

/// driver の記憶（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct DriverState {
    /// OS の購読を開始済みの世代。
    started_session: Option<u64>,
    /// 失敗を送信済みの世代（画面側が反映するまで再 `start` しない）。
    failed_session: Option<u64>,
    /// 購読を始めた時刻（経過ミリ秒の基準）。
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
fn send_failure(sender: &CompletionSender<CompassShowState>, session: u64, f: CompassFailureView) {
    let _ = sender.send(Box::new(move |s: &mut CompassShowState| {
        apply_failure(s, session, f);
    }));
}

/// 背景からの復帰回数。プラットフォームが復帰イベントで増やし、ドライバは増えたときだけ
/// 待機の起点を引き直す（描画間隔からは推測しない。値なしが続けば必ず期限で `NoReading` になる）。
#[cfg(not(target_arch = "wasm32"))]
static RESUME_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 背景中か。背景中は `NoReading` の待機を進めない。
#[cfg(not(target_arch = "wasm32"))]
static BACKGROUND: AtomicBool = AtomicBool::new(false);

/// 背景遷移を記録する（iOS の `DidEnterBackground` から呼ばれる）。
#[cfg(all(any(target_os = "ios", test), not(target_arch = "wasm32")))]
pub(crate) fn note_backgrounded() {
    BACKGROUND.store(true, Ordering::SeqCst);
}

/// 背景からの復帰を記録する（iOS の前景復帰通知から呼ばれる）。
/// 復帰回数を先に増やしてから背景フラグを下ろす（フラグが下りた時点で起点の引き直しが見える）。
#[cfg(all(any(target_os = "ios", test), not(target_arch = "wasm32")))]
pub(crate) fn note_resumed() {
    RESUME_EPOCH.fetch_add(1, Ordering::SeqCst);
    BACKGROUND.store(false, Ordering::SeqCst);
}

/// 開始・停止・間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &CompassShowState,
    sender: &CompletionSender<CompassShowState>,
    compass: &dyn Compass,
    now: Instant,
    resume_epoch: u64,
    ds: &mut DriverState,
) {
    if !state.wanted {
        // 立ち下がり: 購読を止める。待機では再描画を予約しない。
        if ds.started_session.take().is_some() {
            compass.stop();
        }
        ds.failed_session = None;
        ds.epoch = None;
        ds.last_read = None;
        ds.tracker.reset();
        return;
    }
    let session = state.session;
    if ds.failed_session == Some(session) {
        // 失敗を送信済み。画面側が反映するまで何もしない。
        return;
    }
    if ds.background {
        // 背景中は待機を進めない。復帰後の最初の読み取りで起点を引き直す。
        return;
    }
    if ds.started_session != Some(session) {
        // 立ち上がり（または世代交代）: 古い購読を先に止めてから開始する。
        if ds.started_session.take().is_some() {
            compass.stop();
        }
        if let Err(e) = compass.start() {
            compass.stop();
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

    // 背景遷移の間は待機に数えない（復帰イベントがあったときだけ起点を引き直す）。
    // 復帰の記録は起点を引き直す読み取りまで消費しない（間隔待ちの early return で失わない）。
    let resumed = ds.resume_seen != resume_epoch;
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
    let next: Option<HeadingView> = match compass.read() {
        Ok(Some(h)) => {
            ds.tracker.observe(true, now_ms);
            Some(to_view(h))
        }
        Ok(None) => {
            if ds.tracker.observe(false, now_ms) {
                compass.stop();
                ds.started_session = None;
                ds.failed_session = Some(session);
                send_failure(sender, session, CompassFailureView::NoReading);
                return;
            }
            None
        }
        Err(e) => {
            compass.stop();
            ds.started_session = None;
            ds.failed_session = Some(session);
            send_failure(sender, session, to_failure(e));
            return;
        }
    };

    // 表示上の値（整数度・方位・精度）が同じなら送らない。
    let shown = match (state.view, next) {
        (CompassView::Live(cur), Some(n)) => {
            use fandhe_core::screens::compass_show::{display_degrees, point_label};
            display_degrees(cur.degrees) == display_degrees(n.degrees)
                && point_label(cur.degrees) == point_label(n.degrees)
                && cur.accuracy == n.accuracy
        }
        (CompassView::Waiting, None) => true,
        _ => false,
    };
    if shown {
        return;
    }
    let _ = sender.send(Box::new(move |s: &mut CompassShowState| {
        apply_reading(s, session, next);
    }));
}

/// `registry.rs` の `effect` 区画から `compass_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn compass_show_effect(state: &CompassShowState, sender: &CompletionSender<CompassShowState>) {
    let mut guard = DRIVER.lock().unwrap_or_else(|p| p.into_inner());
    let ds = guard.get_or_insert_with(DriverState::default);
    ds.background = BACKGROUND.load(Ordering::SeqCst);
    drive(
        state,
        sender,
        platform_compass_heading().as_ref(),
        Instant::now(),
        RESUME_EPOCH.load(Ordering::SeqCst),
        ds,
    );
}

/// DOM 出力の画面の `p`（方位・基準と精度の 2 行）に出す文。値の反映は全再構築せずこれだけを書き換える（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &CompassShowState) -> Vec<String> {
    use fandhe_core::screens::compass_show::{detail_text, heading_text};
    vec![heading_text(s), detail_text(s)]
}

/// DOM 出力の画面の 1 回の tick の判定（`setInterval` から呼ばれる。時刻は `performance.now()` の ms）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Default)]
struct ScreenTick {
    tracker: crate::contract::WaitTracker,
    /// 反映済みの可視復帰の回数。
    resume_seen: u64,
    /// 最後に画面へ送った表示上の値（外側 `None` は未送信）。
    last_sent: Option<Option<(u16, crate::contract::CompassPoint, Accuracy)>>,
}

/// [`ScreenTick::step`] の結果。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, PartialEq)]
enum Step {
    /// 表示が変わらない。送らない。
    Skip,
    /// 画面へ送る値（`None` は値なし）。
    Send(Option<Heading>),
    /// 購読を止めてから失敗を確定する。
    Fail(CompassFailureView),
}

#[cfg(any(target_arch = "wasm32", test))]
impl ScreenTick {
    /// 購読の開始時。`resumed` は `web::resume_count()`。
    fn begin(&mut self, now_ms: f64, resumed: u64) {
        self.tracker.begin(now_ms);
        self.resume_seen = resumed;
        self.last_sent = None;
    }

    /// 非表示中・許可の応答待ちは期限を数えない。可視へ戻ったら起点を引き直す
    /// （背景で interval が止まって非表示の tick が走らなくても、非表示の時間を期限へ含めない）。
    fn step(
        &mut self,
        read: Result<Option<Heading>, CompassFailure>,
        hidden: bool,
        pending: bool,
        resumed: u64,
        now_ms: f64,
    ) -> Step {
        let latest = match read {
            Err(f) => return Step::Fail(to_failure(f)),
            Ok(v) => v,
        };
        if hidden {
            self.tracker.reset();
        } else if pending || resumed != self.resume_seen {
            self.resume_seen = resumed;
            self.tracker.begin(now_ms);
        } else if self.tracker.observe(latest.is_some(), now_ms) {
            return Step::Fail(CompassFailureView::NoReading);
        }
        let key = latest.map(|h| {
            (
                crate::contract::display_degrees(h.degrees),
                crate::contract::compass_point(h.degrees),
                h.accuracy,
            )
        });
        if self.last_sent == Some(key) {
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

    use super::{ScreenTick, Step, paragraphs, to_view};
    use crate::contract::{Compass, CompassFailure, READ_INTERVAL};
    use crate::web::{WebCompass, is_pending, resume_count};
    use fandhe_core::screens::compass_show::{
        CompassFailureView, CompassShowState, apply_failure, apply_reading,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};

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

    /// interval と購読を止める（冪等）。
    fn halt(e: &mut Entry) {
        if let Some(h) = e.interval.take()
            && let Some(w) = web_sys::window()
        {
            w.clear_interval_with_handle(h);
        }
        WebCompass.stop();
    }

    fn fail(applier: &Applier<CompassShowState>, session: u64, f: CompassFailureView) {
        applier.apply(move |s| apply_failure(s, session, f));
    }

    fn new_entry(mount_id: u64, applier: &Applier<CompassShowState>) -> Entry {
        let applier = applier.clone();
        let ticker = Closure::<dyn FnMut()>::new(move || {
            if !is_live(mount_id) {
                return;
            }
            let hidden = web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.hidden());
            let now = now_ms();
            let read = WebCompass.read();
            let (pending, resumed) = (is_pending(), resume_count());
            // ENTRIES の borrow は apply の前に落とす（apply → effect が再び借りるため）。
            let action = ENTRIES.with(|m| {
                let mut m = m.borrow_mut();
                let e = m.get_mut(&mount_id)?;
                let session = e.session?;
                // 単調時計を失ったら期限を数えられない。待ち続けず失敗で確定する。
                let step = match now {
                    Some(now) => e.tick.step(read, hidden, pending, resumed, now),
                    None => Step::Fail(CompassFailureView::Failed),
                };
                if matches!(step, Step::Fail(_)) {
                    // 失敗の確定より前に購読を止める。
                    halt(e);
                    e.session = None;
                }
                Some((session, step))
            });
            match action {
                Some((session, Step::Fail(v))) => fail(&applier, session, v),
                Some((session, Step::Send(h))) => {
                    let v = h.map(to_view);
                    // 全再構築すると「停止」の click が成立しないため、2 行の文だけを書き換える（#844）。
                    // 値の反映は購読の希望を変えず、ボタンは入れ替わらない。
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
    pub(super) fn effect(state: &CompassShowState, applier: &Applier<CompassShowState>) {
        on_mount_release("compass_heading", release_mount);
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
            // 「開始」押下の同期区間で呼ぶ（iOS Safari の `requestPermission()`）。
            let result = WebCompass.start().and_then(|()| {
                let w = web_sys::window().ok_or(CompassFailure::Failed)?;
                let now = now_ms().ok_or(CompassFailure::Failed)?;
                let h = w
                    .set_interval_with_callback_and_timeout_and_arguments_0(
                        e.ticker.as_ref().unchecked_ref(),
                        READ_INTERVAL.as_millis() as i32,
                    )
                    .map_err(|_| CompassFailure::Failed)?;
                e.interval = Some(h);
                e.tick.begin(now, resume_count());
                Ok(())
            });
            if result.is_err() {
                halt(e);
                e.session = None;
            }
            Some(result)
        });
        if let Some(Err(f)) = started {
            fail(applier, session, super::to_failure(f));
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。
/// `wanted` の立ち上がりで [`crate::web::WebCompass`] の購読を始め、`setInterval(READ_INTERVAL)` で読む。
#[cfg(target_arch = "wasm32")]
pub fn compass_show_effect(
    state: &CompassShowState,
    applier: &fandhe_platform_web::Applier<CompassShowState>,
) {
    web_screen::effect(state, applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }
    use crate::contract::{NO_READING_TIMEOUT_MS, UnsupportedCompass as Unsupported};
    use fandhe_core::screens::compass_show::{heading_text, start, stop};
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<CompassShowState>>;

    fn channel() -> (CompletionSender<CompassShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn apply_all(rx: &Rx, s: &mut CompassShowState) {
        while let Ok(c) = rx.try_recv() {
            c(s);
        }
    }

    struct Fake {
        start: Result<(), CompassFailure>,
        read: StdMutex<Result<Option<Heading>, CompassFailure>>,
        starts: AtomicUsize,
        reads: AtomicUsize,
        stops: AtomicUsize,
    }

    impl Fake {
        fn new(read: Result<Option<Heading>, CompassFailure>) -> Self {
            Self {
                start: Ok(()),
                read: StdMutex::new(read),
                starts: AtomicUsize::new(0),
                reads: AtomicUsize::new(0),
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

    impl Compass for Fake {
        fn start(&self) -> Result<(), CompassFailure> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.start
        }
        fn read(&self) -> Result<Option<Heading>, CompassFailure> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            *self.read.lock().unwrap()
        }
        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn heading(d: f64) -> Heading {
        Heading {
            degrees: d,
            accuracy: Accuracy::High,
        }
    }

    fn wanted() -> CompassShowState {
        let mut s = CompassShowState::default();
        start(&mut s);
        s
    }

    #[test]
    fn same_degree_but_new_point_is_sent() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(Some(heading(22.4))));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(heading_text(&s), "方位 22°（北）");
        *fake.read.lock().unwrap() = Ok(Some(heading(22.6)));
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(heading_text(&s), "方位 23°（北東）");
    }

    #[test]
    fn start_once_stop_once_and_live() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(Some(heading(90.0))));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        assert_eq!(fake.counts(), (1, 2, 0));
        assert_eq!(heading_text(&s), "方位 90°（東）");
        stop(&mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 2, 0, &mut ds);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 3, 0, &mut ds);
        assert_eq!(fake.counts(), (1, 2, 1));
    }

    #[test]
    fn idle_never_reads_or_starts() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(Some(heading(1.0))));
        drive(
            &CompassShowState::default(),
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
            CompassFailure::Unsupported,
            CompassFailure::PermissionDenied,
            CompassFailure::Failed,
        ] {
            let (tx, rx) = channel();
            let mut fake = Fake::new(Ok(Some(heading(1.0))));
            fake.start = Err(f);
            let mut s = wanted();
            let mut ds = DriverState::default();
            let t0 = Instant::now();
            drive(&s, &tx, &fake, t0, 0, &mut ds);
            // 反映前にもう一度フレームが来ても再 start しない。
            drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
            apply_all(&rx, &mut s);
            assert!(!s.wanted);
            assert!(matches!(s.view, CompassView::Failed(_)));
            assert_eq!(fake.counts(), (1, 0, 1));
        }
    }

    #[test]
    fn read_error_stops_then_fails() {
        let (tx, rx) = channel();
        let fake = Fake::new(Err(CompassFailure::PermissionDenied));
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
        assert_eq!(
            s.view,
            CompassView::Failed(CompassFailureView::PermissionDenied)
        );
    }

    #[test]
    fn no_value_for_timeout_stops_then_no_reading() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(s.view, CompassView::Waiting);
        let at = |ms: f64| t0 + Duration::from_secs_f64(ms / 1000.0);
        // 期限ちょうどでは失敗にならない。
        let mut ms = 500.0;
        while ms <= NO_READING_TIMEOUT_MS {
            drive(&s, &tx, &fake, at(ms), 0, &mut ds);
            ms += 500.0;
        }
        apply_all(&rx, &mut s);
        assert_eq!(s.view, CompassView::Waiting);
        assert_eq!(fake.counts().2, 0);
        drive(
            &s,
            &tx,
            &fake,
            at(NO_READING_TIMEOUT_MS + 200.0),
            0,
            &mut ds,
        );
        apply_all(&rx, &mut s);
        assert_eq!(fake.counts().2, 1);
        assert_eq!(s.view, CompassView::Failed(CompassFailureView::NoReading));
    }

    #[test]
    fn long_gap_without_resume_still_times_out() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        drive(&s, &tx, &fake, t0 + Duration::from_secs(10), 0, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(s.view, CompassView::Failed(CompassFailureView::NoReading));
    }

    #[test]
    fn resume_event_restarts_wait() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        note_resumed();
        let epoch = RESUME_EPOCH.load(Ordering::SeqCst);
        drive(&s, &tx, &fake, t0 + Duration::from_secs(10), epoch, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(fake.counts().2, 0);
        assert_eq!(s.view, CompassView::Waiting);
    }

    #[test]
    fn resume_during_interval_is_not_lost() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        drive(&s, &tx, &fake, t0 + ms(2900), 0, &mut ds);
        // 復帰直後は間隔待ちで読まないが、通知は次の読み取りまで残る。
        drive(&s, &tx, &fake, t0 + ms(2950), 1, &mut ds);
        drive(&s, &tx, &fake, t0 + ms(3100), 1, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(fake.counts().2, 0);
        assert_eq!(s.view, CompassView::Waiting);
    }

    #[test]
    fn background_pauses_wait() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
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
        assert_eq!(fake.counts().2, 0);
        assert_eq!(s.view, CompassView::Waiting);
    }

    #[test]
    fn skips_read_within_interval_and_same_value_is_not_sent() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(Some(heading(90.2))));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(50), 0, &mut ds);
        assert_eq!(fake.counts().1, 1);
        // 表示上同じ整数度なら送らない。
        *fake.read.lock().unwrap() = Ok(Some(heading(89.9)));
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stale_session_completion_is_not_live() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(Some(heading(10.0))));
        let mut s = wanted();
        let mut ds = DriverState::default();
        drive(&s, &tx, &fake, Instant::now(), 0, &mut ds);
        // 完了が届く前に停止して再開始（世代 2）。
        stop(&mut s);
        start(&mut s);
        apply_all(&rx, &mut s);
        assert_eq!(s.view, CompassView::Waiting);
    }

    #[test]
    fn new_session_restarts_after_stop_in_between() {
        let (tx, _rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = wanted();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, 0, &mut ds);
        stop(&mut s);
        start(&mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, 0, &mut ds);
        // 古い購読を止めてから開始し直す。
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
        assert_eq!(s.view, CompassView::Failed(CompassFailureView::Unsupported));
    }

    // 以下は DOM 出力の画面の判定（#1506 で Web の経路から移した）。
    fn h(d: f64) -> Heading {
        Heading {
            degrees: d,
            accuracy: Accuracy::Unknown,
        }
    }

    #[test]
    fn screen_tick_expires_only_when_visible_and_not_pending() {
        let mut t = ScreenTick::default();
        t.begin(0.0, 0);
        assert_eq!(t.step(Ok(None), false, false, 0, 100.0), Step::Send(None));
        // 許可の応答待ちは期限を数えない。
        assert_eq!(t.step(Ok(None), false, true, 0, 10_000.0), Step::Skip);
        assert_eq!(t.step(Ok(None), false, false, 0, 13_000.0), Step::Skip);
        assert_eq!(
            t.step(Ok(None), false, false, 0, 13_001.0),
            Step::Fail(CompassFailureView::NoReading)
        );
        // 非表示中も数えない。可視復帰の時刻から数え直す（非表示の tick が走らなくても）。
        let mut t = ScreenTick::default();
        t.begin(0.0, 0);
        assert_eq!(t.step(Ok(None), true, false, 0, 500.0), Step::Send(None));
        assert_eq!(t.step(Ok(None), false, false, 1, 10_000.0), Step::Skip);
        assert_eq!(t.step(Ok(None), false, false, 1, 13_000.0), Step::Skip);
        assert_eq!(
            t.step(Ok(None), false, false, 1, 13_001.0),
            Step::Fail(CompassFailureView::NoReading)
        );
    }

    /// 値の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    #[test]
    fn reading_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::compass_show::{apply_reading, current_screen};
        let mut before = CompassShowState::default();
        start(&mut before);
        let live = HeadingView {
            degrees: 123.4,
            accuracy: AccuracyView::High,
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
        }
    }

    #[test]
    fn screen_tick_sends_only_when_shown_value_changes() {
        let mut t = ScreenTick::default();
        t.begin(0.0, 0);
        assert_eq!(
            t.step(Ok(Some(h(22.4))), false, false, 0, 1.0),
            Step::Send(Some(h(22.4)))
        );
        assert_eq!(t.step(Ok(Some(h(22.2))), false, false, 0, 2.0), Step::Skip);
        // 同じ整数度でも 8 方位が変われば送る。
        assert_eq!(
            t.step(Ok(Some(h(22.5))), false, false, 0, 3.0),
            Step::Send(Some(h(22.5)))
        );
        assert_eq!(
            t.step(Err(CompassFailure::PermissionDenied), false, false, 0, 4.0),
            Step::Fail(CompassFailureView::PermissionDenied)
        );
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebCompass)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }
}

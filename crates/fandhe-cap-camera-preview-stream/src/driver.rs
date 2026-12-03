//! Phase 11 の拡充ループ（親 #168、Issue #812）型サンプル「カメラのライブ映像」の effect ドライバ。
//! `fandhe_core::screens::camera_preview_stream_show`（端末依存ゼロ）の要求を `take_start` /
//! `take_zoom` で観測し、`crate::contract::CameraPreview` を呼んで、結果を
//! `CompletionSender` 経由で注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。契約の SSOT は
//! `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_camera_preview_stream`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（iOS: `crate::ios`（#813）、Android:
//! `crate::android`（#814）、macOS: iOS と同じ `crate::ios`（#1066）、
//! Windows: `crate::windows`（#1102）。Linux 等は
//! `UnsupportedCameraPreview` 固定（ダミーの成功実装へは倒さない）。Web は [`platform_camera_preview_stream`] の wasm32 分岐が
//! `crate::web`（#1516 で `fandhe-web-dom` から移した）を返し、DOM 出力の画面用の同名の wasm32 版
//! `camera_preview_stream_show_effect`（`fandhe_platform_web::Applier` を受け取る）がマウントごとに 1 session 使う。
//! ネイティブ版の effect（受信口と `CompletionSender`）は wasm32 では外す（`contract` の「Web（wasm32）」）。
//! OS のコールバックは [`register`] で得た `id` を持ち、[`deliver_frame`] / [`deliver_event`] を呼ぶ。
//!
//! # 方式と並行性（契約表 11）
//!
//! OS から届いたフレームは受信口（`Inbox`）に最新 1 枚だけ残し、通知は 1 本の列に積む。
//! 空の完了（wake）は `woken` が下りていたときだけ 1 件送る（100 回届いても 1 件）。
//! 状態の更新・開始・停止・ズームは、すべて UI スレッドのこの 1 本の effect に集約する。
//! OS コールバックが触るのは受信口と wake だけ。共通コアは `fandhe-device` の型を持てず effect は
//! `&S` しか受け取れないため、セッションは `ACTIVE` に置く。解放は `Active` の drop で、
//! ロックの外で行う（登録解除 → セッション drop）。
//!
//! # 嘘の成功の禁止・プライバシー
//!
//! 非対応・失敗を成功へ畳まない。ログ・エラー文言に OS のメッセージ・画素を出さない
//! （security.md A09）。

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(not(any(
    target_os = "ios",
    target_os = "android",
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedCameraPreview;
use crate::contract::{
    CameraPreview, PreviewEvent, PreviewFrame, PreviewSession, PreviewSink, PreviewStartError,
    StartFailure, StopReason, ZoomFailure, ZoomStep,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{PREVIEW_MAX_SIDE, checked_zoom};
use fandhe_core::RgbaPixels;
use fandhe_core::screens::camera_preview_stream_show::{
    CameraPreviewStreamShowState, FailureView, FrameView, PreviewPhase, StopView, ZoomFailureView,
    ZoomStepView, apply_frame, apply_interrupted, apply_running, apply_runtime_failed,
    apply_start_failed, apply_stopped, apply_unsupported, apply_zoom_failed, finish_zoom,
    take_start, take_zoom,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

#[cfg(not(target_arch = "wasm32"))]
type Sender = CompletionSender<CameraPreviewStreamShowState>;

/// 受信列の上限。あふれたら古い非終端イベントから捨て、終端イベントを優先して残す。
/// 仮置きの値で、実機確認で見直す。
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_EVENTS: usize = 32;

/// 現在のプラットフォームに応じた `CameraPreview` 実装を返す（状態を持たないため呼び出しごとに構築）。
pub fn platform_camera_preview_stream() -> Arc<dyn CameraPreview> {
    register_teardown();
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebCameraPreview)
    }
    #[cfg(not(any(
        target_os = "ios",
        target_os = "android",
        target_os = "macos",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    {
        Arc::new(UnsupportedCameraPreview)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- 登録表（全 OS 共通）-------------------------------------------------------------------

type Sinks = Mutex<HashMap<u64, Arc<dyn PreviewSink>>>;
static SINKS: std::sync::LazyLock<Sinks> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[cfg_attr(target_arch = "wasm32", allow(dead_code))] // Web は `crate::web` の表で持つ。
/// OS コールバックが引く `id` を発行して受け口を登録する。OS 側は生ポインタではなくこの `id` だけを
/// 持ち、停止後に遅れて届いた呼び出しは [`deliver_frame`] / [`deliver_event`] が捨てる。
pub(crate) fn register(sink: Arc<dyn PreviewSink>) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock(&SINKS).insert(id, sink);
    id
}

/// 登録を外す。停止の最初に呼び、以後の配信は何もしない。
#[cfg_attr(target_arch = "wasm32", allow(dead_code))] // Web は `crate::web` の表で持つ。
pub(crate) fn unregister(id: u64) {
    lock(&SINKS).remove(&id);
}

#[allow(dead_code)] // deliver_* 経由で iOS（#813）・macOS（#1066）・Android（#814）が使う。他 OS では未使用。
fn lookup(id: u64) -> Option<Arc<dyn PreviewSink>> {
    lock(&SINKS).get(&id).cloned()
}

/// フレームを届ける。ロックの内側では sink を呼ばず、登録表に無い `id`（停止後の遅れた呼び出し）は捨てる。
/// iOS・Android の OS 実装（#813・#814）の受け口から呼ばれる。
#[allow(dead_code)] // iOS（#813）・macOS（#1066）・Android（#814）が使う。他 OS では未使用。
pub(crate) fn deliver_frame(id: u64, frame: PreviewFrame) {
    if let Some(sink) = lookup(id) {
        sink.frame(frame);
    }
}

/// 通知を届ける。扱いは [`deliver_frame`] と同じ。
#[allow(dead_code)] // iOS（#813）・macOS（#1066）・Android（#814）が使う。他 OS では未使用。
pub(crate) fn deliver_event(id: u64, event: PreviewEvent) {
    if let Some(sink) = lookup(id) {
        sink.event(event);
    }
}

// ---- 受信口 --------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
/// 検証済みの最新フレーム。
struct ReadyFrame {
    pixels: RgbaPixels,
    source_width: u32,
    source_height: u32,
    zoom: Option<f32>,
}

#[cfg(not(target_arch = "wasm32"))]
/// セッションごとの受信口。OS スレッドが書き、UI スレッドの effect が読む。
#[derive(Default)]
struct Inbox {
    /// 最新の 1 枚（古いものは上書きして捨てる）。
    latest: Option<ReadyFrame>,
    /// 検証を通って届いたフレームの総数。
    received: u64,
    /// 通知の受信列（1 本）。
    events: VecDeque<PreviewEvent>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    /// 空の完了を送ってまだ排出していないか。
    woken: AtomicBool,
    /// 解放済みか。解放後に OS が直接 sink を呼んでも何もしない。
    closed: AtomicBool,
}

#[cfg(not(target_arch = "wasm32"))]
/// OS へ渡す受け口。受信口へ入れて wake を 1 件だけ送る。
struct QueueSink {
    shared: Arc<Shared>,
    sender: Sender,
}

#[cfg(not(target_arch = "wasm32"))]
impl QueueSink {
    fn wake(&self) {
        if !self.shared.woken.swap(true, Ordering::SeqCst) {
            // 送信失敗（終了中）は無視してよい。
            let _ = self
                .sender
                .send(Box::new(|_: &mut CameraPreviewStreamShowState| {}));
            // iOS・Android は入力が無いと egui が描画しないため、次フレームを起こす（契約表 4）。
            #[cfg(target_os = "ios")]
            fandhe_runtime::request_repaint();
            #[cfg(target_os = "android")]
            fandhe_runtime::request_repaint();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl PreviewSink for QueueSink {
    fn frame(&self, f: PreviewFrame) {
        if self.shared.closed.load(Ordering::SeqCst) {
            return;
        }
        // 縮小後の寸法・長さを検証する。不正なものは捨て、数えない。
        let (fw, fh) = (f.frame.width, f.frame.height);
        if fw.max(fh) > PREVIEW_MAX_SIDE {
            return;
        }
        let Some(pixels) = RgbaPixels::new(fw, fh, f.frame.rgba) else {
            return;
        };
        {
            let mut ib = lock(&self.shared.inbox);
            ib.latest = Some(ReadyFrame {
                pixels,
                source_width: f.source_width,
                source_height: f.source_height,
                zoom: f.zoom.and_then(checked_zoom),
            });
            ib.received += 1;
        }
        self.wake();
    }

    fn event(&self, e: PreviewEvent) {
        if self.shared.closed.load(Ordering::SeqCst) {
            return;
        }
        {
            let mut ib = lock(&self.shared.inbox);
            // 中断前に届いたフレームは、再開後の映像として適用しない。通知列と最新フレームは別々に
            // 保持するため到着順が失われる。そこで中断の通知を受けた同じロックの内側で破棄する。
            if matches!(e, PreviewEvent::Interrupted) {
                ib.latest = None;
            }
            if ib.events.len() >= MAX_PENDING_EVENTS {
                if let Some(i) = ib.events.iter().position(|x| !x.is_terminal()) {
                    ib.events.remove(i);
                } else if e.is_terminal() {
                    ib.events.pop_front();
                } else {
                    return;
                }
            }
            ib.events.push_back(e);
        }
        self.wake();
    }
}

// ---- ドライバ ------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
/// 実行中の映像 1 件。drop で登録解除してから OS のセッションを止める。
struct Active {
    /// 開始要求の世代。
    generation: u64,
    /// 登録表の `id`。
    id: u64,
    shared: Arc<Shared>,
    /// 最後に処理したズーム要求の通し番号。
    last_zoom_seq: u64,
    /// drop で OS の映像を止める（`Active::drop` の後に落ちる）。
    session: Box<dyn PreviewSession>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Active {
    fn drop(&mut self) {
        unregister(self.id);
        self.shared.closed.store(true, Ordering::SeqCst);
    }
}

#[cfg(not(target_arch = "wasm32"))]
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

/// プロセス終了時の解放（登録表（`fandhe_runtime::teardown`）から呼ばれる）。止めるのは画面の effect が始めた映像だけ。
/// 停止の待ちはロックの外で行う。
pub fn shutdown() {
    // Web はネイティブ版の effect を持たず、ページ終了時の後片付けはブラウザに任せる。
    #[cfg(not(target_arch = "wasm32"))]
    {
        // 一時ガードを文末まで残さないよう、取り出してロックを解放してから破棄する。
        let a = lock(&ACTIVE).take();
        drop(a);
    }
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）と Activity 再生成時に、画面の effect が始めた映像を止めて破棄する。
/// 残すと、一覧へ戻った後もカメラが動き続ける。公開入口の session は呼び出し側が持つので止まらない。
/// Web は何もしない（マウントの破棄で止める）。
pub fn reset_pending_tracking() {
    shutdown();
}

fn to_failure_view(f: StartFailure) -> FailureView {
    match f {
        StartFailure::PermissionDenied => FailureView::PermissionDenied,
        StartFailure::NoCamera => FailureView::NoCamera,
        StartFailure::InUse => FailureView::InUse,
        StartFailure::Other => FailureView::Other,
    }
}

fn to_stop_view(r: StopReason) -> StopView {
    match r {
        StopReason::Backgrounded => StopView::Backgrounded,
        StopReason::LeftScreen => StopView::LeftScreen,
    }
}

fn to_zoom_failure_view(z: ZoomFailure) -> ZoomFailureView {
    match z {
        ZoomFailure::Unsupported => ZoomFailureView::Unsupported,
        ZoomFailure::Failed => ZoomFailureView::Failed,
    }
}

fn to_zoom_step(s: ZoomStepView) -> ZoomStep {
    match s {
        ZoomStepView::One => ZoomStep::One,
        ZoomStepView::Two => ZoomStep::Two,
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 通知 1 件を画面の状態へ写して送る。
fn send_event(sender: &Sender, generation: u64, e: PreviewEvent) {
    let _ = sender.send(Box::new(move |s: &mut CameraPreviewStreamShowState| {
        apply_event(s, generation, e)
    }));
}

/// 通知 1 件を画面の状態へ写す（ネイティブ・Web 共通）。
fn apply_event(s: &mut CameraPreviewStreamShowState, generation: u64, e: PreviewEvent) {
    match e {
        PreviewEvent::Running => apply_running(s, generation),
        PreviewEvent::Interrupted => apply_interrupted(s, generation),
        PreviewEvent::Stopped(r) => apply_stopped(s, generation, to_stop_view(r)),
        PreviewEvent::StartFailed(f) => apply_start_failed(s, generation, to_failure_view(f)),
        PreviewEvent::RuntimeFailed => apply_runtime_failed(s, generation),
        PreviewEvent::ZoomFailed(z) => apply_zoom_failed(s, generation, to_zoom_failure_view(z)),
    }
}

/// 同期で分かった開始の失敗を画面の状態へ写す（ネイティブ・Web 共通）。
fn apply_start_error(s: &mut CameraPreviewStreamShowState, generation: u64, e: PreviewStartError) {
    match e {
        PreviewStartError::Unsupported => apply_unsupported(s, generation),
        PreviewStartError::Failed(f) => apply_start_failed(s, generation, to_failure_view(f)),
    }
}

/// 映像を続けてよいか。画面が映像を求めていて、世代が画面の今の要求と一致するときだけ真（ネイティブ・Web 共通）。
fn keeps_session(state: &CameraPreviewStreamShowState, generation: u64) -> bool {
    generation == state.generation
        && matches!(
            state.phase,
            PreviewPhase::Starting | PreviewPhase::Live | PreviewPhase::Interrupted
        )
}

#[cfg(not(target_arch = "wasm32"))]
/// 毎フレーム 1 回、UI スレッドで同期に処理する（テストから任意の実装を差し込めるよう切り出す）。
fn drive(
    state: &CameraPreviewStreamShowState,
    sender: &Sender,
    active: &Mutex<Option<Active>>,
    preview: &dyn CameraPreview,
) {
    // 1. 照合: 画面が映像を求めていない / 世代が違う映像は止める。利用者の停止、Android の
    //    Activity 再生成後の初期 state、古い世代をここ 1 か所で吸収する。停止の待ちはロックの外。
    let stale = {
        let mut g = lock(active);
        let keep = g
            .as_ref()
            .is_some_and(|a| keeps_session(state, a.generation));
        if keep { None } else { g.take() }
    };
    drop(stale);

    // 2. 開始（二重に起こさない）。許可待ち・open の途中でも session はすぐ返り、drop で取り消せる。
    if let Some(generation) = take_start(state)
        && lock(active).is_none()
    {
        let shared = Arc::new(Shared::default());
        let sink = Arc::new(QueueSink {
            shared: shared.clone(),
            sender: sender.clone(),
        });
        let id = register(sink.clone());
        match preview.start(sink) {
            Ok(session) => {
                *lock(active) = Some(Active {
                    generation,
                    id,
                    shared,
                    last_zoom_seq: 0,
                    session,
                });
            }
            Err(e) => {
                unregister(id);
                shared.closed.store(true, Ordering::SeqCst);
                let _ = sender.send(Box::new(move |s: &mut CameraPreviewStreamShowState| {
                    apply_start_error(s, generation, e)
                }));
            }
        }
    }

    // 3. ズーム。同じ要求では 1 回しか呼ばない。`set_zoom` は契約上すぐ戻る。
    if let Some(req) = take_zoom(state) {
        let result = {
            let mut g = lock(active);
            match g.as_mut() {
                Some(a) if a.generation == req.generation && a.last_zoom_seq != req.seq => {
                    a.last_zoom_seq = req.seq;
                    Some(a.session.set_zoom(to_zoom_step(req.step)))
                }
                _ => None,
            }
        };
        if let Some(r) = result {
            let r = r.map_err(to_zoom_failure_view);
            let _ = sender.send(Box::new(move |s: &mut CameraPreviewStreamShowState| {
                finish_zoom(s, req.generation, req.seq, r)
            }));
        }
    }

    // 4. 排出。`woken` を先に下ろし、排出中に届いた分は次のフレームを起こす。
    let snapshot = lock(active)
        .as_ref()
        .map(|a| (a.shared.clone(), a.generation));
    let Some((shared, generation)) = snapshot else {
        return;
    };
    shared.woken.store(false, Ordering::SeqCst);
    let (events, latest, received) = {
        let mut ib = lock(&shared.inbox);
        (
            std::mem::take(&mut ib.events),
            ib.latest.take(),
            ib.received,
        )
    };
    let mut terminal = false;
    for e in events {
        send_event(sender, generation, e);
        if e.is_terminal() {
            terminal = true;
            break; // 終端以降の通知・フレームは捨てる。
        }
    }
    if terminal {
        let a = lock(active).take();
        drop(a);
        return;
    }
    if let Some(f) = latest {
        let view = FrameView {
            pixels: f.pixels,
            source_width: f.source_width,
            source_height: f.source_height,
        };
        let zoom = f.zoom;
        let _ = sender.send(Box::new(move |s: &mut CameraPreviewStreamShowState| {
            apply_frame(s, generation, received, view, zoom)
        }));
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `camera_preview_stream_show` 画面用に配線される effect ドライバ。
pub fn camera_preview_stream_show_effect(state: &CameraPreviewStreamShowState, sender: &Sender) {
    register_teardown();
    drive(
        state,
        sender,
        &ACTIVE,
        platform_camera_preview_stream().as_ref(),
    );
}

// ---- DOM 出力の画面（wasm32）---------------------------------------------------------------

/// フレームの到着を DOM へどう反映するか。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FramePatch {
    /// `Live`: 映像の要素だけを書き換える（要素が無ければ全再構築へ倒す）。
    Rewrite,
    /// `Starting`・`Interrupted`: DOM は直前の描画と一致する。何も書かない（全再構築すると停止ボタンが作り直され
    /// クリックを取り逃がす）。
    Keep,
    /// それ以外（終端等）: 全再構築に任せる。
    Rebuild,
}

#[cfg(any(target_arch = "wasm32", test))]
fn frame_patch_kind(phase: PreviewPhase) -> FramePatch {
    match phase {
        PreviewPhase::Live => FramePatch::Rewrite,
        PreviewPhase::Starting | PreviewPhase::Interrupted => FramePatch::Keep,
        _ => FramePatch::Rebuild,
    }
}

#[cfg(target_arch = "wasm32")]
type WebApplier = fandhe_platform_web::Applier<CameraPreviewStreamShowState>;

/// マウント 1 つの映像（`crate::web` の session を 1 つ持つ）。drop で session を止める。
#[cfg(target_arch = "wasm32")]
struct Mount {
    applier: WebApplier,
    generation: u64,
    last_zoom_seq: u64,
    session: crate::web::WebSession,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static MOUNTS: std::cell::RefCell<HashMap<u64, Mount>> = std::cell::RefCell::new(HashMap::new());
}

/// マウントの session へ渡す受け口。wasm32 は 1 スレッドなので、`Applier` は持たずに表から引く（`Send + Sync` のため）。
/// `crate::web` が表の借用の外で呼ぶ。
#[cfg(target_arch = "wasm32")]
struct DomSink {
    mount_id: u64,
    generation: u64,
}

#[cfg(target_arch = "wasm32")]
impl DomSink {
    fn applier(&self) -> Option<(WebApplier, u64)> {
        MOUNTS.with(|m| {
            m.borrow()
                .get(&self.mount_id)
                .filter(|x| x.generation == self.generation)
                .map(|x| (x.applier.clone(), x.session.frames_seen()))
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl PreviewSink for DomSink {
    /// フレームは `apply_in_place` で `img` の `src` と案内文だけを書き換え、ボタンを作り直さない（mousedown と mouseup の
    /// 間に全再構築が挟まると「止める」の `click` が発火しない）。受信数は間引く前のフレームの数。
    fn frame(&self, f: PreviewFrame) {
        let Some((applier, received)) = self.applier() else {
            return;
        };
        let Some(pixels) = RgbaPixels::new(f.frame.width, f.frame.height, f.frame.rgba) else {
            return;
        };
        let view = FrameView {
            pixels,
            source_width: f.source_width,
            source_height: f.source_height,
        };
        let generation = self.generation;
        applier.apply_in_place(
            move |s| apply_frame(s, generation, received, view, None),
            patch_frame,
        );
    }

    fn event(&self, e: PreviewEvent) {
        if let Some((applier, _)) = self.applier() {
            let generation = self.generation;
            // 終端なら、書き戻しで走る effect の照合がこのマウントの session を drop する。
            applier.apply(move |s| apply_event(s, generation, e));
        }
    }
}

/// フレームの到着を既存の DOM へ直接書く。`Live` で映像の要素がまだ無いとき（最初のフレーム）は `false` で全再構築へ倒す。
#[cfg(target_arch = "wasm32")]
fn patch_frame(root: &web_sys::Element, state: &CameraPreviewStreamShowState) -> bool {
    use fandhe_core::screens::camera_preview_stream_show::status_text;
    match frame_patch_kind(state.phase) {
        FramePatch::Keep => return true,
        FramePatch::Rebuild => return false,
        FramePatch::Rewrite => {}
    }
    let Some(frame) = &state.frame else {
        return false;
    };
    let (Ok(Some(img)), Ok(Some(status))) = (
        root.query_selector("img.fandhe-image"),
        root.query_selector("p"),
    ) else {
        return false;
    };
    let px = &frame.pixels;
    let Some(src) = fandhe_platform_web::png_data_url(px.width(), px.height(), px.rgba()) else {
        return false;
    };
    img.set_attribute("src", &src).is_ok() && {
        status.set_text_content(Some(&status_text(state)));
        true
    }
}

/// マウントの破棄（`fandhe_platform_web::on_mount_release`）。そのマウントの session を drop する。画面へは書き戻さない。
#[cfg(target_arch = "wasm32")]
fn release_mount(mount_id: u64) {
    let mount = MOUNTS.with(|m| m.borrow_mut().remove(&mount_id));
    drop(mount);
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect（`demo.rs` が渡す。#1516）。
/// 照合・開始・ズームはネイティブ版の `drive` と同じ順。描画のたびに呼ばれ、処理すべき要求が無ければ何もしない。
#[cfg(target_arch = "wasm32")]
pub fn camera_preview_stream_show_effect(
    state: &CameraPreviewStreamShowState,
    applier: &fandhe_platform_web::Applier<CameraPreviewStreamShowState>,
) {
    register_teardown();
    fandhe_platform_web::on_mount_release("camera-preview-stream", release_mount);
    let mount_id = applier.mount_id();
    // 1. 照合: 利用者の停止・世代の差し替え・終端は session を drop する（借用の外で）。
    let stale = MOUNTS.with(|m| {
        let mut m = m.borrow_mut();
        let keep = m
            .get(&mount_id)
            .is_none_or(|x| keeps_session(state, x.generation));
        if keep { None } else { m.remove(&mount_id) }
    });
    drop(stale);
    // 2. 開始（二重に起こさない）。
    if let Some(generation) = take_start(state)
        && !MOUNTS.with(|m| m.borrow().contains_key(&mount_id))
    {
        match crate::web::start(Arc::new(DomSink {
            mount_id,
            generation,
        })) {
            Ok(session) => MOUNTS.with(|m| {
                m.borrow_mut().insert(
                    mount_id,
                    Mount {
                        applier: applier.clone(),
                        generation,
                        last_zoom_seq: 0,
                        session,
                    },
                );
            }),
            Err(e) => applier.apply(move |s| apply_start_error(s, generation, e)),
        }
    }
    // 3. ズーム。同じ要求では 1 回だけ答える。
    if let Some(req) = take_zoom(state) {
        let result = MOUNTS.with(|m| match m.borrow_mut().get_mut(&mount_id) {
            Some(x) if x.generation == req.generation && x.last_zoom_seq != req.seq => {
                x.last_zoom_seq = req.seq;
                Some(x.session.set_zoom(to_zoom_step(req.step)))
            }
            _ => None,
        });
        if let Some(r) = result {
            let r = r.map_err(to_zoom_failure_view);
            applier.apply(move |s| finish_zoom(s, req.generation, req.seq, r));
        }
    }
}

/// 終了処理・画面の破棄・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("camera-preview-stream")
        .on_exit(crate::shutdown)
        .on_screen_drop(crate::reset_pending_tracking);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::{ScaledFrame, UnsupportedCameraPreview};
    use fandhe_core::screens::camera_preview_stream_show::{
        FAILED_PREFIX, PERMISSION_DENIED_REASON, ZoomView, start, status_text, stop, zoom_two,
    };
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    struct FakeSession {
        drops: Arc<AtomicUsize>,
        zooms: Arc<AtomicUsize>,
        zoom_err: Option<ZoomFailure>,
    }
    impl PreviewSession for FakeSession {
        fn set_zoom(&self, _: ZoomStep) -> Result<(), ZoomFailure> {
            self.zooms.fetch_add(1, Ordering::SeqCst);
            self.zoom_err.map_or(Ok(()), Err)
        }
    }
    impl Drop for FakeSession {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct Fake {
        fail: Option<PreviewStartError>,
        sink: Mutex<Option<Arc<dyn PreviewSink>>>,
        drops: Arc<AtomicUsize>,
        zooms: Arc<AtomicUsize>,
        zoom_err: Option<ZoomFailure>,
        starts: AtomicUsize,
    }
    impl Fake {
        fn sink(&self) -> Arc<dyn PreviewSink> {
            lock(&self.sink).clone().expect("start 済み")
        }
    }
    impl CameraPreview for Fake {
        fn start(
            &self,
            sink: Arc<dyn PreviewSink>,
        ) -> Result<Box<dyn PreviewSession>, PreviewStartError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if let Some(e) = self.fail {
                return Err(e);
            }
            *lock(&self.sink) = Some(sink);
            Ok(Box::new(FakeSession {
                drops: self.drops.clone(),
                zooms: self.zooms.clone(),
                zoom_err: self.zoom_err,
            }))
        }
    }

    // 実ホストの dispatch を呼ぶ検証（macOS・iOS・Android・Windows 以外）でだけ使う。
    #[cfg_attr(
        any(
            target_os = "ios",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        ),
        allow(dead_code)
    )]
    struct NopSink;
    impl PreviewSink for NopSink {
        fn frame(&self, _: PreviewFrame) {}
        fn event(&self, _: PreviewEvent) {}
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    struct Env {
        active: Mutex<Option<Active>>,
        fake: Fake,
        state: CameraPreviewStreamShowState,
        sender: Sender,
        rx: mpsc::Receiver<fandhe_runtime::Completion<CameraPreviewStreamShowState>>,
    }
    impl Env {
        fn new(fake: Fake) -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                active: Mutex::new(None),
                fake,
                state: CameraPreviewStreamShowState::default(),
                sender: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
            }
        }
        fn apply_queued(&mut self) {
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
            }
        }
        fn tick(&mut self) {
            drive(&self.state, &self.sender, &self.active, &self.fake);
            self.apply_queued();
        }
        /// 開始して Running まで進める。
        fn live() -> Self {
            let mut e = Self::new(Fake::default());
            start(&mut e.state);
            e.tick();
            e.fake.sink().event(PreviewEvent::Running);
            e.tick();
            assert_eq!(e.state.phase, PreviewPhase::Live);
            e
        }
        fn drops(&self) -> usize {
            self.fake.drops.load(Ordering::SeqCst)
        }
        fn active_id(&self) -> Option<u64> {
            lock(&self.active).as_ref().map(|a| a.id)
        }
    }

    fn frame(zoom: Option<f32>) -> PreviewFrame {
        PreviewFrame {
            source_width: 1280,
            source_height: 720,
            frame: ScaledFrame {
                width: 2,
                height: 1,
                rgba: vec![9; 8],
            },
            zoom,
        }
    }

    #[test]
    fn start_error_leaves_nothing_registered() {
        let mut e = Env::new(Fake {
            fail: Some(PreviewStartError::Failed(StartFailure::PermissionDenied)),
            ..Fake::default()
        });
        start(&mut e.state);
        e.tick();
        assert!(e.active_id().is_none());
        // 失敗した開始の sink は登録表に残らない（Fake は sink を保持しない）。
        assert!(lock(&e.fake.sink).is_none());
        assert_eq!(
            status_text(&e.state),
            format!("{FAILED_PREFIX}{PERMISSION_DENIED_REASON}")
        );
    }

    #[test]
    fn unsupported_start_is_not_success() {
        let mut e = Env::new(Fake {
            fail: Some(PreviewStartError::Unsupported),
            ..Fake::default()
        });
        start(&mut e.state);
        e.tick();
        assert_eq!(
            e.state.phase,
            PreviewPhase::Failed(FailureView::Unsupported)
        );
    }

    #[test]
    fn host_dispatch_never_succeeds() {
        let mut e = Env::new(Fake::default());
        start(&mut e.state);
        drive(&e.state, &e.sender, &e.active, &UnsupportedCameraPreview);
        e.apply_queued();
        assert_eq!(
            e.state.phase,
            PreviewPhase::Failed(FailureView::Unsupported)
        );
        // 実際のホスト dispatch も同じ（iOS・Android・macOS・Windows 以外は Unsupported 固定）。
        // macOS・Windows ホストは実カメラを呼び許可を要求するため呼ばない。
        #[cfg(not(any(
            target_os = "ios",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        )))]
        assert!(matches!(
            platform_camera_preview_stream().start(Arc::new(NopSink)),
            Err(PreviewStartError::Unsupported)
        ));
    }

    #[test]
    fn stop_while_starting_drops_session() {
        let mut e = Env::new(Fake::default());
        start(&mut e.state);
        e.tick();
        assert!(e.active_id().is_some());
        assert_eq!(e.state.phase, PreviewPhase::Starting);
        stop(&mut e.state);
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(e.active_id().is_none());
    }

    #[test]
    fn permission_denied_event_fails_and_releases() {
        let mut e = Env::new(Fake::default());
        start(&mut e.state);
        e.tick();
        e.fake
            .sink()
            .event(PreviewEvent::StartFailed(StartFailure::PermissionDenied));
        e.tick();
        assert_eq!(
            e.state.phase,
            PreviewPhase::Failed(FailureView::PermissionDenied)
        );
        assert_eq!(e.drops(), 1);
    }

    #[test]
    fn late_delivery_after_stop_is_dropped() {
        let mut e = Env::live();
        let id = e.active_id().unwrap();
        stop(&mut e.state);
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(lookup(id).is_none(), "登録解除済み");
        deliver_frame(id, frame(Some(1.0)));
        deliver_event(id, PreviewEvent::RuntimeFailed);
        // 直接 sink を握っている OS 側が呼んでも何も起きない。
        e.fake.sink().frame(frame(Some(1.0)));
        e.fake.sink().event(PreviewEvent::RuntimeFailed);
        e.tick();
        assert_eq!(e.state.phase, PreviewPhase::Stopped(StopView::User));
        assert!(e.state.frame.is_none());
    }

    #[test]
    fn stale_generation_event_does_not_change_state() {
        let mut e = Env::live();
        let g = e.state.generation;
        send_event(&e.sender, g + 5, PreviewEvent::RuntimeFailed);
        e.apply_queued();
        assert_eq!(e.state.phase, PreviewPhase::Live);
    }

    #[test]
    fn terminal_event_releases_session_and_drops_later_frames() {
        let mut e = Env::live();
        e.fake.sink().frame(frame(Some(1.0)));
        e.fake.sink().event(PreviewEvent::RuntimeFailed);
        e.fake.sink().event(PreviewEvent::Running);
        e.tick();
        assert_eq!(e.drops(), 1);
        assert_eq!(e.state.phase, PreviewPhase::Failed(FailureView::Runtime));
        assert!(e.state.frame.is_none());
    }

    #[test]
    fn many_frames_wake_once_and_keep_latest() {
        let mut e = Env::live();
        let sink = e.fake.sink();
        for i in 0..100u32 {
            let mut f = frame(Some(1.0));
            f.source_width = 1000 + i;
            sink.frame(f);
        }
        assert_eq!(e.rx.try_iter().count(), 1, "wake は 1 件");
        e.tick();
        assert_eq!(e.state.frames_received, 100);
        assert_eq!(e.state.frame.as_ref().unwrap().source_width, 1099);
        assert_eq!(e.state.zoom, ZoomView::Value(1.0));
    }

    #[test]
    fn invalid_frames_are_dropped_and_not_counted() {
        let mut e = Env::live();
        let sink = e.fake.sink();
        let mut bad = frame(None);
        bad.frame.rgba = vec![0; 3];
        sink.frame(bad);
        let mut big = frame(None);
        big.frame = ScaledFrame {
            width: PREVIEW_MAX_SIDE + 1,
            height: 1,
            rgba: vec![0; (PREVIEW_MAX_SIDE as usize + 1) * 4],
        };
        sink.frame(big);
        e.tick();
        assert_eq!(e.state.frames_received, 0);
        assert!(e.state.frame.is_none());
        // 不正なズーム値は「読めない」になる。
        sink.frame(frame(Some(f32::NAN)));
        e.tick();
        assert_eq!(e.state.zoom, ZoomView::Unavailable);
    }

    #[test]
    fn shutdown_drops_session() {
        let e = Env::live();
        // `shutdown` と同じ解放経路（スロットから take して drop）を、ローカルのスロットで確かめる。
        let a = lock(&e.active).take();
        drop(a);
        assert_eq!(e.drops(), 1);
        // 静的な ACTIVE が空でも安全。
        shutdown();
    }

    #[test]
    fn same_zoom_request_calls_set_zoom_once() {
        let mut e = Env::live();
        zoom_two(&mut e.state);
        // 完了が届く前の再実行でも 1 回。
        drive(&e.state, &e.sender, &e.active, &e.fake);
        drive(&e.state, &e.sender, &e.active, &e.fake);
        assert_eq!(e.fake.zooms.load(Ordering::SeqCst), 1);
        e.apply_queued();
        assert!(e.state.zoom_request.is_none());
    }

    /// macOS 相当（ズーム非対応）。成功へ畳まず、値も捏造しない。
    #[test]
    fn unsupported_zoom_is_not_success_and_shows_no_value() {
        let mut e = Env::new(Fake {
            zoom_err: Some(ZoomFailure::Unsupported),
            ..Fake::default()
        });
        start(&mut e.state);
        e.tick();
        e.fake.sink().event(PreviewEvent::Running);
        e.fake.sink().frame(frame(None));
        e.tick();
        assert_eq!(e.state.zoom, ZoomView::Unavailable);
        zoom_two(&mut e.state);
        e.tick();
        assert_eq!(
            e.state.zoom_status.as_deref(),
            Some(fandhe_core::screens::camera_preview_stream_show::ZOOM_UNSUPPORTED_STATUS)
        );
        assert!(e.state.zoom_request.is_none());
        assert_eq!(e.state.zoom, ZoomView::Unavailable);
    }

    #[test]
    fn overflowing_events_keep_terminal() {
        let mut e = Env::live();
        let sink = e.fake.sink();
        for _ in 0..(MAX_PENDING_EVENTS * 2) {
            sink.event(PreviewEvent::Interrupted);
        }
        sink.event(PreviewEvent::RuntimeFailed);
        e.tick();
        assert_eq!(e.state.phase, PreviewPhase::Failed(FailureView::Runtime));
        assert_eq!(e.drops(), 1);
    }

    #[test]
    fn frame_before_interruption_is_not_applied_after_resume() {
        let mut e = Env::live();
        let sink = e.fake.sink();
        sink.frame(frame(Some(2.0)));
        sink.event(PreviewEvent::Interrupted);
        sink.event(PreviewEvent::Running);
        e.tick();
        assert_eq!(e.state.phase, PreviewPhase::Live);
        assert!(e.state.frame.is_none(), "中断前の画像は復活しない");
        assert_ne!(e.state.zoom, ZoomView::Value(2.0));
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が画面の映像を止める（#1741）。
    #[test]
    fn screen_drop_releases_static_session() {
        register_teardown();
        let drops = Arc::new(AtomicUsize::new(0));
        let session = FakeSession {
            drops: drops.clone(),
            zooms: Arc::new(AtomicUsize::new(0)),
            zoom_err: None,
        };
        *lock(&ACTIVE) = Some(Active {
            generation: 1,
            id: 0,
            shared: Arc::new(Shared::default()),
            last_zoom_seq: 0,
            session: Box::new(session),
        });
        fandhe_runtime::teardown::run_screen_drop();
        assert!(lock(&ACTIVE).is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn interrupted_and_starting_frames_keep_dom() {
        assert_eq!(frame_patch_kind(PreviewPhase::Live), FramePatch::Rewrite);
        assert_eq!(
            frame_patch_kind(PreviewPhase::Interrupted),
            FramePatch::Keep
        );
        assert_eq!(frame_patch_kind(PreviewPhase::Starting), FramePatch::Keep);
        assert_eq!(
            frame_patch_kind(PreviewPhase::Stopped(StopView::User)),
            FramePatch::Rebuild
        );
    }

    #[test]
    fn session_kept_only_for_active_phase_and_same_generation() {
        let mut s = CameraPreviewStreamShowState {
            generation: 3,
            ..Default::default()
        };
        for p in [
            PreviewPhase::Starting,
            PreviewPhase::Live,
            PreviewPhase::Interrupted,
        ] {
            s.phase = p;
            assert!(keeps_session(&s, 3));
            assert!(!keeps_session(&s, 4));
        }
        for p in [
            PreviewPhase::Idle,
            PreviewPhase::Stopped(StopView::User),
            PreviewPhase::Failed(FailureView::Other),
        ] {
            s.phase = p;
            assert!(!keeps_session(&s, 3));
        }
    }

    #[test]
    fn only_one_start_per_request() {
        let mut e = Env::new(Fake::default());
        start(&mut e.state);
        e.tick();
        e.tick();
        assert_eq!(e.fake.starts.load(Ordering::SeqCst), 1);
    }
}

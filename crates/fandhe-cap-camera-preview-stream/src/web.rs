//! camera-preview-stream の Web 実装（`getUserMedia` + `requestVideoFrameCallback`。#1516 で `fandhe-web-dom` の
//! `camera_preview_stream.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。[`CameraPreview`] をそのまま実装し、`driver` の
//! `platform_camera_preview_stream()` の wasm32 分岐（外のアプリ）と、DOM 出力の画面（`driver` の wasm32 版
//! `camera_preview_stream_show_effect`。マウントごとに 1 session）が使う。画面の状態型には依存しない（§8.1）。
//! ストリーム・`<video>`・縮小用の `<canvas>`・トラックの購読は `fandhe_platform_web` のカメラの土台が持ち、drop 1 か所で止まる。
//!
//! # ブラウザを正にする
//!
//! | 事象 | ブラウザの観測点 | sink へ |
//! |------|------------------|---------|
//! | 開始の確定 | `video.play()` の resolve | `Running`（トラックが `muted` なら `Interrupted`） |
//! | フレーム | `requestVideoFrameCallback` | 縮小した [`PreviewFrame`]（200 ms 未満の間隔は描かない） |
//! | 中断・再開 | トラックの `mute` / `unmute` | `Interrupted` / `Running` |
//! | 実行中の失敗 | トラックの `ended`・フレームを描けない | `RuntimeFailed` |
//! | 背景へ移る | 映像を受け始めた後の `visibilitychange`（hidden） | `Stopped(Backgrounded)`。戻っても再開しない |
//! | 画面を離れる | `pagehide`（bfcache を含む） | `Stopped(LeftScreen)`。`pageshow` でも再開しない |
//!
//! `visibilitychange` は**ストリームを得た後の session にだけ**効かせる（モバイル Chromium は許可ダイアログの表示中に hidden に
//! なるため）。`getUserMedia` の resolve の時点で hidden なら再生せずに持ち、次に visible になってから再生を始める。
//! 終端のイベントは、表から外して資源を放してから sink へ渡す（以後は何も送らない）。sink は表の借用の外で呼ぶ。
//! 画素・デバイス名・トラックのラベル・例外の `message` はログへ出さない。

use crate::contract::{
    MAX_SOURCE_SIDE, PackedLayout, PreviewFrame, downscale_packed, preview_size,
};

/// 描いて読む最小間隔（ミリ秒、rVFC の単調な時刻）。移す前の画面の表示間引きと同じ値で、実ブラウザで見直す（#808）。
const MIN_DRAW_INTERVAL_MS: f64 = 200.0;

/// 元寸法から縮小用の `<canvas>` の寸法を決める。検証は縮小の前に行い、範囲外は `None`。
fn canvas_size(video_w: u32, video_h: u32) -> Option<(u32, u32)> {
    let ok = |v: u32| (1..=MAX_SOURCE_SIDE).contains(&v);
    if !ok(video_w) || !ok(video_h) {
        return None;
    }
    let (w, h) = preview_size(video_w, video_h);
    (w > 0 && h > 0).then_some((w, h))
}

/// `getImageData` の RGBA からフレームを作る。寸法 0・長さ不一致・上限超過は `None`（嘘の成功にしない）。
fn frame_from_image_data(
    src_w: u32,
    src_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    data: &[u8],
) -> Option<PreviewFrame> {
    if !(1..=MAX_SOURCE_SIDE).contains(&src_w) || !(1..=MAX_SOURCE_SIDE).contains(&src_h) {
        return None;
    }
    let stride = (canvas_w as usize).checked_mul(4)?;
    let frame = downscale_packed(canvas_w, canvas_h, stride, PackedLayout::Rgba8, data)?;
    Some(PreviewFrame {
        source_width: src_w,
        source_height: src_h,
        frame,
        zoom: None,
    })
}

/// 描くべきか。前回から [`MIN_DRAW_INTERVAL_MS`] 以上空いたとき、または初回。非有限の値・時刻の逆行は「描く」側に倒し、
/// 止まりっぱなしにしない。
fn should_draw(now_ms: f64, last_ms: Option<f64>) -> bool {
    let Some(last) = last_ms else {
        return true;
    };
    if !now_ms.is_finite() || !last.is_finite() || now_ms < last {
        return true;
    }
    now_ms - last >= MIN_DRAW_INTERVAL_MS
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebCameraPreview, WebSession, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::sync::Arc;

    use fandhe_platform_web::{Camera, CameraError, CameraFacing, TrackEvent, open_camera};
    use js_sys::{Function, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use super::{canvas_size, frame_from_image_data, should_draw};
    use crate::contract::{
        CameraPreview, PreviewEvent, PreviewSession, PreviewSink, PreviewStartError, StartFailure,
        StopReason, ZoomFailure, ZoomStep,
    };

    type ListenerClosure = Closure<dyn FnMut()>;
    type FrameClosure = Closure<dyn FnMut(f64, JsValue)>;

    /// session の段。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Stage {
        /// `getUserMedia` の応答待ち（許可ダイアログを含む）。
        Requesting,
        /// ストリームは得たが hidden のため再生を待っている。
        AwaitVisible,
        /// 再生中（`play()` 待ちを含む）。
        Playing,
    }

    /// session 1 件の資源。[`release`] が表から外して放す。
    struct Entry {
        sink: Arc<dyn PreviewSink>,
        stage: Stage,
        /// `getUserMedia` の resolve 後に入る。
        camera: Option<Camera>,
        rvfc_handle: Option<f64>,
        rvfc_closure: Option<FrameClosure>,
        /// 寸法を確かめたフレームの数（間引く前）。
        seen: u64,
        last_draw_ms: Option<f64>,
    }

    thread_local! {
        static SESSIONS: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
        /// `pagehide` の購読（ページ寿命ぶん 1 つ）。
        static PAGEHIDE: RefCell<Option<ListenerClosure>> = const { RefCell::new(None) };
        /// `document` の `visibilitychange` の購読（ページ寿命ぶん 1 つ。ストリームを得た後に張る）。
        static VISIBILITYCHANGE: RefCell<Option<ListenerClosure>> = const { RefCell::new(None) };
    }

    /// `platform_camera_preview_stream()` の wasm32 分岐が返す実装。
    pub(crate) struct WebCameraPreview;

    impl CameraPreview for WebCameraPreview {
        fn start(
            &self,
            sink: Arc<dyn PreviewSink>,
        ) -> Result<Box<dyn PreviewSession>, PreviewStartError> {
            start(sink).map(|s| Box::new(s) as Box<dyn PreviewSession>)
        }
    }

    /// 開始した session。`Send` を満たすため id だけを持ち、drop で表から外して止める。
    pub(crate) struct WebSession {
        id: u64,
    }

    impl WebSession {
        /// 寸法を確かめたフレームの数（間引いて描かなかった分を含む）。画面の受信数に使う。
        pub(crate) fn frames_seen(&self) -> u64 {
            SESSIONS.with(|s| s.borrow().get(&self.id).map_or(0, |e| e.seen))
        }
    }

    impl PreviewSession for WebSession {
        /// ズーム用の許可（`panTiltZoom`）を求めないため、OS を呼ばず同期で非対応（macOS と同じ）。
        fn set_zoom(&self, _step: ZoomStep) -> Result<(), ZoomFailure> {
            Err(ZoomFailure::Unsupported)
        }
    }

    impl Drop for WebSession {
        fn drop(&mut self) {
            release(self.id);
        }
    }

    fn is_hidden() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }

    fn start_failure(e: CameraError) -> StartFailure {
        match e {
            CameraError::PermissionDenied => StartFailure::PermissionDenied,
            CameraError::NoCamera => StartFailure::NoCamera,
            CameraError::InUse => StartFailure::InUse,
            CameraError::Unsupported | CameraError::Other => StartFailure::Other,
        }
    }

    /// 表から外して放す。rVFC を取り消す → カメラを drop（購読を外す → 再生を止める → 全トラックを止める）→ 残りの
    /// `Closure` の drop を次のタスクへ延ばす（実行中のコールバックの中から呼ばれうるため）。無ければ `None`（二重解放は無害）。
    fn release(id: u64) -> Option<Arc<dyn PreviewSink>> {
        let mut entry = SESSIONS.with(|s| s.borrow_mut().remove(&id))?;
        if let (Some(camera), Some(handle)) = (&entry.camera, entry.rvfc_handle) {
            let v: &JsValue = camera.video().as_ref();
            if let Ok(f) = Reflect::get(v, &JsValue::from_str("cancelVideoFrameCallback"))
                && let Some(f) = f.dyn_ref::<Function>()
            {
                let _ = f.call1(v, &JsValue::from_f64(handle));
            }
        }
        drop(entry.camera.take());
        let sink = entry.sink.clone();
        spawn_local(async move { drop(entry) });
        Some(sink)
    }

    /// 終端のイベント。放してから sink へ渡す。
    fn finish(id: u64, event: PreviewEvent) {
        if let Some(sink) = release(id) {
            sink.event(event);
        }
    }

    /// 非終端のイベント。表に無ければ（解放済み）捨てる。
    fn send(id: u64, event: PreviewEvent) {
        if let Some(sink) = SESSIONS.with(|s| s.borrow().get(&id).map(|e| e.sink.clone())) {
            sink.event(event);
        }
    }

    fn stage_of(id: u64) -> Option<Stage> {
        SESSIONS.with(|s| s.borrow().get(&id).map(|e| e.stage))
    }

    fn with_camera<T>(id: u64, f: impl FnOnce(&mut Camera) -> T) -> Option<T> {
        SESSIONS.with(|s| s.borrow_mut().get_mut(&id)?.camera.as_mut().map(f))
    }

    fn ids() -> Vec<(u64, Stage)> {
        SESSIONS.with(|s| s.borrow().iter().map(|(id, e)| (*id, e.stage)).collect())
    }

    /// `target` の `event` を（未登録なら）1 度だけ購読する。購読できなければ `false`。
    fn listen_once(
        cell: &'static std::thread::LocalKey<RefCell<Option<ListenerClosure>>>,
        target: Option<web_sys::EventTarget>,
        event: &str,
        handler: fn(),
    ) -> bool {
        cell.with(|cell| {
            if cell.borrow().is_some() {
                return true;
            }
            let Some(target) = target else {
                return false;
            };
            let closure = ListenerClosure::new(handler);
            if target
                .add_event_listener_with_callback(event, closure.as_ref().unchecked_ref())
                .is_err()
            {
                return false;
            }
            *cell.borrow_mut() = Some(closure);
            true
        })
    }

    fn on_pagehide() {
        for (id, _) in ids() {
            finish(id, PreviewEvent::Stopped(StopReason::LeftScreen));
        }
    }

    /// 背景へ移ったら再生中を止め、戻ったら表示待ちを再生する。
    fn on_visibility() {
        let hidden = is_hidden();
        for (id, stage) in ids() {
            if hidden && stage == Stage::Playing {
                finish(id, PreviewEvent::Stopped(StopReason::Backgrounded));
            } else if !hidden && stage == Stage::AwaitVisible {
                begin_playback(id);
            }
        }
    }

    /// ストリームを得た後にだけ呼ぶ（許可ダイアログ中の hidden で正常な許可を潰さないため）。
    fn listen_visibility_once() -> bool {
        let document = web_sys::window().and_then(|w| w.document());
        listen_once(
            &VISIBILITYCHANGE,
            document.map(Into::into),
            "visibilitychange",
            on_visibility,
        )
    }

    /// 映像を始める。非対応は API の有無だけで判定する（許可やカメラの有無を事前に問い合わせない）。
    pub(crate) fn start(sink: Arc<dyn PreviewSink>) -> Result<WebSession, PreviewStartError> {
        let rvfc = web_sys::window()
            .and_then(|w| Reflect::get(&w, &JsValue::from_str("HTMLVideoElement")).ok())
            .and_then(|c| Reflect::get(&c, &JsValue::from_str("prototype")).ok())
            .and_then(|p| Reflect::get(&p, &JsValue::from_str("requestVideoFrameCallback")).ok())
            .is_some_and(|f| f.is_function());
        if !rvfc {
            return Err(PreviewStartError::Unsupported);
        }
        let window = web_sys::window().map(Into::into);
        if !listen_once(&PAGEHIDE, window, "pagehide", on_pagehide) {
            return Err(PreviewStartError::Failed(StartFailure::Other));
        }
        // 背面を ideal にする（無ければ既定のカメラ）。ズーム用の許可（panTiltZoom）は求めない。
        let opening = open_camera(CameraFacing::PreferBack).map_err(|e| match e {
            CameraError::Unsupported => PreviewStartError::Unsupported,
            _ => PreviewStartError::Failed(StartFailure::Other),
        })?;
        let id = NEXT_ID.with(|n| n.replace(n.get().wrapping_add(1)));
        let entry = Entry {
            sink,
            stage: Stage::Requesting,
            camera: None,
            rvfc_handle: None,
            rvfc_closure: None,
            seen: 0,
            last_draw_ms: None,
        };
        SESSIONS.with(|s| s.borrow_mut().insert(id, entry));
        spawn_local(async move { on_user_media(id, opening.await) });
        Ok(WebSession { id })
    }

    /// `getUserMedia` の応答の続き。要らなくなっていれば届いたカメラは drop される（その場で止まる）。
    fn on_user_media(id: u64, result: Result<Camera, CameraError>) {
        if stage_of(id).is_none() {
            return;
        }
        let camera = match result {
            Ok(camera) => camera,
            Err(e) => return finish(id, PreviewEvent::StartFailed(start_failure(e))),
        };
        let hidden = is_hidden();
        if hidden && !listen_visibility_once() {
            return finish(id, PreviewEvent::StartFailed(StartFailure::Other));
        }
        SESSIONS.with(|s| {
            if let Some(e) = s.borrow_mut().get_mut(&id) {
                e.stage = Stage::AwaitVisible;
                e.camera = Some(camera);
            }
        });
        if !hidden {
            begin_playback(id);
        }
    }

    /// 再生を始める（hidden でないときだけ呼ぶ）。開始は `play()` の resolve で確定する。
    fn begin_playback(id: u64) {
        let staged = SESSIONS.with(|s| {
            s.borrow_mut()
                .get_mut(&id)
                .filter(|e| e.camera.is_some())
                .map(|e| e.stage = Stage::Playing)
                .is_some()
        });
        if !staged {
            return;
        }
        if !listen_visibility_once() {
            return finish(id, PreviewEvent::StartFailed(StartFailure::Other));
        }
        // 取得から再生の確定までに ended になったトラックは `ended` を出さないため、`play()` の前後で状態を直接見る。
        let Some((ended, play)) = with_camera(id, |c| (c.tracks_ended(), c.play())) else {
            return;
        };
        if ended {
            return finish(id, PreviewEvent::RuntimeFailed);
        }
        let Some(promise) = play else {
            return finish(id, PreviewEvent::StartFailed(StartFailure::Other));
        };
        spawn_local(async move {
            let played = JsFuture::from(promise).await;
            // 解放済みなら何もしない（drop の `pause()` による AbortError もここで捨てる）。
            if stage_of(id).is_none() {
                return;
            }
            if played.is_err() {
                return finish(id, PreviewEvent::StartFailed(StartFailure::Other));
            }
            // `mute`/`unmute` の購読は確定の後から始め、確定前の `unmute` で開始が確定しないようにする。
            // 状態の読み取りと購読の間に await を挟まないため、取りこぼしは起きない。
            let Some((ended, muted)) = with_camera(id, |c| {
                let ended = c.tracks_ended();
                if !ended {
                    c.on_track_event(move |ev| on_track(id, ev));
                }
                (ended, c.tracks_muted())
            }) else {
                return;
            };
            if ended {
                return finish(id, PreviewEvent::RuntimeFailed);
            }
            send(
                id,
                if muted {
                    PreviewEvent::Interrupted
                } else {
                    PreviewEvent::Running
                },
            );
            schedule_frame(id);
        });
    }

    fn on_track(id: u64, ev: TrackEvent) {
        match ev {
            TrackEvent::Ended => finish(id, PreviewEvent::RuntimeFailed),
            TrackEvent::Muted => send(id, PreviewEvent::Interrupted),
            TrackEvent::Unmuted => send(id, PreviewEvent::Running),
        }
    }

    /// 次の `requestVideoFrameCallback` を予約する。コールバックは初回に 1 度だけ作る。
    fn schedule_frame(id: u64) {
        let prepared = SESSIONS.with(|s| {
            let mut s = s.borrow_mut();
            let e = s.get_mut(&id)?;
            let video: JsValue = e.camera.as_ref()?.video().clone().into();
            let closure = e
                .rvfc_closure
                .get_or_insert_with(|| FrameClosure::new(move |now, _meta| on_frame(id, now)));
            Some((video, closure.as_ref().unchecked_ref::<Function>().clone()))
        });
        let Some((video, f)) = prepared else {
            return;
        };
        let handle = Reflect::get(&video, &JsValue::from_str("requestVideoFrameCallback"))
            .ok()
            .and_then(|m| m.dyn_into::<Function>().ok())
            .and_then(|m| m.call1(&video, &f).ok())
            .and_then(|h| h.as_f64());
        match handle {
            Some(h) => SESSIONS.with(|s| {
                if let Some(e) = s.borrow_mut().get_mut(&id) {
                    e.rvfc_handle = Some(h);
                }
            }),
            None => finish(id, PreviewEvent::RuntimeFailed),
        }
    }

    /// `requestVideoFrameCallback` の本体。間隔の判断は表の借用の中で済ませ、sink は借用の外で呼ぶ。
    fn on_frame(id: u64, now: f64) {
        let Some((sw, sh)) =
            with_camera(id, |c| (c.video().video_width(), c.video().video_height()))
        else {
            return;
        };
        // 不正な寸法のフレームは数えずに捨てる。
        if let Some((cw, ch)) = canvas_size(sw, sh) {
            let draw = SESSIONS.with(|s| {
                let mut s = s.borrow_mut();
                let e = s.get_mut(&id)?;
                e.seen += 1;
                let draw = should_draw(now, e.last_draw_ms);
                if draw {
                    e.last_draw_ms = Some(now);
                }
                Some(draw)
            });
            if draw == Some(true) {
                let frame = with_camera(id, |c| c.read_frame(cw, ch))
                    .flatten()
                    .and_then(|d| frame_from_image_data(sw, sh, cw, ch, &d));
                let Some(frame) = frame else {
                    return finish(id, PreviewEvent::RuntimeFailed);
                };
                if let Some(sink) = SESSIONS.with(|s| s.borrow().get(&id).map(|e| e.sink.clone())) {
                    sink.frame(frame);
                }
            }
        }
        // 描かなかったときも次を予約する（sink の中で解放済みなら予約しない）。
        schedule_frame(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_size_validates_before_scaling() {
        assert_eq!(canvas_size(0, 480), None);
        assert_eq!(canvas_size(640, 0), None);
        assert_eq!(canvas_size(MAX_SOURCE_SIDE + 1, 10), None);
        assert_eq!(canvas_size(1280, 720), Some((320, 180)));
        assert_eq!(canvas_size(200, 100), Some((200, 100)));
    }

    #[test]
    fn frame_accepts_exact_and_rejects_invalid() {
        let data = vec![7u8; 4 * 4 * 4];
        let f = frame_from_image_data(640, 480, 4, 4, &data).expect("valid");
        assert_eq!((f.source_width, f.source_height), (640, 480));
        assert_eq!((f.frame.width, f.zoom), (4, None));
        assert!(frame_from_image_data(640, 480, 4, 4, &data[..10]).is_none());
        assert!(frame_from_image_data(640, 480, 0, 4, &data).is_none());
        assert!(frame_from_image_data(0, 480, 4, 4, &data).is_none());
        assert!(frame_from_image_data(640, 0, 4, 4, &data).is_none());
    }

    #[test]
    fn draw_interval_uses_monotonic_values_safely() {
        assert!(should_draw(0.0, None));
        assert!(!should_draw(100.0, Some(0.0)));
        assert!(should_draw(200.0, Some(0.0)));
        assert!(should_draw(10.0, Some(500.0)), "逆行は描く側に倒す");
        assert!(should_draw(f64::NAN, Some(0.0)));
        assert!(should_draw(100.0, Some(f64::NAN)));
    }
}

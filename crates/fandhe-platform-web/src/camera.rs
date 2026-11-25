//! `getUserMedia` でカメラの映像を受ける土台（#1516）。
//!
//! 契約は crate doc の「カメラの映像」節。camera-capture・camera-preview-stream の Web 実装が呼び、
//! ストリーム・`<video>`・縮小用の `<canvas>` の生成と解放を自分で持たない。開始の時機・`pagehide` と
//! `visibilitychange` の扱い・期限・結果の写像は各機能に残す。どの終了経路も [`Camera`] の drop 1 か所を通す。
//!
//! 例外の分類（[`camera_error_from_name`]）はブラウザに触れない純関数で、全ターゲットで試験する。

/// カメラを開けなかった・使えなくなった理由。各機能はこれを自分の失敗の型へ写す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraError {
    /// 許可がない（`NotAllowedError`・`PermissionDeniedError`）。
    PermissionDenied,
    /// カメラがない・条件に合うカメラがない（`NotFoundError`・`OverconstrainedError`・`DevicesNotFoundError`）。
    NoCamera,
    /// 他のアプリ・タブが使っている（`NotReadableError`・`TrackStartError`）。
    InUse,
    /// この環境では使えない。[`open_camera`] が同期で返すときは secure context でない・
    /// `getUserMedia` が無いこと、`Future` が返すときは `NotSupportedError`・`SecurityError` を表す。
    Unsupported,
    /// それ以外（`name` が無い・未知の `name`・ストリームや `<video>` を作れない）。
    Other,
}

/// 例外の `name` だけを [`CameraError`] へ分ける。`message` は受け取らない（ログへ出さない）。
pub fn camera_error_from_name(name: Option<&str>) -> CameraError {
    match name {
        Some("NotAllowedError" | "PermissionDeniedError") => CameraError::PermissionDenied,
        Some("NotFoundError" | "OverconstrainedError" | "DevicesNotFoundError") => {
            CameraError::NoCamera
        }
        Some("NotReadableError" | "TrackStartError") => CameraError::InUse,
        Some("NotSupportedError" | "SecurityError") => CameraError::Unsupported,
        _ => CameraError::Other,
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::{Camera, CameraFacing, TrackEvent, open_camera};

#[cfg(target_arch = "wasm32")]
mod web {
    use std::future::Future;

    use js_sys::{Object, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        CanvasRenderingContext2d, Event, HtmlCanvasElement, HtmlVideoElement, MediaStream,
        MediaStreamConstraints, MediaStreamTrack, MediaStreamTrackState,
    };

    use super::{CameraError, camera_error_from_name};

    /// `getUserMedia` の `video` に渡す条件。今の 2 画面の違いを保つため呼び出し側が選ぶ。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum CameraFacing {
        /// `video: true`（既定のカメラ）。
        Any,
        /// `{ facingMode: { ideal: "environment" } }`（背面を優先し、無ければ既定のカメラ）。
        PreferBack,
    }

    /// 映像トラックのイベント（[`Camera::on_track_event`]）。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TrackEvent {
        /// `ended`（許可の取り消し・取り外し）。
        Ended,
        /// `mute`（中断）。
        Muted,
        /// `unmute`（再開）。
        Unmuted,
    }

    const TRACK_EVENTS: [&str; 3] = ["ended", "mute", "unmute"];

    /// 購読中のトラックと、全トラック・全イベントで共有する 1 つの `Closure`。
    type Listener = (Vec<MediaStreamTrack>, Closure<dyn FnMut(Event)>);

    /// ストリームを 1 つ持つカメラ。DOM に入れない `<video muted playsinline>` へ `srcObject` で流す。
    ///
    /// drop で、購読を外す → `pause()`（待ち中の `play()` の Promise を確定させる）→ `srcObject` を外す →
    /// 全トラックを `stop()`（ブラウザのカメラ使用中の表示が消える）の順に後片付けする。
    /// 要らなくなった要求・画面のどの終了経路も、持っている `Camera` を drop すればよい。
    pub struct Camera {
        stream: MediaStream,
        video: HtmlVideoElement,
        /// [`Camera::read_frame`] で作って使い回す縮小用の `<canvas>`（`willReadFrequently`）。
        canvas: Option<(HtmlCanvasElement, CanvasRenderingContext2d)>,
        listener: Option<Listener>,
    }

    fn error_name(e: &JsValue) -> Option<String> {
        Reflect::get(e, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    fn stop_tracks(stream: &MediaStream) {
        for t in stream.get_tracks().iter() {
            if let Ok(t) = t.dyn_into::<MediaStreamTrack>() {
                t.stop();
            }
        }
    }

    /// カメラを開く。secure context・`navigator.mediaDevices.getUserMedia` が関数として在ることを確かめ、
    /// 無ければ同期で `Err(Unsupported)` を返す（許可・カメラの有無は事前に問い合わせない）。在れば
    /// `getUserMedia({ video, audio: false })` を同期で呼び、その結果を待つ `Future` を返す。
    ///
    /// `Future` は `getUserMedia` の reject・同期例外を [`camera_error_from_name`] で分けて返す。
    /// 返した `Future` は最後まで待つこと（`spawn_local` で待つ）。待たずに捨てると、後から届いた
    /// ストリームを止める者がいない。届いたときに要らなくなっていれば、受け取った `Camera` を drop する。
    #[must_use = "返した Future を最後まで待たないとストリームが止まらない"]
    pub fn open_camera(
        facing: CameraFacing,
    ) -> Result<impl Future<Output = Result<Camera, CameraError>> + 'static, CameraError> {
        let w = web_sys::window().ok_or(CameraError::Unsupported)?;
        if !w.is_secure_context() {
            return Err(CameraError::Unsupported);
        }
        let md = w
            .navigator()
            .media_devices()
            .map_err(|_| CameraError::Unsupported)?;
        let has_gum =
            Reflect::get(&md, &JsValue::from_str("getUserMedia")).is_ok_and(|f| f.is_function());
        if !has_gum {
            return Err(CameraError::Unsupported);
        }
        let constraints = MediaStreamConstraints::new();
        match facing {
            CameraFacing::Any => constraints.set_video(&JsValue::TRUE),
            CameraFacing::PreferBack => {
                let ideal = Object::new();
                let video = Object::new();
                let built = Reflect::set(&ideal, &"ideal".into(), &"environment".into()).is_ok()
                    && Reflect::set(&video, &"facingMode".into(), &ideal).is_ok();
                if !built {
                    return Err(CameraError::Other);
                }
                constraints.set_video(&video);
            }
        }
        constraints.set_audio(&JsValue::FALSE);
        let called = md.get_user_media_with_constraints(&constraints);
        Ok(async move {
            let promise = called.map_err(|e| camera_error_from_name(error_name(&e).as_deref()))?;
            let stream = JsFuture::from(promise)
                .await
                .map_err(|e| camera_error_from_name(error_name(&e).as_deref()))?
                .dyn_into::<MediaStream>()
                .map_err(|_| CameraError::Other)?;
            Camera::new(stream)
        })
    }

    impl Camera {
        /// `<video>` を作れなければ、受け取ったストリームをその場で止めて `Err(Other)`。
        fn new(stream: MediaStream) -> Result<Self, CameraError> {
            let video = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.create_element("video").ok())
                .and_then(|e| e.dyn_into::<HtmlVideoElement>().ok());
            let Some(video) = video else {
                stop_tracks(&stream);
                return Err(CameraError::Other);
            };
            video.set_muted(true);
            // iOS Safari はインライン再生に `playsinline` 属性を要求する（専用アクセサが web-sys に無い）。
            let _ = video.set_attribute("playsinline", "");
            video.set_src_object(Some(&stream));
            Ok(Self {
                stream,
                video,
                canvas: None,
                listener: None,
            })
        }

        /// 再生を始め、`play()` の Promise を返す。同期例外なら `None`。
        pub fn play(&self) -> Option<js_sys::Promise> {
            self.video.play().ok()
        }

        /// 映像の `<video>`。`videoWidth`・`videoHeight`・`readyState`・`requestVideoFrameCallback` を読む。
        /// `srcObject` を外す・再生を止めるのは drop に任せる。
        pub fn video(&self) -> &HtmlVideoElement {
            &self.video
        }

        fn video_tracks(&self) -> Vec<MediaStreamTrack> {
            self.stream
                .get_video_tracks()
                .iter()
                .filter_map(|t| t.dyn_into::<MediaStreamTrack>().ok())
                .collect()
        }

        /// 映像トラックのどれかが `ended` か（購読前に終わったトラックはイベントを出さないため）。
        pub fn tracks_ended(&self) -> bool {
            self.video_tracks()
                .iter()
                .any(|t| t.ready_state() == MediaStreamTrackState::Ended)
        }

        /// 映像トラックのどれかが `muted` か。
        pub fn tracks_muted(&self) -> bool {
            self.video_tracks().iter().any(MediaStreamTrack::muted)
        }

        /// 映像トラックの `ended`・`mute`・`unmute` を購読する。前の購読は外して置き換える。購読は drop で外す。
        pub fn on_track_event(&mut self, mut f: impl FnMut(TrackEvent) + 'static) {
            self.unlisten();
            let closure = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
                f(match e.type_().as_str() {
                    "ended" => TrackEvent::Ended,
                    "mute" => TrackEvent::Muted,
                    _ => TrackEvent::Unmuted,
                })
            });
            let tracks = self.video_tracks();
            for t in &tracks {
                for ev in TRACK_EVENTS {
                    let _ =
                        t.add_event_listener_with_callback(ev, closure.as_ref().unchecked_ref());
                }
            }
            self.listener = Some((tracks, closure));
        }

        /// 購読を外す。実行中のコールバックの中から呼ばれうるため、`Closure` の drop は次のタスクへ延ばす。
        fn unlisten(&mut self) {
            let Some((tracks, closure)) = self.listener.take() else {
                return;
            };
            for t in &tracks {
                for ev in TRACK_EVENTS {
                    let _ =
                        t.remove_event_listener_with_callback(ev, closure.as_ref().unchecked_ref());
                }
            }
            wasm_bindgen_futures::spawn_local(async move { drop(closure) });
        }

        /// 今の映像を `width` x `height` の `<canvas>` へ `drawImage` してから `getImageData` で RGBA を読む。
        /// 寸法は呼び出し側が検証してから渡す。`<canvas>` は最初に作って使い回し、寸法が変われば変える。
        pub fn read_frame(&mut self, width: u32, height: u32) -> Option<Vec<u8>> {
            if self.canvas.is_none() {
                let doc = web_sys::window()?.document()?;
                let canvas: HtmlCanvasElement =
                    doc.create_element("canvas").ok()?.dyn_into().ok()?;
                let opts = Object::new();
                Reflect::set(&opts, &"willReadFrequently".into(), &JsValue::TRUE).ok()?;
                let ctx: CanvasRenderingContext2d = canvas
                    .get_context_with_context_options("2d", &opts)
                    .ok()??
                    .dyn_into()
                    .ok()?;
                self.canvas = Some((canvas, ctx));
            }
            let (canvas, ctx) = self.canvas.as_ref()?;
            if canvas.width() != width {
                canvas.set_width(width);
            }
            if canvas.height() != height {
                canvas.set_height(height);
            }
            let (w, h) = (f64::from(width), f64::from(height));
            ctx.draw_image_with_html_video_element_and_dw_and_dh(&self.video, 0.0, 0.0, w, h)
                .ok()?;
            Some(ctx.get_image_data(0.0, 0.0, w, h).ok()?.data().0)
        }
    }

    impl Drop for Camera {
        fn drop(&mut self) {
            self.unlisten();
            let _ = self.video.pause();
            self.video.set_src_object(None);
            stop_tracks(&self.stream);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_names_split_into_five_kinds() {
        let cases = [
            ("NotAllowedError", CameraError::PermissionDenied),
            ("PermissionDeniedError", CameraError::PermissionDenied),
            ("NotFoundError", CameraError::NoCamera),
            ("OverconstrainedError", CameraError::NoCamera),
            ("DevicesNotFoundError", CameraError::NoCamera),
            ("NotReadableError", CameraError::InUse),
            ("TrackStartError", CameraError::InUse),
            ("NotSupportedError", CameraError::Unsupported),
            ("SecurityError", CameraError::Unsupported),
            ("AbortError", CameraError::Other),
        ];
        for (name, want) in cases {
            assert_eq!(camera_error_from_name(Some(name)), want, "{name}");
        }
        assert_eq!(camera_error_from_name(None), CameraError::Other);
    }
}

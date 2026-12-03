//! Windows のカメラ撮影（Issue #1674）。WinRT `MediaCapture` で既定のカメラから 1 枚撮る。
//!
//! - 撮影 UI・プレビューは出さない（Web と同じく、呼んだ時点の 1 枚を撮る）
//! - 同時に撮るのは 1 件。途中なら `Internal("camera busy")`
//! - 画面の破棄は画面が始めた撮影だけを、終了処理はすべての撮影を取り消す（契約 3.5 節）
//! - 取り消し・失敗を含む全経路で、保留中の操作の完了を待ってから `MediaCapture` を閉じる
//! - 画素・HRESULT・OS のエラー文はログにも結果にも出さない
//!
//! 天井: `InitializeAsync` は公式には STA 指定だが、MTA のワーカーで呼ぶ（`fandhe-cap-video-capture` と同じ）。
//! OS が操作の完了を返さないと、`capture` は戻らない。

use std::sync::mpsc::{Receiver, Sender};

use crate::CameraError;

const INTERNAL: CameraError = CameraError::Internal("camera");

/// 撮影中のスレッドへ届く合図。
enum Event {
    /// 保留中の操作が終わった（取り消しを含む）。
    Done(Result<(), CameraError>),
    /// 撮影をやめて、この失敗を返す。
    Stop(CameraError),
}

/// 進行中の撮影（同時 1 件）と、画面の世代。
struct Slot {
    /// 画面の破棄ごとに進む。破棄より前に作った画面の撮影を、後から始めない。
    screen: u64,
    /// 持ち主（画面なら世代、公開入口なら `None`）と合図の送り口。
    running: Option<(Option<u64>, Sender<Event>)>,
}

impl Slot {
    const fn new() -> Self {
        Self {
            screen: 0,
            running: None,
        }
    }

    fn begin(&mut self, owner: Option<u64>, tx: Sender<Event>) -> Result<(), CameraError> {
        if owner.is_some_and(|screen| screen != self.screen) {
            return Err(CameraError::Cancelled("camera"));
        }
        if self.running.is_some() {
            return Err(CameraError::Internal("camera busy"));
        }
        self.running = Some((owner, tx));
        Ok(())
    }

    fn drop_screen(&mut self) {
        self.screen += 1;
        if matches!(self.running, Some((Some(_), _))) {
            self.stop();
        }
    }

    fn stop(&self) {
        if let Some((_, tx)) = &self.running {
            let _ = tx.send(Event::Stop(CameraError::Cancelled("camera")));
        }
    }
}

/// 保留中の操作の終わりを待つ。`Stop` が先なら `cancel` を呼び、操作が終わってからその失敗を返す。
fn wait_done(rx: &Receiver<Event>, cancel: impl Fn()) -> Result<(), CameraError> {
    let mut stopped = None;
    loop {
        match rx.recv() {
            Ok(Event::Done(result)) => return stopped.map_or(result, Err),
            Ok(Event::Stop(e)) => {
                cancel();
                stopped.get_or_insert(e);
            }
            Err(_) => return Err(INTERNAL),
        }
    }
}

/// HRESULT を失敗の種別へ写す。
fn error_from_hresult(code: i32) -> CameraError {
    match code as u32 {
        // E_ACCESSDENIED
        0x8007_0005 => CameraError::PermissionDenied("camera"),
        // MF_E_NO_CAPTURE_DEVICES_AVAILABLE
        0xC00D_ABE0 => CameraError::Unsupported("camera"),
        _ => INTERNAL,
    }
}

#[cfg(target_os = "windows")]
pub(crate) use os::WindowsCamera;

#[cfg(target_os = "windows")]
mod os {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Mutex, MutexGuard};

    use fandhe_platform_windows::winrt_async::{spawn, spawn_action};
    use fandhe_runtime::teardown::{Teardown, register};
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
        ExifOrientationMode,
    };
    use windows::Media::Capture::{
        MediaCapture, MediaCaptureFailedEventHandler, MediaCaptureInitializationSettings,
        StreamingCaptureMode,
    };
    use windows::Media::MediaProperties::ImageEncodingProperties;
    use windows::Storage::Streams::InMemoryRandomAccessStream;
    use windows::core::{Result as WinResult, RuntimeType};
    use windows_future::{IAsyncAction, IAsyncInfo, IAsyncOperation};

    use super::{Event, INTERNAL, Slot, error_from_hresult, wait_done};
    use crate::{Camera, CameraError, Image, checked_rgba_len};

    static SLOT: Mutex<Slot> = Mutex::new(Slot::new());

    fn slot() -> MutexGuard<'static, Slot> {
        SLOT.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn os_error(e: windows::core::Error) -> CameraError {
        error_from_hresult(e.code().0)
    }

    /// 既定のカメラ。`capture` は撮り終わるまで戻らないため、UI スレッドから呼ばない。
    pub(crate) struct WindowsCamera {
        screen: Option<u64>,
    }

    impl WindowsCamera {
        /// 公開入口の撮影。画面の破棄では止まらない。
        pub(crate) fn public() -> Self {
            register_teardown();
            Self { screen: None }
        }

        /// 画面の撮影。UI スレッドで作る（作った後に画面が破棄されたら撮らない）。
        pub(crate) fn screen() -> Self {
            register_teardown();
            Self {
                screen: Some(slot().screen),
            }
        }
    }

    fn register_teardown() {
        register(
            Teardown::new("camera-capture")
                .on_exit(|| slot().stop())
                .on_screen_drop(|| slot().drop_screen()),
        );
    }

    impl Camera for WindowsCamera {
        fn capture(&self) -> Result<Image, CameraError> {
            let (tx, rx) = channel();
            slot().begin(self.screen, tx.clone())?;
            let result = Session { tx, rx }.capture();
            slot().running = None;
            result
        }
    }

    /// 1 回の撮影の合図の受け口。
    struct Session {
        tx: Sender<Event>,
        rx: Receiver<Event>,
    }

    impl Session {
        fn capture(&self) -> Result<Image, CameraError> {
            let stream = InMemoryRandomAccessStream::new().map_err(os_error)?;
            let camera = MediaCapture::new().map_err(os_error)?;
            let shot = self.shoot(&camera, &stream);
            let closed = camera.Close().map_err(|_| INTERNAL);
            shot.and(closed)?;
            self.decode(&stream)
        }

        fn shoot(
            &self,
            camera: &MediaCapture,
            stream: &InMemoryRandomAccessStream,
        ) -> Result<(), CameraError> {
            let settings = MediaCaptureInitializationSettings::new().map_err(os_error)?;
            // 映像だけを使う（マイクの許可を求めない）。
            settings
                .SetStreamingCaptureMode(StreamingCaptureMode::Video)
                .map_err(os_error)?;
            self.action(camera.InitializeWithSettingsAsync(&settings))?;
            let jpeg = ImageEncodingProperties::CreateJpeg().map_err(os_error)?;
            let tx = self.tx.clone();
            let failed = camera
                .Failed(&MediaCaptureFailedEventHandler::new(move |_, _| {
                    let _ = tx.send(Event::Stop(INTERNAL));
                    Ok(())
                }))
                .map_err(os_error)?;
            let shot = self.action(camera.CapturePhotoToStreamAsync(&jpeg, stream));
            let removed = camera.RemoveFailed(failed).map_err(|_| INTERNAL);
            shot.and(removed)
        }

        /// 撮れた JPEG を、向きを直した RGBA にする。
        fn decode(&self, stream: &InMemoryRandomAccessStream) -> Result<Image, CameraError> {
            stream.Seek(0).map_err(os_error)?;
            let decoder = self.operation(BitmapDecoder::CreateAsync(stream))?;
            let width = decoder.OrientedPixelWidth().map_err(os_error)?;
            let height = decoder.OrientedPixelHeight().map_err(os_error)?;
            let len = checked_rgba_len(width, height)?;
            let transform = BitmapTransform::new().map_err(os_error)?;
            let pixels = self.operation(decoder.GetPixelDataTransformedAsync(
                BitmapPixelFormat::Rgba8,
                BitmapAlphaMode::Straight,
                &transform,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::ColorManageToSRgb,
            ))?;
            let rgba = pixels.DetachPixelData().map_err(os_error)?.to_vec();
            if rgba.len() != len {
                return Err(INTERNAL);
            }
            Ok(Image {
                width,
                height,
                rgba,
            })
        }

        fn action(&self, op: WinResult<IAsyncAction>) -> Result<(), CameraError> {
            self.wait(spawn_action(op, &self.tx, |r| {
                Event::Done(r.map_err(os_error))
            }))
        }

        fn operation<T: RuntimeType + Send + 'static>(
            &self,
            op: WinResult<IAsyncOperation<T>>,
        ) -> Result<T, CameraError> {
            let (value_tx, value_rx) = channel();
            self.wait(spawn(op, &self.tx, move |r| {
                Event::Done(r.map_err(os_error).map(|value| {
                    let _ = value_tx.send(value);
                }))
            }))?;
            value_rx.try_recv().map_err(|_| INTERNAL)
        }

        fn wait(&self, op: WinResult<IAsyncInfo>) -> Result<(), CameraError> {
            let op = op.map_err(os_error)?;
            wait_done(&self.rx, || {
                let _ = op.Cancel();
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn hresult_maps_to_error_kinds() {
        assert!(matches!(
            error_from_hresult(0x8007_0005_u32 as i32),
            CameraError::PermissionDenied("camera")
        ));
        assert!(matches!(
            error_from_hresult(0xC00D_ABE0_u32 as i32),
            CameraError::Unsupported("camera")
        ));
        assert!(matches!(
            error_from_hresult(0x8000_4005_u32 as i32),
            CameraError::Internal("camera")
        ));
    }

    /// 取り消しは操作を止め、操作が終わってから返す（撮れていても成功にしない）。
    #[test]
    fn stop_cancels_and_waits_for_the_operation() {
        let (tx, rx) = channel();
        tx.send(Event::Stop(CameraError::Cancelled("camera")))
            .unwrap();
        let cancelled = Cell::new(false);
        let result = wait_done(&rx, || {
            cancelled.set(true);
            tx.send(Event::Done(Ok(()))).unwrap();
        });
        assert!(cancelled.get());
        assert!(matches!(result, Err(CameraError::Cancelled("camera"))));
        assert!(rx.try_recv().is_err(), "操作の終わりを受け取ってから返す");
    }

    #[test]
    fn screen_drop_stops_only_the_screen_capture() {
        let mut slot = Slot::new();
        let (tx, rx) = channel();
        slot.begin(Some(0), tx.clone()).unwrap();
        assert!(matches!(
            slot.begin(None, tx.clone()),
            Err(CameraError::Internal("camera busy"))
        ));
        slot.drop_screen();
        assert!(matches!(rx.try_recv(), Ok(Event::Stop(_))));

        // 破棄より前に作った画面の撮影は、後から始まらない。
        slot.running = None;
        assert!(matches!(
            slot.begin(Some(0), tx.clone()),
            Err(CameraError::Cancelled("camera"))
        ));

        // 公開入口の撮影は、画面の破棄では止まらず、終了処理で止まる。
        slot.begin(None, tx).unwrap();
        slot.drop_screen();
        assert!(rx.try_recv().is_err());
        slot.stop();
        assert!(matches!(rx.try_recv(), Ok(Event::Stop(_))));
    }
}

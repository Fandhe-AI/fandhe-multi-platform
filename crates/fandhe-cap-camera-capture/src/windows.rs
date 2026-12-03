//! Windows のカメラ撮影（Issue #1674）。WinRT `MediaCapture` で既定のカメラから 1 枚撮る。
//!
//! 同時 1 件・取り消し・解放の契約は `docs/architecture/desktop-camera-capture.md`。
//!
//! - 撮影 UI・プレビューは出さない（Web と同じく、呼んだ時点の 1 枚を撮る）
//! - 画素・HRESULT・OS のエラー文はログにも結果にも出さない
//!
//! 天井: `InitializeAsync` は公式には STA 指定だが、MTA のワーカーで呼ぶ（`fandhe-cap-video-capture` と同じ）。

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, MutexGuard};

use crate::CameraError;

const INTERNAL: CameraError = CameraError::Internal("camera");

/// 撮影中のスレッドへ届く合図。
enum Event {
    /// 保留中の操作が終わった（取り消しを含む）。
    Done(Result<(), CameraError>),
    /// 撮影をやめて、この失敗を返す。
    Stop(CameraError),
}

/// 進行中の撮影（同時 1 件）と、画面の世代、閉じられなかったカメラ。
struct Slot<C> {
    /// 画面の破棄ごとに進む。破棄より前に作った画面の撮影を、後から始めない。
    screen: u64,
    /// 持ち主（画面なら世代、公開入口なら `None`）と合図の送り口。
    running: Option<(Option<u64>, Sender<Event>)>,
    /// 閉じ直せるまで、次の撮影を始めない。
    unclosed: Option<C>,
}

impl<C> Slot<C> {
    const fn new() -> Self {
        Self {
            screen: 0,
            running: None,
            unclosed: None,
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

fn lock<C>(slot: &Mutex<Slot<C>>) -> MutexGuard<'_, Slot<C>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// 1 回の撮影の合図の受け口。
struct Session {
    tx: Sender<Event>,
    rx: Receiver<Event>,
}

impl Session {
    /// `Stop` が届いていれば、その失敗を返す。
    fn check_stop(&self) -> Result<(), CameraError> {
        match self.rx.try_recv() {
            Ok(Event::Stop(e)) => Err(e),
            _ => Ok(()),
        }
    }

    /// 1 段を進めて、操作の終わりを待つ。`Stop` が先に届いていれば始めず、途中なら `cancel` して終わりを待つ。
    fn stage<Op>(
        &self,
        start: impl FnOnce() -> Result<Op, CameraError>,
        cancel: impl Fn(&Op),
    ) -> Result<(), CameraError> {
        self.check_stop()?;
        let op = start()?;
        let mut stopped = None;
        loop {
            match self.rx.recv() {
                Ok(Event::Done(result)) => return stopped.map_or(result, Err),
                Ok(Event::Stop(e)) => {
                    cancel(&op);
                    stopped.get_or_insert(e);
                }
                Err(_) => return Err(INTERNAL),
            }
        }
    }
}

/// 1 件の撮影を受け付けて終わらせる。前に閉じられなかったカメラを先に閉じ直し、閉じられなければ `shoot` を呼ばない。
fn run<C, T>(
    slot: &Mutex<Slot<C>>,
    owner: Option<u64>,
    close: impl Fn(&C) -> bool,
    shoot: impl FnOnce(&Session) -> Result<T, CameraError>,
) -> Result<T, CameraError> {
    let (tx, rx) = channel();
    let session = Session { tx, rx };
    lock(slot).begin(owner, session.tx.clone())?;
    let unclosed = lock(slot).unclosed.take();
    let result = unclosed
        .map_or(Ok(()), |camera| release(slot, camera, close, Ok(())))
        .and_then(|()| shoot(&session));
    lock(slot).running = None;
    // ここから先に `Stop` は届かない。届いていれば、撮れていても成功にしない。
    result.and_then(|value| session.check_stop().map(|()| value))
}

/// カメラを閉じて、撮影の結果を返す。閉じられなければカメラを残し、撮れていても取り消しでも失敗にする。
fn release<C>(
    slot: &Mutex<Slot<C>>,
    camera: C,
    close: impl Fn(&C) -> bool,
    shot: Result<(), CameraError>,
) -> Result<(), CameraError> {
    if close(&camera) {
        return shot;
    }
    lock(slot).unclosed = Some(camera);
    match shot {
        Ok(()) | Err(CameraError::Cancelled(_)) => Err(INTERNAL),
        failed => failed,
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
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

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
    use windows::core::{AgileReference, Result as WinResult, RuntimeType};
    use windows_future::{IAsyncAction, IAsyncOperation};

    use super::{Event, INTERNAL, Session, Slot, error_from_hresult, lock, release, run};
    use crate::{Camera, CameraError, Image, checked_rgba_len};

    static SLOT: Mutex<Slot<AgileReference<MediaCapture>>> = Mutex::new(Slot::new());

    fn close(camera: &AgileReference<MediaCapture>) -> bool {
        camera.resolve().and_then(|c| c.Close()).is_ok()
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
                screen: Some(lock(&SLOT).screen),
            }
        }
    }

    fn register_teardown() {
        register(
            Teardown::new("camera-capture")
                .on_exit(|| lock(&SLOT).stop())
                .on_screen_drop(drop_screen),
        );
    }

    fn drop_screen() {
        let unclosed = {
            let mut slot = lock(&SLOT);
            slot.drop_screen();
            slot.unclosed.is_some()
        };
        if unclosed {
            // 閉じ直すだけ。UI スレッドを止めない。スレッドを作れなければ、次の撮影が閉じ直す。
            let _ = std::thread::Builder::new().spawn(|| run(&SLOT, None, close, |_| Ok(())));
        }
    }

    impl Camera for WindowsCamera {
        fn capture(&self) -> Result<Image, CameraError> {
            run(&SLOT, self.screen, close, Session::capture)
        }
    }

    impl Session {
        fn capture(&self) -> Result<Image, CameraError> {
            let stream = InMemoryRandomAccessStream::new().map_err(os_error)?;
            let camera = MediaCapture::new().map_err(os_error)?;
            // 閉じられなかったときに残す参照。カメラを開く前に作り、開いた後の失敗を作らない。
            let held = AgileReference::new(&camera).map_err(os_error)?;
            release(&SLOT, held, close, self.shoot(&camera, &stream))?;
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
            self.action(|| camera.InitializeWithSettingsAsync(&settings))?;
            let jpeg = ImageEncodingProperties::CreateJpeg().map_err(os_error)?;
            let tx = self.tx.clone();
            let failed = camera
                .Failed(&MediaCaptureFailedEventHandler::new(move |_, _| {
                    let _ = tx.send(Event::Stop(INTERNAL));
                    Ok(())
                }))
                .map_err(os_error)?;
            let shot = self.action(|| camera.CapturePhotoToStreamAsync(&jpeg, stream));
            let removed = camera.RemoveFailed(failed).map_err(|_| INTERNAL);
            shot.and(removed)
        }

        /// 撮れた JPEG を、向きを直した RGBA にする。
        fn decode(&self, stream: &InMemoryRandomAccessStream) -> Result<Image, CameraError> {
            stream.Seek(0).map_err(os_error)?;
            let decoder = self.operation(|| BitmapDecoder::CreateAsync(stream))?;
            let width = decoder.OrientedPixelWidth().map_err(os_error)?;
            let height = decoder.OrientedPixelHeight().map_err(os_error)?;
            let len = checked_rgba_len(width, height)?;
            let transform = BitmapTransform::new().map_err(os_error)?;
            let pixels = self.operation(|| {
                decoder.GetPixelDataTransformedAsync(
                    BitmapPixelFormat::Rgba8,
                    BitmapAlphaMode::Straight,
                    &transform,
                    ExifOrientationMode::RespectExifOrientation,
                    ColorManagementMode::ColorManageToSRgb,
                )
            })?;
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

        fn action(
            &self,
            start: impl FnOnce() -> WinResult<IAsyncAction>,
        ) -> Result<(), CameraError> {
            self.stage(
                || {
                    spawn_action(start(), &self.tx, |r| Event::Done(r.map_err(os_error)))
                        .map_err(os_error)
                },
                |op| {
                    let _ = op.Cancel();
                },
            )
        }

        fn operation<T: RuntimeType + Send + 'static>(
            &self,
            start: impl FnOnce() -> WinResult<IAsyncOperation<T>>,
        ) -> Result<T, CameraError> {
            let (value_tx, value_rx) = channel();
            self.stage(
                || {
                    spawn(start(), &self.tx, move |r| {
                        Event::Done(r.map_err(os_error).map(|value| {
                            let _ = value_tx.send(value);
                        }))
                    })
                    .map_err(os_error)
                },
                |op| {
                    let _ = op.Cancel();
                },
            )?;
            value_rx.try_recv().map_err(|_| INTERNAL)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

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

    const STOP: Event = Event::Stop(CameraError::Cancelled("camera"));

    fn session() -> Session {
        let (tx, rx) = channel();
        Session { tx, rx }
    }

    /// 取り消しは操作を止め、操作が終わってから返す（撮れていても成功にしない）。
    #[test]
    fn stop_cancels_and_waits_for_the_operation() {
        let s = session();
        let cancelled = Cell::new(false);
        let result = s.stage(
            || s.tx.send(STOP).map_err(|_| INTERNAL),
            |()| {
                cancelled.set(true);
                s.tx.send(Event::Done(Ok(()))).unwrap();
            },
        );
        assert!(cancelled.get());
        assert!(matches!(result, Err(CameraError::Cancelled("camera"))));
        assert!(s.rx.try_recv().is_err(), "操作の終わりを受け取ってから返す");
    }

    /// 初期化の完了の直後に画面が破棄されたら、撮影を始めない。
    #[test]
    fn stop_after_a_stage_prevents_the_next_one() {
        let s = session();
        let done = || s.tx.send(Event::Done(Ok(()))).map_err(|_| INTERNAL);
        let init = s.stage(
            || done().and_then(|()| s.tx.send(STOP).map_err(|_| INTERNAL)),
            |()| {},
        );
        assert!(init.is_ok());
        let started = Cell::new(false);
        let photo = s.stage(
            || {
                started.set(true);
                done()
            },
            |()| {},
        );
        assert!(!started.get());
        assert!(matches!(photo, Err(CameraError::Cancelled("camera"))));
    }

    /// 最後の段の後に届いた取り消しも、成功にしない。
    #[test]
    fn stop_before_the_end_is_not_a_success() {
        let slot = Mutex::new(Slot::<()>::new());
        let result = run(
            &slot,
            Some(0),
            |()| true,
            |_| {
                lock(&slot).drop_screen();
                Ok(())
            },
        );
        assert!(matches!(result, Err(CameraError::Cancelled("camera"))));
    }

    /// 閉じられなかったカメラを閉じ直せるまで、次の撮影を始めない。
    #[test]
    fn unclosed_camera_blocks_the_next_capture() {
        let slot = Mutex::new(Slot::new());
        let shots = Cell::new(0);
        let capture = |closes: bool, shot| {
            run(
                &slot,
                None,
                |_| closes,
                |_| {
                    shots.set(shots.get() + 1);
                    release(&slot, "camera", |_| closes, shot)
                },
            )
        };
        assert!(matches!(
            capture(false, Ok(())),
            Err(CameraError::Internal("camera"))
        ));
        assert!(matches!(
            capture(false, Ok(())),
            Err(CameraError::Internal("camera"))
        ));
        assert_eq!(shots.get(), 1, "閉じ直せない間は撮らない");
        assert!(capture(true, Ok(())).is_ok());
        assert_eq!(shots.get(), 2);

        // 取り消しは失敗に変え、ほかの失敗はそのまま返す。
        let cancelled = Err(CameraError::Cancelled("camera"));
        assert!(matches!(
            capture(false, cancelled),
            Err(CameraError::Internal("camera"))
        ));
        assert!(capture(true, Ok(())).is_ok());
        let denied = Err(CameraError::PermissionDenied("camera"));
        assert!(matches!(
            capture(false, denied),
            Err(CameraError::PermissionDenied("camera"))
        ));
    }

    #[test]
    fn screen_drop_stops_only_the_screen_capture() {
        let mut slot = Slot::<()>::new();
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

//! Windows のカメラ撮影（Issue #1674）。WinRT `MediaCapture` で既定のカメラから 1 枚撮る。
//!
//! 同時 1 件・取り消し・解放は `desktop.rs`。
//!
//! - 撮影 UI・プレビューは出さない（Web と同じく、呼んだ時点の 1 枚を撮る）
//! - 画素・HRESULT・OS のエラー文はログにも結果にも出さない
//!
//! 天井: `InitializeAsync` は公式には STA 指定だが、MTA のワーカーで呼ぶ（`fandhe-cap-video-capture` と同じ）。

use crate::CameraError;
use crate::desktop::INTERNAL;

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
pub(crate) use os::{Handle, close};

#[cfg(target_os = "windows")]
mod os {
    use std::sync::mpsc::channel;

    use fandhe_platform_windows::winrt_async::{spawn, spawn_action};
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

    use super::error_from_hresult;
    use crate::desktop::{Event, INTERNAL, SLOT, Session, release};
    use crate::{CameraError, Image, checked_rgba_len};

    pub(crate) type Handle = AgileReference<MediaCapture>;

    pub(crate) fn close(camera: &Handle) -> bool {
        camera.resolve().and_then(|c| c.Close()).is_ok()
    }

    fn os_error(e: windows::core::Error) -> CameraError {
        error_from_hresult(e.code().0)
    }

    impl Session {
        pub(crate) fn capture(&self) -> Result<Image, CameraError> {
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
}

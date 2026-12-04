//! macOS のカメラ撮影（Issue #1674）。`macos/fandhe_macos_camera.m`（AVFoundation）で既定のカメラから 1 枚撮る。
//!
//! 同時 1 件・取り消し・解放は `desktop.rs`。C ABI の契約は `.m` の冒頭。
//!
//! - 撮影 UI・プレビューは出さない（Web・Windows と同じく、呼んだ時点の 1 枚を撮る）
//! - 画素・デバイス名・OS のエラー文はログにも結果にも出さない
//!
//! 天井: 写真の色空間は sRGB とみなす（ICC プロファイルを当てない）。

use std::io::Cursor;
use std::sync::mpsc::Sender;

use image::codecs::jpeg::JpegDecoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder};

use crate::desktop::{Event, INTERNAL, Session};
use crate::{CameraError, Image, checked_rgba_len};

/// 進行中の撮影へ `.m` からの知らせを渡す口。前の撮影の遅れた知らせは番号で捨てる。
struct Inbox {
    id: u64,
    tx: Option<Sender<Event>>,
    jpeg: Vec<u8>,
}

impl Inbox {
    const fn new() -> Self {
        Self {
            id: 0,
            tx: None,
            jpeg: Vec::new(),
        }
    }

    fn open(&mut self, tx: Sender<Event>) -> u64 {
        self.id += 1;
        self.tx = Some(tx);
        self.id
    }

    /// 口を閉じて、届いた写真を返す。
    fn close(&mut self) -> Vec<u8> {
        self.tx = None;
        std::mem::take(&mut self.jpeg)
    }

    fn receive(&mut self, id: u64, kind: i32, jpeg: &[u8]) {
        let Some(tx) = self.tx.as_ref().filter(|_| id == self.id) else {
            return;
        };
        self.jpeg = jpeg.to_vec();
        let _ = tx.send(match kind {
            0 => Event::Done(Ok(())),
            1 => Event::Done(Err(CameraError::PermissionDenied("camera"))),
            3 => Event::Stop(INTERNAL),
            _ => Event::Done(Err(INTERNAL)),
        });
    }
}

/// `.m` の同期の戻り値を写す。
fn started(code: i32) -> Result<(), CameraError> {
    match code {
        0 => Ok(()),
        1 => Err(CameraError::Unsupported("camera")),
        _ => Err(INTERNAL),
    }
}

/// 撮影の段。止まったカメラから完了が届くとは限らないため、取り消しは完了を待たずに終える。
/// カメラは、続く `release` が止める。
pub(crate) fn take_photo(
    session: &Session,
    start: impl FnOnce() -> Result<(), CameraError>,
) -> Result<(), CameraError> {
    session.stage(start, |()| {
        let _ = session.tx.send(Event::Done(Ok(())));
    })
}

/// 撮れた JPEG を、向きを直した RGBA にする。
fn decode(jpeg: &[u8]) -> Result<Image, CameraError> {
    let mut decoder = JpegDecoder::new(Cursor::new(jpeg)).map_err(|_| INTERNAL)?;
    let (width, height) = decoder.dimensions();
    checked_rgba_len(width, height)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| INTERNAL)?;
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    Ok(Image {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

#[cfg(target_os = "macos")]
pub(crate) use os::{Handle, close};

#[cfg(target_os = "macos")]
mod os {
    use std::sync::{Mutex, MutexGuard};

    use super::{Inbox, decode, started, take_photo};
    use crate::desktop::{SLOT, Session, release};
    use crate::{CameraError, Image};

    static INBOX: Mutex<Inbox> = Mutex::new(Inbox::new());

    fn inbox() -> MutexGuard<'static, Inbox> {
        INBOX.lock().unwrap_or_else(|e| e.into_inner())
    }

    // SAFETY: `macos/fandhe_macos_camera.m` が定義する C ABI と一致する。4 関数とも値だけを受け取り、
    // どのスレッドから呼んでもよい。同時に呼ばないことは `desktop.rs` の「同時 1 件」が守る。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        safe fn fandhe_macos_camera_authorize(id: u64) -> i32;
        safe fn fandhe_macos_camera_open(id: u64) -> i32;
        safe fn fandhe_macos_camera_shoot(id: u64) -> i32;
        safe fn fandhe_macos_camera_close() -> i32;
    }

    /// 開いているカメラは `.m` が 1 つだけ持つ。
    pub(crate) struct Handle;

    pub(crate) fn close(_: &Handle) -> bool {
        fandhe_macos_camera_close() == 1
    }

    impl Session {
        pub(crate) fn capture(&self) -> Result<Image, CameraError> {
            let id = inbox().open(self.tx.clone());
            let shot = release(&SLOT, Handle, close, self.shoot(id));
            let jpeg = inbox().close();
            shot?;
            self.check_stop()?;
            decode(&jpeg)
        }

        fn shoot(&self, id: u64) -> Result<(), CameraError> {
            // 許可の窓は取り下げられない。取り消されても応答を待つ。
            self.stage(|| started(fandhe_macos_camera_authorize(id)), |()| {})?;
            self.check_stop()?;
            started(fandhe_macos_camera_open(id))?;
            take_photo(self, || started(fandhe_macos_camera_shoot(id)))
        }
    }

    /// `.m` からの知らせの受け口。
    ///
    /// # Safety
    ///
    /// `jpeg` は、`len` が 0 でなければ、呼び出しの間だけ読める `len` バイトを指す。
    #[allow(unsafe_code)]
    #[unsafe(no_mangle)]
    unsafe extern "C" fn fandhe_rust_camera_capture_event(
        id: u64,
        kind: i32,
        jpeg: *const u8,
        len: usize,
    ) {
        let jpeg = if len == 0 {
            &[]
        } else {
            // SAFETY: 呼び出し側（`.m`）が `len` バイトを読めることを約束する（上の `# Safety`）。この呼び出しの中で写す。
            unsafe { std::slice::from_raw_parts(jpeg, len) }
        };
        inbox().receive(id, kind, jpeg);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use image::codecs::jpeg::JpegEncoder;
    use image::{ImageEncoder, RgbImage};

    use super::*;

    /// 左半分が赤、右半分が青の 16x8 の JPEG。`orientation` は EXIF の向き。
    fn jpeg(orientation: u8) -> Vec<u8> {
        let photo = RgbImage::from_fn(16, 8, |x, _| {
            image::Rgb(if x < 8 { [255, 0, 0] } else { [0, 0, 255] })
        });
        let mut exif = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0]);
        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new(&mut out);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.encode_image(&photo).unwrap();
        out
    }

    fn is_red(image: &Image, x: u32, y: u32) -> bool {
        let at = ((y * image.width + x) * 4) as usize;
        image.rgba[at] > 200 && image.rgba[at + 2] < 60 && image.rgba[at + 3] == 255
    }

    #[test]
    fn photo_is_decoded_upright() {
        let plain = decode(&jpeg(1)).unwrap();
        assert_eq!((plain.width, plain.height), (16, 8));
        assert_eq!(plain.rgba.len(), 16 * 8 * 4);
        assert!(is_red(&plain, 1, 4) && !is_red(&plain, 14, 4));

        // 6 は「時計回りに 90 度回して見る」。左の赤が上に来る。
        let turned = decode(&jpeg(6)).unwrap();
        assert_eq!((turned.width, turned.height), (8, 16));
        assert!(is_red(&turned, 4, 1) && !is_red(&turned, 4, 14));
    }

    #[test]
    fn broken_photo_is_not_a_success() {
        assert!(matches!(decode(&[]), Err(CameraError::Internal("camera"))));
        assert!(matches!(
            decode(b"not a jpeg"),
            Err(CameraError::Internal("camera"))
        ));
        // 寸法だけを上限より大きく書き換える。画素を確保する前に断る。
        let mut huge = jpeg(1);
        let sof = huge.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        huge[sof + 5..sof + 9].copy_from_slice(&[0x40, 0, 0x40, 0]);
        assert!(matches!(
            decode(&huge),
            Err(CameraError::InvalidImageSize(16384, 16384))
        ));
    }

    #[test]
    fn codes_map_to_error_kinds() {
        assert!(started(0).is_ok());
        assert!(matches!(
            started(1),
            Err(CameraError::Unsupported("camera"))
        ));
        assert!(matches!(started(2), Err(CameraError::Internal("camera"))));

        let (tx, rx) = channel();
        let mut inbox = Inbox::new();
        let id = inbox.open(tx);
        inbox.receive(id, 1, &[]);
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::Done(Err(CameraError::PermissionDenied("camera"))))
        ));
        inbox.receive(id, 2, &[]);
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::Done(Err(CameraError::Internal("camera"))))
        ));
        inbox.receive(id, 3, &[]);
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::Stop(CameraError::Internal("camera")))
        ));
        inbox.receive(id, 0, &[1, 2]);
        assert!(matches!(rx.try_recv(), Ok(Event::Done(Ok(())))));
        assert_eq!(inbox.close(), [1, 2]);
    }

    /// 前の撮影の遅れた知らせは、次の撮影へ混ざらない。
    #[test]
    fn late_event_does_not_reach_the_next_capture() {
        let (tx, rx) = channel();
        let mut inbox = Inbox::new();
        let first = inbox.open(tx.clone());
        inbox.close();
        inbox.receive(first, 0, &[1]);
        let second = inbox.open(tx);
        inbox.receive(first, 0, &[1]);
        assert!(rx.try_recv().is_err());
        assert!(inbox.jpeg.is_empty());
        inbox.receive(second, 0, &[2]);
        assert!(rx.try_recv().is_ok());
        assert_eq!(inbox.close(), [2]);
    }
}

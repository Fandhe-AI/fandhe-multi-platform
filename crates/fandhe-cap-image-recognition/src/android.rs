//! Android の文字認識（Issue #1697。設計は `docs/architecture/android-image-recognition.md` の 3〜6 節）。写真選択の受け取り
//! （[`present_picker`]）で選んだ画像を検査し、ML Kit の OCR を Java の `ImageRecognitionHelper`（自前の直列のワーカー）へ積んで待たない。
//! 完了は `nativeOnImageRecognitionResult` で要求ごとに 1 回だけ届き、`driver::bridge` の slot へ置く（画面 effect・公開入口と共有）。
//!
//! 結果コード・復号の長辺の上限・EXIF の向き（回転と鏡像反転）はこのファイルを正にし、Java へ引数で渡す（Java に同じ値を書かない。
//! 契約表 5）。写像（[`outcome_from_java`]）・向き（[`exif_transform`]・[`exif_orientation`]）・受け取り（[`on_picked`]）は OS に触れない
//! 関数で、ホストで試験する。JNI に触れるのは `target_os = "android"` の部分だけ。画像の内容・認識した文字はログへ出さない。

use fandhe_cap_photo_picker::PhotoPickerError;
use fandhe_device::file_picker::PickedFile;
use fandhe_device::photo_picker::PickedPhoto;

use crate::contract::normalize_lines;
use crate::driver::{bridge, check_picked};
use crate::error::ImageRecognitionError;

/// Java の結果コード（`ImageRecognitionHelper` の `CODE_*` と同じ値。§4 の表）。2 と取り決めの外は失敗。
const CODE_OK: i32 = 0;
const CODE_UNSUPPORTED: i32 = 1;

/// 復号の長辺の上限（§4）。iOS の `.m` が HEIC を変換する長辺と同じ。Java は `inSampleSize` でこれ以下へ落としてから復号する。
#[cfg(target_os = "android")]
const MAX_SIDE: i32 = 4096;

/// Java の結果を契約の結果へ写す（§4 の表）。0 は `lines` が非 null のときだけ成功（0 行は「文字が無い」成功）。`lines` が null
/// （要素の null・読み取りの失敗を含む）の 0、1 以外は失敗で、0 行の成功へ畳まない（契約表 6）。
pub(crate) fn outcome_from_java(code: i32, lines: Option<Vec<String>>) -> bridge::Outcome {
    match (code, lines) {
        (CODE_OK, Some(lines)) => Ok(Some(normalize_lines(lines))),
        (CODE_UNSUPPORTED, _) => Err(ImageRecognitionError::Unsupported("image_recognition")),
        _ => Err(ImageRecognitionError::Internal("image_recognition ocr")),
    }
}

/// Java の結果を slot へ置く（`nativeOnImageRecognitionResult` の本体）。discard 後・旧 id・重複は id 照合で捨てて `false`。
pub(crate) fn on_java_result(request_id: u64, code: i32, lines: Option<Vec<String>>) -> bool {
    bridge::deliver(request_id, outcome_from_java(code, lines))
}

/// EXIF の Orientation（1〜8）を「左右反転してから、時計回りに回して正立させる角度」へ写す（#1699）。Java は反転を `Bitmap` へ当て、
/// 角度は `InputImage.fromBitmap(bitmap, degrees)` に渡す。2・4・5・7 は鏡像反転を含み、回転だけでは表せない。範囲外は 1 と同じ。
pub(crate) fn exif_transform(orientation: u8) -> (i32, bool) {
    match orientation {
        2 => (0, true),
        3 => (180, false),
        4 => (180, true),
        5 => (270, true),
        6 => (90, false),
        7 => (90, true),
        8 => (270, false),
        _ => (0, false),
    }
}

/// 画像の EXIF の Orientation を読む（ヘッダーだけ。画素は復号しない）。無い・読めない・JPEG と PNG 以外は 1（§4）。
pub(crate) fn exif_orientation(bytes: &[u8]) -> u8 {
    use image::ImageDecoder;
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut d| d.orientation().ok())
        .map_or(1, |o| o.to_exif())
}

/// 写真選択の受け取りの本体（Java の `fandhe-photo-pick` スレッドか UI スレッドで呼ばれる）。検査を済ませ、通った画像は `start` で
/// OCR を Java のワーカーへ積む（待たない。結果は後で [`on_java_result`] へ届く）。キャンセル・写真選択の失敗（1:1）・検査の失敗と、
/// `start` の同期的な失敗（JNI 呼び出しの失敗）はここで slot へ置く。画像のバイト列は `start` が Java へ複製した後に解放する。
pub(crate) fn on_picked(
    request_id: u64,
    result: Result<Option<PickedFile>, PhotoPickerError>,
    start: impl FnOnce(u64, &PickedPhoto) -> bool,
) {
    let outcome = match check_picked(result) {
        Ok(Some(photo)) => {
            if start(request_id, &photo) {
                return;
            }
            Err(ImageRecognitionError::Internal("image_recognition ocr"))
        }
        other => other.map(|_| None),
    };
    bridge::deliver(request_id, outcome);
}

/// 写真選択を出し、`request_id` の受け取りを登録する（`driver::present_picker` の Android 分）。`false` は提示依頼自体の同期的な失敗。
#[cfg(target_os = "android")]
pub(crate) fn present_picker(request_id: u64) -> bool {
    fandhe_cap_photo_picker::present_android_photo_picker(Box::new(move |result| {
        on_picked(request_id, result, start_ocr);
    }))
}

/// `ImageRecognitionHelper.recognize(Context, long, byte[], int, int, boolean)`（static）を JNI で呼ぶ。Java はワーカーへ積んで
/// すぐ戻る。`false` はメソッド未検出・例外送出等（例外は `with_activity` が片付ける）。署名は Java 側の定義と一致させる。
#[cfg(target_os = "android")]
fn start_ocr(request_id: u64, photo: &PickedPhoto) -> bool {
    use fandhe_platform_android::{JniCallFailed, android_app, with_activity_class};
    use jni::objects::JValue;
    let Some(app) = android_app() else {
        return false;
    };
    let (degrees, mirror) = exif_transform(exif_orientation(&photo.bytes));
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.ImageRecognitionHelper"),
        |env, activity, class| -> Result<(), JniCallFailed> {
            let bytes = env.byte_array_from_slice(&photo.bytes)?;
            env.call_static_method(
                class,
                jni::jni_str!("recognize"),
                jni::jni_sig!((android.content.Context, long, byte[], int, int, boolean) -> ()),
                &[
                    JValue::Object(activity),
                    JValue::Long(request_id as jni::sys::jlong),
                    JValue::Object(&bytes),
                    JValue::Int(MAX_SIDE),
                    JValue::Int(degrees),
                    JValue::Bool(mirror),
                ],
            )?;
            Ok(())
        },
    )
    .is_ok()
}

/// `lines`（`String[]`）を読む。配列か要素が null なら `None`（失敗へ写す。空の成功にしない）。
#[cfg(target_os = "android")]
fn read_lines(
    env: &mut jni::Env,
    lines: &jni::objects::JObjectArray,
) -> Result<Option<Vec<String>>, jni::errors::Error> {
    if lines.is_null() {
        return Ok(None);
    }
    let n = lines.len(env)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        // 要素ごとに local 参照を解放し、行が多くても上限に当たらないようにする。
        let one = env.with_local_frame(4, |env| -> Result<Option<String>, jni::errors::Error> {
            let obj = lines.get_element(env, i)?;
            if obj.is_null() {
                return Ok(None);
            }
            let s = env.cast_local::<jni::objects::JString>(obj)?;
            s.try_to_string(env).map(Some)
        })?;
        let Some(one) = one else {
            return Ok(None);
        };
        out.push(one);
    }
    Ok(Some(out))
}

/// `ImageRecognitionHelper.nativeOnImageRecognitionResult`（Java 側）から要求ごとに 1 回呼ばれる JNI エクスポート関数。行を読み、
/// [`on_java_result`] で slot へ置いて再描画を要求する（入力のない egui が次フレームを描かず、画面が処理中のまま止まらないため）。
/// 行を読めなかったときは失敗で置く。認識した文字はログへ出さない。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`EnvUnowned::with_env` が JNI アタッチメントの安全な取り扱い（`catch_unwind` による
/// panic の遮断込み）を担う。`#[unsafe(no_mangle)]` は JNI 命名規約上の固定シンボル名で、既存の JNI エクスポートと同じ根拠。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_ImageRecognitionHelper_nativeOnImageRecognitionResult<
    'caller,
>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    request_id: jni::sys::jlong,
    code: jni::sys::jint,
    lines: jni::objects::JObjectArray<'caller>,
) {
    let read = unowned_env.with_env(|env| read_lines(env, &lines));
    let lines = match read.into_outcome() {
        jni::Outcome::Ok(lines) => lines,
        _ => None,
    };
    on_java_result(request_id as u64, code, lines);
    fandhe_runtime::request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tests::{lock, png_with_size};
    use image::{DynamicImage, RgbImage, metadata::Orientation};

    fn lines(v: &[&str]) -> Option<Vec<String>> {
        Some(v.iter().map(|s| s.to_string()).collect())
    }

    const OCR_FAILED: ImageRecognitionError =
        ImageRecognitionError::Internal("image_recognition ocr");

    #[test]
    fn java_codes_map_to_contract() {
        assert_eq!(
            outcome_from_java(0, lines(&[" a ", "", "b"])),
            Ok(Some(vec!["a".to_string(), "b".to_string()]))
        );
        // 0 行は「文字が無い」成功。
        assert_eq!(outcome_from_java(0, lines(&[])), Ok(Some(vec![])));
        // 0 でも lines が null（要素の null を含む）なら失敗。
        assert_eq!(outcome_from_java(0, None), Err(OCR_FAILED));
        assert_eq!(
            outcome_from_java(1, None),
            Err(ImageRecognitionError::Unsupported("image_recognition"))
        );
        // 1 は lines があっても非対応のまま（成功にしない）。
        assert_eq!(
            outcome_from_java(1, lines(&["x"])),
            Err(ImageRecognitionError::Unsupported("image_recognition"))
        );
        for code in [2, 3, -1, i32::MAX] {
            assert_eq!(
                outcome_from_java(code, lines(&["x"])),
                Err(OCR_FAILED),
                "{code}"
            );
        }
    }

    /// 左右反転してから時計回りに回す、を `image` の EXIF の向きの適用（正）と 1〜8 で突き合わせる（鏡像の 2・4・5・7 を含む）。
    #[test]
    fn exif_transform_matches_reference_for_all_orientations() {
        let src = DynamicImage::ImageRgb8(RgbImage::from_fn(3, 2, |x, y| {
            image::Rgb([x as u8, y as u8, (x * 10 + y) as u8])
        }));
        for o in 1..=8u8 {
            let mut want = src.clone();
            want.apply_orientation(Orientation::from_exif(o).unwrap());
            let (degrees, mirror) = exif_transform(o);
            let flipped = if mirror { src.fliph() } else { src.clone() };
            let got = match degrees {
                0 => flipped,
                90 => flipped.rotate90(),
                180 => flipped.rotate180(),
                270 => flipped.rotate270(),
                d => panic!("{d}"),
            };
            assert_eq!(got.to_rgb8(), want.to_rgb8(), "orientation {o}");
            assert_eq!(mirror, matches!(o, 2 | 4 | 5 | 7), "orientation {o}");
        }
        assert_eq!(exif_transform(0), (0, false));
        assert_eq!(exif_transform(9), (0, false));
    }

    /// Orientation を持つ APP1（Exif、ビッグエンディアン、IFD0 に 1 項目）を SOI の直後へ差した JPEG。
    fn jpeg_with_orientation(o: Option<u16>) -> Vec<u8> {
        let mut jpeg = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::new(4, 2))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let Some(o) = o else {
            return jpeg;
        };
        let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
        tiff.extend_from_slice(&o.to_be_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&(app1.len() as u16 + 2).to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn exif_orientation_reads_header_or_defaults_to_upright() {
        for o in [2u16, 4, 5, 7, 6] {
            assert_eq!(exif_orientation(&jpeg_with_orientation(Some(o))), o as u8);
        }
        assert_eq!(exif_orientation(&jpeg_with_orientation(None)), 1);
        assert_eq!(exif_orientation(&png_with_size(10, 10).bytes), 1);
        assert_eq!(exif_orientation(b"not an image"), 1);
    }

    fn picked(bytes: Vec<u8>) -> Result<Option<PickedFile>, PhotoPickerError> {
        Ok(Some(PickedFile {
            name: "a".into(),
            bytes,
        }))
    }

    /// 公開入口の要求を立てて `on_picked` を通し、`start` が呼ばれたかと、届いた結果（未着は `None`）を返す。
    fn run_picked(
        result: Result<Option<PickedFile>, PhotoPickerError>,
        started: bool,
    ) -> (bool, Option<bridge::Outcome>) {
        let id = bridge::begin_public().unwrap();
        let mut called = false;
        on_picked(id, result, |rid, _| {
            assert_eq!(rid, id);
            called = true;
            started
        });
        let out = bridge::poll_public(id);
        bridge::discard_public(id);
        (called, out)
    }

    #[test]
    fn picked_cancel_and_picker_failures_skip_ocr() {
        let _g = lock();
        for cancel in [Ok(None), Err(PhotoPickerError::Cancelled("photo_picker"))] {
            assert_eq!(run_picked(cancel, true), (false, Some(Ok(None))));
        }
        for e in [
            PhotoPickerError::Unsupported("photo_picker"),
            PhotoPickerError::InvalidInput("photo_picker size"),
            PhotoPickerError::Internal("photo_picker busy"),
        ] {
            let want: ImageRecognitionError = e.into();
            assert_eq!(run_picked(Err(e), true), (false, Some(Err(want))));
        }
        let big = png_with_size(1, fandhe_device::photo_picker::MAX_PHOTO_SIDE + 1).bytes;
        let (called, out) = run_picked(picked(big), true);
        assert!(!called);
        assert!(matches!(
            out,
            Some(Err(ImageRecognitionError::InvalidInput(_)))
        ));
        bridge::reset();
    }

    /// 検査を通った画像は OCR へ積むだけで結果を置かない（Java の完了を待つ）。積めなければ失敗で置く。
    #[test]
    fn picked_photo_is_handed_to_ocr_without_waiting() {
        let _g = lock();
        let ok = || picked(png_with_size(10, 10).bytes);
        assert_eq!(run_picked(ok(), true), (true, None));
        assert_eq!(run_picked(ok(), false), (true, Some(Err(OCR_FAILED))));
        bridge::reset();
    }

    /// Java の結果は 1 回だけ届き、discard の後に届いた結果は捨てられて次の要求へ結びつかない。
    #[test]
    fn java_result_after_discard_is_dropped() {
        let _g = lock();
        let id = bridge::begin_public().unwrap();
        assert!(on_java_result(id, 0, lines(&["a"])));
        assert!(!on_java_result(id, 0, lines(&["b"])));
        assert_eq!(
            bridge::poll_public(id),
            Some(Ok(Some(vec!["a".to_string()])))
        );
        let id = bridge::begin_public().unwrap();
        assert!(bridge::discard_public(id));
        let next = bridge::begin_public().unwrap();
        assert!(!on_java_result(id, 0, lines(&["late"])));
        assert!(bridge::poll_public(next).is_none());
        assert!(bridge::discard_public(next));
        bridge::reset();
    }
}

//! Android の文字認識の OS に触れない部分（Issue #1697・#1699。設計は `docs/architecture/android-image-recognition.md` の 4 節）。
//! Java の `ImageRecognitionHelper` の結果コードを契約の結果へ写す [`outcome_from_java`] と、EXIF の向きを「左右反転」と
//! 「時計回りの回転角」に分ける [`exif_transform`]・[`exif_orientation`] を持つ。
//!
//! 結果コード・EXIF の向き（回転と鏡像反転）はこのファイルを正にし、Java へ引数で渡す（Java に同じ値を書かない。契約表 5）。
//! JNI・写真選択との配線は #1697 の実装で足す。それまではホストの試験からだけ使う。

use crate::contract::normalize_lines;
use crate::driver::bridge;
use crate::error::ImageRecognitionError;

/// Java の結果コード（`ImageRecognitionHelper` の `CODE_*` と同じ値。§4 の表）。2 と取り決めの外は失敗。
const CODE_OK: i32 = 0;
const CODE_UNSUPPORTED: i32 = 1;

/// Java の結果を契約の結果へ写す（§4 の表）。0 は `lines` が非 null のときだけ成功（0 行は「文字が無い」成功）。`lines` が null
/// （要素の null・読み取りの失敗を含む）の 0、1 以外は失敗で、0 行の成功へ畳まない（契約表 6）。
pub(crate) fn outcome_from_java(code: i32, lines: Option<Vec<String>>) -> bridge::Outcome {
    match (code, lines) {
        (CODE_OK, Some(lines)) => Ok(Some(normalize_lines(lines))),
        (CODE_UNSUPPORTED, _) => Err(ImageRecognitionError::Unsupported("image_recognition")),
        _ => Err(ImageRecognitionError::Internal("image_recognition ocr")),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tests::png_with_size;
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
}

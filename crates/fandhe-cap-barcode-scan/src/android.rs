//! Android のバーコード・QR 読み取り（Issue #1705。設計は `docs/architecture/android-barcode-scan.md` の 4〜7 節）。写真選択の受け取り
//! （[`present_picker`]）で選んだ画像を検査し、ML Kit Barcode Scanning を Java の `BarcodeScanHelper`（自前の直列のワーカー）へ積んで
//! 待たない。完了は `nativeOnBarcodeScanResult` で要求ごとに 1 回だけ届き、`driver::bridge` の slot へ置く（画面 effect・公開入口と共有）。
//!
//! 結果コードの値は Java の `CODE_*` と一致させる。復号の長辺の上限はこのファイルを正にし、Java へ引数で渡す（契約表 5）。
//! 写像（[`outcome_from_java`]）・受け取り（[`on_picked`]）は OS に触れない関数で、ホストで試験する。JNI に触れるのは
//! `target_os = "android"` の部分だけ。画像の内容・読んだ中身はログへ出さず、URL でも開かない。

use fandhe_cap_photo_picker::PhotoPickerError;
use fandhe_device::file_picker::PickedFile;
use fandhe_device::photo_picker::PickedPhoto;

use crate::contract::normalize_payloads;
use crate::driver::{bridge, check_picked};
use crate::error::BarcodeScanError;

/// Java の結果コード（`BarcodeScanHelper` の `CODE_*` と同じ値。§5 の表）。2 と取り決めの外は失敗。
const CODE_OK: i32 = 0;
const CODE_UNSUPPORTED: i32 = 1;

/// 読み取りの失敗（§5 の表の 2・取り決めの外・JNI 呼び出しの失敗）。
const READ_FAILED: BarcodeScanError = BarcodeScanError::Internal("barcode_scan read");

/// 復号の長辺の上限（§5）。文字認識の Android と同じ。Java は `inSampleSize` でこれ以下へ落としてから復号する。
#[cfg(target_os = "android")]
const MAX_SIDE: i32 = 4096;

/// Java の結果を契約の結果へ写す（§5 の表）。0 は `payloads` が非 null で null の要素が無いときだけ成功（0 件は「コードが無い」成功）。
/// 配列が null・null の要素を含む 0、1 以外は失敗で、残りだけの成功・0 件の成功へ畳まない（契約表 6）。
pub(crate) fn outcome_from_java(
    code: i32,
    payloads: Option<Vec<Option<String>>>,
) -> bridge::Outcome {
    match (code, payloads) {
        (CODE_OK, Some(payloads)) => payloads
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .map(|p| Some(normalize_payloads(p)))
            .ok_or(READ_FAILED),
        (CODE_UNSUPPORTED, _) => Err(BarcodeScanError::Unsupported("barcode_scan")),
        _ => Err(READ_FAILED),
    }
}

/// Java の結果を slot へ置く（`nativeOnBarcodeScanResult` の本体）。discard 後・旧 id・重複は id 照合で捨てて `false`。
pub(crate) fn on_java_result(
    request_id: u64,
    code: i32,
    payloads: Option<Vec<Option<String>>>,
) -> bool {
    bridge::deliver(request_id, outcome_from_java(code, payloads))
}

/// 写真選択の受け取りの本体（`present_android_photo_picker` の受け取りとして、Java の `fandhe-photo-pick` スレッドか UI スレッドで
/// 呼ばれる）。検査を済ませ、通った画像は `start` で読み取りを Java のワーカーへ積む（待たない。結果は後で [`on_java_result`] へ届く）。
/// キャンセル・写真選択の失敗（1:1）・検査の失敗と、`start` の同期的な失敗（JNI 呼び出しの失敗）はここで slot へ置く。画像のバイト列は `start` が Java へ複製した後に解放する。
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
            Err(READ_FAILED)
        }
        other => other.map(|_| None),
    };
    bridge::deliver(request_id, outcome);
}

/// 写真選択を出し、`request_id` の受け取りを登録する（`driver::present_picker` の Android 分）。`false` は提示依頼自体の同期的な失敗。
#[cfg(target_os = "android")]
pub(crate) fn present_picker(request_id: u64) -> bool {
    fandhe_cap_photo_picker::present_android_photo_picker(Box::new(move |result| {
        on_picked(request_id, result, start_scan);
    }))
}

/// `BarcodeScanHelper.scan(Context, long, byte[], int)`（static）を JNI で呼ぶ。Java はワーカーへ積んですぐ戻る。
/// `false` はメソッド未検出・例外送出等（例外は `with_activity_class` が片付ける）。署名は Java 側の定義と一致させる。
#[cfg(target_os = "android")]
fn start_scan(request_id: u64, photo: &PickedPhoto) -> bool {
    use fandhe_platform_android::{JniCallFailed, android_app, with_activity_class};
    use jni::objects::JValue;
    let Some(app) = android_app() else {
        return false;
    };
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.BarcodeScanHelper"),
        |env, activity, class| -> Result<(), JniCallFailed> {
            let bytes = env.byte_array_from_slice(&photo.bytes)?;
            env.call_static_method(
                class,
                jni::jni_str!("scan"),
                jni::jni_sig!((android.content.Context, long, byte[], int) -> ()),
                &[
                    JValue::Object(activity),
                    JValue::Long(request_id as jni::sys::jlong),
                    JValue::Object(&bytes),
                    JValue::Int(MAX_SIDE),
                ],
            )?;
            Ok(())
        },
    )
    .is_ok()
}

/// `payloads`（`String[]`）を読む。配列が null なら `None`、null の要素は `None` の要素のまま返す（判定は [`outcome_from_java`]）。
#[cfg(target_os = "android")]
fn read_payloads(
    env: &mut jni::Env,
    payloads: &jni::objects::JObjectArray,
) -> Result<Option<Vec<Option<String>>>, jni::errors::Error> {
    if payloads.is_null() {
        return Ok(None);
    }
    let n = payloads.len(env)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        // 要素ごとに local 参照を解放し、件数が多くても上限に当たらないようにする。
        out.push(
            env.with_local_frame(4, |env| -> Result<Option<String>, jni::errors::Error> {
                let obj = payloads.get_element(env, i)?;
                if obj.is_null() {
                    return Ok(None);
                }
                let s = env.cast_local::<jni::objects::JString>(obj)?;
                s.try_to_string(env).map(Some)
            })?,
        );
    }
    Ok(Some(out))
}

/// `BarcodeScanHelper.nativeOnBarcodeScanResult`（Java 側）から要求ごとに 1 回呼ばれる JNI エクスポート関数。中身を読み、
/// [`on_java_result`] で slot へ置いて再描画を要求する（入力のない egui が次フレームを描かず、画面が処理中のまま止まらないため）。
/// 中身を読めなかったときは失敗で置く。読んだ中身はログへ出さない。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`EnvUnowned::with_env` が JNI アタッチメントの安全な取り扱い（`catch_unwind` による
/// panic の遮断込み）を担う。`#[unsafe(no_mangle)]` は JNI 命名規約上の固定シンボル名で、既存の JNI エクスポートと同じ根拠。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_BarcodeScanHelper_nativeOnBarcodeScanResult<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    request_id: jni::sys::jlong,
    code: jni::sys::jint,
    payloads: jni::objects::JObjectArray<'caller>,
) {
    let read = unowned_env.with_env(|env| read_payloads(env, &payloads));
    let payloads = match read.into_outcome() {
        jni::Outcome::Ok(payloads) => payloads,
        _ => None,
    };
    on_java_result(request_id as u64, code, payloads);
    fandhe_runtime::request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tests::{lock, png_with_size};

    fn payloads(v: &[&str]) -> Option<Vec<Option<String>>> {
        Some(v.iter().map(|s| Some(s.to_string())).collect())
    }

    #[test]
    fn java_codes_map_to_contract() {
        // 中身は trim しない（契約表 8）。空文字列だけを normalize_payloads が除く。
        assert_eq!(
            outcome_from_java(0, payloads(&[" a ", "", "b"])),
            Ok(Some(vec![" a ".to_string(), "b".to_string()]))
        );
        // 0 件は「コードが無い」成功。
        assert_eq!(outcome_from_java(0, payloads(&[])), Ok(Some(vec![])));
        // 0 でも配列が null なら失敗。
        assert_eq!(outcome_from_java(0, None), Err(READ_FAILED));
        // null の要素は取り決めの外で、残りだけで成功にしない。
        assert_eq!(
            outcome_from_java(0, Some(vec![Some("a".into()), None])),
            Err(READ_FAILED)
        );
        for p in [None, payloads(&["x"])] {
            // 1 は中身があっても非対応のまま（成功にしない）。
            assert_eq!(
                outcome_from_java(1, p),
                Err(BarcodeScanError::Unsupported("barcode_scan"))
            );
        }
        for code in [2, 3, -1, i32::MAX] {
            assert_eq!(
                outcome_from_java(code, payloads(&["x"])),
                Err(READ_FAILED),
                "{code}"
            );
        }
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
    fn picked_cancel_and_picker_failures_skip_scan() {
        let _g = lock();
        for cancel in [Ok(None), Err(PhotoPickerError::Cancelled("photo_picker"))] {
            assert_eq!(run_picked(cancel, true), (false, Some(Ok(None))));
        }
        for e in [
            PhotoPickerError::Unsupported("photo_picker"),
            PhotoPickerError::InvalidInput("photo_picker size"),
            PhotoPickerError::Internal("photo_picker busy"),
        ] {
            let want: BarcodeScanError = e.into();
            assert_eq!(run_picked(Err(e), true), (false, Some(Err(want))));
        }
        let big = png_with_size(1, fandhe_device::photo_picker::MAX_PHOTO_SIDE + 1).bytes;
        let (called, out) = run_picked(picked(big), true);
        assert!(!called);
        assert!(matches!(out, Some(Err(BarcodeScanError::InvalidInput(_)))));
        bridge::reset();
    }

    /// 検査を通った画像は読み取りへ積むだけで結果を置かない（Java の完了を待つ）。積めなければ失敗で置く。
    #[test]
    fn picked_photo_is_handed_to_scan_without_waiting() {
        let _g = lock();
        let ok = || picked(png_with_size(10, 10).bytes);
        assert_eq!(run_picked(ok(), true), (true, None));
        assert_eq!(run_picked(ok(), false), (true, Some(Err(READ_FAILED))));
        bridge::reset();
    }

    /// Java の結果は 1 回だけ届き、discard の後に届いた結果は捨てられて次の要求へ結びつかない。
    #[test]
    fn java_result_after_discard_is_dropped() {
        let _g = lock();
        let id = bridge::begin_public().unwrap();
        assert!(on_java_result(id, 0, payloads(&["a"])));
        assert!(!on_java_result(id, 0, payloads(&["b"])));
        assert_eq!(
            bridge::poll_public(id),
            Some(Ok(Some(vec!["a".to_string()])))
        );
        let id = bridge::begin_public().unwrap();
        assert!(bridge::discard_public(id));
        let next = bridge::begin_public().unwrap();
        assert!(!on_java_result(id, 0, payloads(&["late"])));
        assert!(bridge::poll_public(next).is_none());
        assert!(bridge::discard_public(next));
        bridge::reset();
    }
}

//! Android 向け NFC タグ読み取り実装。`driver::platform_nfc` の Android 経路から
//! [`implementation`] が呼ばれ、Java 側 `NfcReadHelper`（`NfcAdapter.enableReaderMode`）を JNI で橋渡しする。
//! 契約の SSOT は `crate::contract`（写像表・`MAX_NDEF_BYTES`・`parse_ndef`）。
//!
//! 流れ: ワーカーが `crate::bridge::read_with` で `NfcReadHelper.start(Activity, long, int)`（static）を呼び、
//! Java が `nativeOnNfcReadResult(id, code, ndef)` で返した値を待つ。期限が切れたら
//! `NfcReadHelper.cancel(Activity, long)`（static）で reader mode を解除させる（期限の扱いは `crate::bridge`）。
//! バイト数の上限の SSOT は Rust の `MAX_NDEF_BYTES` で、Java へは要求ごとに渡し、JNI の受け口でもコピーの前に確かめる。
//!
//! 守る範囲: 1 プロセス内の要求順序・失敗を成功に畳まないこと・reader mode の解除・Activity 再生成時の
//! 保留中の要求の破棄（Java の `onDestroy` が `Interrupted` で確定し、[`reset_pending_tracking`] が待機中の
//! ワーカーを失敗で戻す）。守らない範囲: かざしたが届く前の離脱、2 枚同時にかざしたときの選択、
//! 他アプリ・OS が先にタグを処理した場合。タグの中身・UID・id・コードはログに出さない。
//!
//! no-op スタブは置かない: Java の native は Rust の `NfcReadHelper.start` を経た後でしか呼ばれず、
//! この crate を選ばないアプリではその経路に到達しない（scanner-devices と同じ）。

use std::time::Duration;

use crate::bridge::{CODE_TOO_LARGE, Outcome, SLOT, read_with};

/// Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から（`driver::reset_pending_tracking` 経由で）呼ぶ。保留中の要求を捨て、
/// 待機中のワーカーを失敗で戻し、旧要求の遅延完了を id 不一致で無視させる。
#[cfg(target_os = "android")]
pub(crate) fn reset_pending_tracking() {
    SLOT.reset();
}

/// Android の `NfcReader` 実装。
#[cfg(target_os = "android")]
struct AndroidNfcReader;

#[cfg(target_os = "android")]
impl crate::contract::NfcReader for AndroidNfcReader {
    fn read_one(&self, remaining: Duration) -> Outcome {
        let max_bytes = crate::contract::MAX_NDEF_BYTES.min(i32::MAX as usize) as i32;
        read_with(
            &SLOT,
            remaining,
            |id| call_start(id, max_bytes),
            call_cancel,
        )
    }
}

/// Android の実装を返す。`driver::platform_nfc` は android の cfg 内でだけ呼ぶ。
#[cfg(target_os = "android")]
pub(crate) fn implementation() -> std::sync::Arc<dyn crate::contract::NfcReader> {
    std::sync::Arc::new(AndroidNfcReader)
}

/// `NfcReadHelper.start(Activity, long, int)`（static）を JNI で呼ぶ。`false` は呼び出し失敗。
/// Helper が無い（生成前・破棄後）場合は Java 側が結果を FAILED で確定する（結果が来ないまま待たせない）。
/// クラスは Activity の class loader で解決する（`fandhe_platform_android::with_activity_class`）。
#[cfg(target_os = "android")]
fn call_start(id: u64, max_bytes: i32) -> bool {
    use fandhe_platform_android::{JniCallFailed, android_app, with_activity_class};
    let Some(app) = android_app() else {
        return false;
    };
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.NfcReadHelper"),
        |env, activity, class| -> Result<(), JniCallFailed> {
            env.call_static_method(
                class,
                jni::jni_str!("start"),
                jni::jni_sig!((android.app.Activity, long, int) -> ()),
                &[
                    jni::objects::JValue::Object(activity),
                    jni::objects::JValue::Long(id as jni::sys::jlong),
                    jni::objects::JValue::Int(max_bytes),
                ],
            )?;
            Ok(())
        },
    )
    .is_ok()
}

/// `NfcReadHelper.cancel(Activity, long)`（static）を JNI で呼ぶ。`false` は呼び出し失敗。
#[cfg(target_os = "android")]
fn call_cancel(id: u64) -> bool {
    use fandhe_platform_android::{JniCallFailed, android_app, with_activity_class};
    let Some(app) = android_app() else {
        return false;
    };
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.NfcReadHelper"),
        |env, activity, class| -> Result<(), JniCallFailed> {
            env.call_static_method(
                class,
                jni::jni_str!("cancel"),
                jni::jni_sig!((android.app.Activity, long) -> ()),
                &[
                    jni::objects::JValue::Object(activity),
                    jni::objects::JValue::Long(id as jni::sys::jlong),
                ],
            )?;
            Ok(())
        },
    )
    .is_ok()
}

/// `NfcReadHelper.nativeOnNfcReadResult`（Java 側）から呼ばれる JNI エクスポート。
/// 旧要求の遅延到着は `deliver` が id 不一致で捨てる。NDEF は長さを `MAX_NDEF_BYTES` で検査してから
/// コピーし、超過は `CODE_TOO_LARGE` に差し替える。値はログへ出さない。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`#[no_mangle]` は JNI 命名規約上の固定
/// シンボル名で、本クラスは cdylib として 1 つの Android 実行単位にのみリンクされる
/// ため他シンボルと衝突しない（既存の JNI エクスポートと同じ根拠）。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_NfcReadHelper_nativeOnNfcReadResult<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    request_id: jni::sys::jlong,
    code: jni::sys::jint,
    ndef: jni::objects::JByteArray<'caller>,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let mut code = code;
        let bytes = if ndef.is_null() {
            None
        } else if ndef.len(env)? > crate::contract::MAX_NDEF_BYTES {
            code = CODE_TOO_LARGE;
            None
        } else {
            Some(env.convert_byte_array(&ndef)?)
        };
        SLOT.deliver(request_id as u64, (code, bytes));
        Ok(())
    });
    // JVM 境界を越えて panic させない（`with_env` が `catch_unwind` 済み）。
    let _ = outcome.into_outcome();
}

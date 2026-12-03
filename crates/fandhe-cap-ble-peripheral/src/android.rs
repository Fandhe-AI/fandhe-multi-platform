//! Android 向け BLE 周辺機器役の実装（Issue #1123、親 #164 の b-android。骨格は #1122）。
//! 本 crate の `driver` の Android 経路から [`AndroidPeripheral`]
//! （`crate::contract::BlePeripheral` 実装）が使われる。契約と守る範囲は
//! `crate::contract` のモジュール doc が SSOT。
//!
//! # 役割分担
//!
//! アドバタイズ・GATT サーバー・許可・`onStop` 中断・Bluetooth の state 監視は Java 側
//! `BlePeripheralHelper`（`HandlerThread` 1 本の直列キュー）が行う。本モジュールは JNI 越しの
//! 橋渡しと、事象の世代照合（`SessionSlot`）、コードの写像（`fandhe_device` の純関数）だけを担う。
//!
//! # token と Activity の破棄
//!
//! Java とのやりとりに使う token は、`SessionSlot` が振る開始の番号（プロセス内で使い回さない）。
//! ホストの破棄ではプロセスごと終わり、番号も未解放の資源も次へ引き継がない
//! （`docs/architecture/android-process-lifecycle.md`）。
//!
//! # JNI 署名（Java 側と 2 か所で一致させる。native 宣言は Rust の要求を経ないと呼ばれないので no-op スタブは置かない）
//!
//! - `int BlePeripheralHelper.start(Activity, long token, String, String, String)`（0 = 受理）
//! - `int BlePeripheralHelper.stop(Activity, long token)`（token 0 は誰のでも。0 = 停止・1 = 動いていなかった・2 = 解放失敗・3 = 依頼だけ）
//! - `BlePeripheralHelper.nativeOnBlePeripheralEvent(long token, int code)`
//! - `BlePeripheralHelper.nativeOnBlePeripheralStartFailure(long token, int errorCode)`
//!
//! 中心役のアドレス・名前・読み取りの中身・OS のエラーコードはログへ出さない（security.md A09）。

use std::sync::Arc;

use crate::contract::BlePeripheral;
#[cfg(target_os = "android")]
use crate::contract::{
    CHARACTERISTIC_UUID, OnEvent, PeripheralEvent, READ_VALUE, SERVICE_UUID, StopOutcome,
    end_reason_from_android_advertise_error, event_from_apple_code, stop_outcome_from_apple,
};
#[cfg(target_os = "android")]
use crate::error::BlePeripheralError;

use crate::SessionSlot;

/// 開始の番号（token）と、現在の公開の通知先（プロセスに 1 つ）。
static SESSION: SessionSlot = SessionSlot::new();

/// 通知先を捨てる（登録表（`fandhe_runtime::teardown`）の `on_android_recreate` から呼ばれる）。
/// `android_main` はプロセスに 1 回なので、呼ばれるのは何も始まっていないときだけ。
pub fn reset_pending_tracking() {
    SESSION.clear();
}

/// Android の `BlePeripheral` 実装。
pub(crate) fn implementation() -> Arc<dyn BlePeripheral> {
    #[cfg(target_os = "android")]
    return Arc::new(AndroidPeripheral);
    #[cfg(not(target_os = "android"))]
    return Arc::new(crate::contract::UnsupportedBlePeripheral);
}

/// 状態は Java 側と [`SESSION`] だけにあり、ここには持たない。
#[cfg(target_os = "android")]
struct AndroidPeripheral;

#[cfg(target_os = "android")]
impl AndroidPeripheral {
    /// `BlePeripheralHelper` の static メソッドへ `f` を実行する共通処理。`android_app()` が `None` なら `Unsupported`、
    /// JNI 失敗は `Internal`（Java 例外は clear し文言は読まない）。`unsafe` は共通層
    /// `fandhe_platform_android::with_activity_class` に閉じている。
    fn with_helper<T>(
        f: impl FnOnce(
            &mut jni::Env,
            &jni::objects::JObject,
            &jni::objects::JClass,
        ) -> Result<T, fandhe_platform_android::JniCallFailed>,
    ) -> Result<T, BlePeripheralError> {
        let Some(app) = fandhe_platform_android::android_app() else {
            return Err(BlePeripheralError::Unsupported);
        };
        fandhe_platform_android::with_activity_class(
            &app,
            jni::jni_str!("com.fandhe.platform.BlePeripheralHelper"),
            |env, activity, class| {
                let result = f(env, activity, class);
                if result.is_err() && env.exception_check() {
                    // 例外は自動クリアされない（jni 0.22）。後続 JNI に影響させない。
                    env.exception_clear();
                }
                result
            },
        )
        .map_err(|_| BlePeripheralError::Internal("ble_peripheral"))
    }

    fn call_start(token: u64) -> Result<i32, BlePeripheralError> {
        Self::with_helper(|env, activity, class| {
            let service = env.new_string(SERVICE_UUID)?;
            let characteristic = env.new_string(CHARACTERISTIC_UUID)?;
            let value = env.new_string(READ_VALUE)?;
            let ret = env.call_static_method(
                class,
                jni::jni_str!("start"),
                jni::jni_sig!((android.app.Activity, long, java.lang.String, java.lang.String, java.lang.String) -> int),
                &[
                    jni::objects::JValue::Object(activity),
                    jni::objects::JValue::Long(token as jni::sys::jlong),
                    jni::objects::JValue::Object(&service),
                    jni::objects::JValue::Object(&characteristic),
                    jni::objects::JValue::Object(&value),
                ],
            )?;
            Ok(ret.i()?)
        })
    }

    /// `token` の公開（0 なら誰のでも）を止める。
    fn call_stop(token: u64) -> Result<StopOutcome, BlePeripheralError> {
        let code = Self::with_helper(|env, activity, class| {
            let ret = env.call_static_method(
                class,
                jni::jni_str!("stop"),
                jni::jni_sig!((android.app.Activity, long) -> int),
                &[
                    jni::objects::JValue::Object(activity),
                    jni::objects::JValue::Long(token as jni::sys::jlong),
                ],
            )?;
            Ok(ret.i()?)
        });
        match code {
            Ok(code) => stop_outcome_from_apple(code),
            Err(BlePeripheralError::Unsupported) => Ok(StopOutcome::NotRunning),
            Err(_) => Err(BlePeripheralError::Internal("ble_peripheral stop")),
        }
    }
}

#[cfg(target_os = "android")]
impl BlePeripheral for AndroidPeripheral {
    fn start(&self, on_event: OnEvent) -> Result<u64, BlePeripheralError> {
        SESSION.start(on_event, |token| match Self::call_start(token) {
            Ok(0) => Ok(()),
            // Activity が無いときは `Unsupported` をそのまま返す。
            Err(e @ BlePeripheralError::Unsupported) => Err(e),
            Ok(_) | Err(_) => Err(BlePeripheralError::Internal("ble_peripheral start")),
        })
    }

    fn stop_if(&self, number: u64) -> Result<StopOutcome, BlePeripheralError> {
        SESSION.stop(Some(number), Self::call_stop)
    }

    fn stop(&self) -> Result<StopOutcome, BlePeripheralError> {
        SESSION.stop(None, Self::call_stop)
    }
}

/// `BlePeripheralHelper.nativeOnBlePeripheralEvent`（Java 側）から呼ばれる JNI エクスポート関数。
/// コードの写像は `crate::contract::event_from_apple_code`。次フレームを起こす
/// （契約表 4 節）。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない（プリミティブ引数だけで panic しない）。`#[no_mangle]` は
/// JNI 命名規約上の固定シンボル名であり、本クレートは cdylib として 1 つの Android 実行単位にのみ
/// リンクされるため他シンボルと衝突しない（`nativeOnLocalPeerFinished` と同じ根拠）。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_BlePeripheralHelper_nativeOnBlePeripheralEvent(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
    token: jni::sys::jlong,
    code: jni::sys::jint,
) {
    SESSION.deliver(token as u64, event_from_apple_code(code));
    fandhe_runtime::request_repaint();
}

/// `BlePeripheralHelper.nativeOnBlePeripheralStartFailure`（Java 側）から呼ばれる JNI エクスポート関数。
/// `AdvertiseCallback.onStartFailure` の errorCode を
/// `crate::contract::end_reason_from_android_advertise_error` で写す。
///
/// # Safety
/// [`Java_com_fandhe_platform_BlePeripheralHelper_nativeOnBlePeripheralEvent`] と同一の根拠。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_BlePeripheralHelper_nativeOnBlePeripheralStartFailure(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
    token: jni::sys::jlong,
    error_code: jni::sys::jint,
) {
    SESSION.deliver(
        token as u64,
        PeripheralEvent::Ended(end_reason_from_android_advertise_error(error_code)),
    );
    fandhe_runtime::request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::PeripheralEvent;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn reset_drops_stale_notifications() {
        // 同じ static を使うテストはこの 1 本だけ。
        let hits = Arc::new(AtomicUsize::new(0));
        let start = |add| {
            let h = Arc::clone(&hits);
            let on_event = Arc::new(move |_| {
                h.fetch_add(add, Ordering::SeqCst);
            });
            SESSION.start(on_event, |_| Ok::<(), ()>(())).unwrap()
        };
        let token = start(1);
        SESSION.deliver(token, PeripheralEvent::Read);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 通知先を捨てた後は旧 token の通知が届かない。
        reset_pending_tracking();
        SESSION.deliver(token, PeripheralEvent::Read);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 新しい token は旧 token と衝突せず、旧 token の通知は新しい通知先へ届かない。
        let fresh = start(10);
        assert_ne!(fresh, token);
        SESSION.deliver(token, PeripheralEvent::Read);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        SESSION.deliver(fresh, PeripheralEvent::Read);
        assert_eq!(hits.load(Ordering::SeqCst), 11);
        reset_pending_tracking();
    }
}

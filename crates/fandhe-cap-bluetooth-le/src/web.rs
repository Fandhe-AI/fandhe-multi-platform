//! bluetooth-le の Web 経路（Web Bluetooth の `navigator.bluetooth.requestDevice()`。旧 #1063、#1511 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`start`]）を使う。
//! - 公開入口: `driver::begin_bluetooth_le` が [`begin_public`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `ble_scan_effect`（DOM 出力の画面）が [`mark_dispatched`] と [`start`] を呼び、
//!   結果を画面へ返す
//!
//! 契約（入口・開始の失敗・結果の写像・busy・discard）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # ブラウザ側の制約
//!
//! - `requestDevice()` は transient activation を要するため、ボタン押下から続く同期区間で呼ぶ（前に `await` を挟まない）
//! - secure context・Chrome 系のみ。`navigator.bluetooth` / `requestDevice` の実在は `Reflect` で境界で確かめる（security.md A03）
//! - `Bluetooth` 系の web-sys の型は `--cfg=web_sys_unstable_apis` が要るため、`Reflect` / `Function` だけで呼ぶ
//! - `requestDevice()` は `AbortSignal` を受けず、ページから選択ダイアログを閉じられない。期限は張らない
//!   （[`SCAN_DURATION_MS`](crate::contract::SCAN_DURATION_MS) は Web に当てはまらない）
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、キャンセル・失敗を成功へ畳まないこと、
//! Promise の確定まで次の開始を断ること。守らない: Chrome 系以外、RSSI、複数台の選択、複数タブの同時操作、
//! Bluetooth オフと権限拒否の区別（例外名を確かめていないため `Internal`）。
//!
//! 機器の id・名前・例外の `message` は `console` 出力・送信・永続化をしない（security.md A09）。

use crate::contract::{BleDevice, normalize_scan};
use crate::error::BluetoothLeError;

/// 要求の組み立て・同期例外・Promise でない戻り値（公開入口。画面は「呼び出しに失敗」の案内）。
pub(crate) const START_FAILED: BluetoothLeError = BluetoothLeError::Internal("bluetooth_le start");
/// `NotFoundError` 以外の reject（公開入口は `SecurityError` を含めすべてこれ）。
pub(crate) const FAILED: BluetoothLeError = BluetoothLeError::Internal("bluetooth_le failed");
/// 選ばれた機器の `id` が文字列で取れない。
pub(crate) const ID_MISSING: BluetoothLeError = BluetoothLeError::Internal("bluetooth_le id");
/// 画面だけが見分ける `SecurityError`（移す前の「ボタン操作・https が必要」の案内を保つ）。公開入口へは
/// [`for_public`] が [`FAILED`] に畳むため、`poll_bluetooth_le` からは返らない。
pub(crate) const SECURITY_FAILED: BluetoothLeError =
    BluetoothLeError::Internal("bluetooth_le security");
/// 選択ダイアログを閉じた（`NotFoundError`）。
const CANCELLED: BluetoothLeError = BluetoothLeError::Cancelled("bluetooth_le");

/// 例外の `name` を結果へ写す（画面用）。`NotFoundError` だけが `Cancelled`（アダプタの有無は呼び出し側が
/// `getAvailability()` で確かめて `Unsupported` へ直す）。`message` は受け取らない。
pub(crate) fn error_from_name(name: Option<&str>) -> BluetoothLeError {
    match name {
        Some("NotFoundError") => CANCELLED,
        Some("SecurityError") => SECURITY_FAILED,
        _ => FAILED,
    }
}

/// 画面用の失敗を公開入口の契約へ寄せる（`SecurityError` を区別しない。`Disabled`・`PermissionDenied` も作らない）。
pub(crate) fn for_public(
    result: Result<Vec<BleDevice>, BluetoothLeError>,
) -> Result<Vec<BleDevice>, BluetoothLeError> {
    result.map_err(|e| if e == SECURITY_FAILED { FAILED } else { e })
}

/// resolve 値（`BluetoothDevice`）の写像。`id` は文字列のときだけ `Some`（取れなければ偽の id で成功にせず [`ID_MISSING`]）。
/// 選ばれた 1 台を [`normalize_scan`] に通し、RSSI は常に `None`。名前は入力どおり（trim しない）。
pub(crate) fn outcome_from_device(
    id: Option<String>,
    name: Option<String>,
) -> Result<Vec<BleDevice>, BluetoothLeError> {
    let id = id.ok_or(ID_MISSING)?;
    Ok(normalize_scan([BleDevice {
        id,
        name,
        rssi_dbm: None,
    }]))
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_public, mark_dispatched, register_release, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Function, Object, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    use super::{CANCELLED, START_FAILED, error_from_name, for_public, outcome_from_device};
    use crate::contract::BleDevice;
    use crate::driver::bridge;
    use crate::error::BluetoothLeError;

    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "bluetooth-le";

    thread_local! {
        /// DOM 出力の画面のマウントごとの発送済み世代。`mark_scanning` はマイクロタスクへ退避されるため、その前の再描画
        /// （連打）でも同じ要求を観測する。同じ世代を二重に発送しない（2 回目の busy が本物の結果を上書きする）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    }

    /// マウント破棄時に発送済みの記録だけを解放する。進行中の要求は取り消さない（契約。ページから閉じられない）。
    fn release_mount(mount_id: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(RELEASE_KEY, release_mount);
    }

    /// 画面の `(mount_id, generation)` を発送済みにする。既に同じ世代を発送していれば `false`（何もしない）。
    pub(crate) fn mark_dispatched(mount_id: u64, generation: u64) -> bool {
        DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation)) != Some(generation)
    }

    fn get(target: &JsValue, name: &str) -> Option<JsValue> {
        Reflect::get(target, &JsValue::from_str(name))
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
    }

    fn error_name(err: &JsValue) -> Option<String> {
        get(err, "name").and_then(|v| v.as_string())
    }

    /// `NotFoundError` 時だけ、アダプタが無い（`getAvailability()` が `false`）かを確かめる。
    /// 確認できない・未実装は利用者のキャンセル扱い。選択要求より後に呼ぶので transient activation に影響しない。
    async fn adapter_missing(bluetooth: &JsValue) -> bool {
        let Some(f) = get(bluetooth, "getAvailability").and_then(|v| v.dyn_into::<Function>().ok())
        else {
            return false;
        };
        let Ok(promise) = f.call0(bluetooth).and_then(|p| p.dyn_into::<Promise>()) else {
            return false;
        };
        matches!(JsFuture::from(promise).await, Ok(v) if v.as_bool() == Some(false))
    }

    /// `navigator.bluetooth.requestDevice({ acceptAllDevices: true })` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ
    /// （`spawn_local` の中から）。呼ぶ前の失敗は `Err` で返し、`on_done` は呼ばない: 非対応・secure context の外は
    /// `Unsupported`、要求の組み立て・Promise でない戻り値は [`START_FAILED`]、同期例外は [`error_from_name`]（画面の表）。
    pub(crate) fn start(
        on_done: impl FnOnce(Result<Vec<BleDevice>, BluetoothLeError>) + 'static,
    ) -> Result<(), BluetoothLeError> {
        let unsupported = BluetoothLeError::Unsupported("bluetooth_le");
        let window = web_sys::window().ok_or(unsupported)?;
        let navigator: JsValue = window.navigator().into();
        let bluetooth = get(&navigator, "bluetooth");
        let request_device = bluetooth
            .as_ref()
            .and_then(|b| get(b, "requestDevice"))
            .and_then(|f| f.dyn_into::<Function>().ok());
        let (Some(bluetooth), Some(request_device), true) =
            (bluetooth, request_device, window.is_secure_context())
        else {
            return Err(unsupported);
        };
        let options = Object::new();
        Reflect::set(
            &options,
            &JsValue::from_str("acceptAllDevices"),
            &JsValue::TRUE,
        )
        .map_err(|_| START_FAILED)?;
        // 押下の同期チェーン内での呼び出し（transient activation の要件）。ここより前に await しない。
        let promise = request_device
            .call1(&bluetooth, &options)
            .map_err(|e| error_from_name(error_name(&e).as_deref()))?
            .dyn_into::<Promise>()
            .map_err(|_| START_FAILED)?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match JsFuture::from(promise).await {
                Ok(device) => outcome_from_device(
                    get(&device, "id").and_then(|v| v.as_string()),
                    get(&device, "name").and_then(|v| v.as_string()),
                ),
                Err(e) => match error_from_name(error_name(&e).as_deref()) {
                    CANCELLED if adapter_missing(&bluetooth).await => {
                        Err(BluetoothLeError::Unsupported("bluetooth_le"))
                    }
                    e => Err(e),
                },
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の呼び出し（`driver::begin_bluetooth_le` から）。開始の失敗は `Unsupported` 以外を [`START_FAILED`] に寄せる。
    /// 結果は id で照合して slot へ置き（discard 済みなら置かずに slot を空ける。[`bridge::settle_public`]）、
    /// `#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす（捨てた要求の確定でも起こすので、
    /// busy だった begin が次フレームで通る）。
    pub(crate) fn begin_public(request_id: u64) -> Result<(), BluetoothLeError> {
        start(move |result| {
            bridge::settle_public(request_id, for_public(result));
            fandhe_runtime::request_repaint();
        })
        .map_err(|e| match e {
            BluetoothLeError::Unsupported(_) => e,
            _ => START_FAILED,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_maps_per_contract() {
        // id が取れなければ偽の id で成功にしない。
        assert_eq!(outcome_from_device(None, Some("n".into())), Err(ID_MISSING));
        assert_eq!(
            outcome_from_device(Some("x1".into()), Some(" n ".into())),
            Ok(vec![BleDevice {
                id: "x1".into(),
                name: Some(" n ".into()),
                rssi_dbm: None,
            }])
        );
        assert_eq!(
            outcome_from_device(Some("x2".into()), None),
            Ok(vec![BleDevice {
                id: "x2".into(),
                name: None,
                rssi_dbm: None,
            }])
        );
    }

    #[test]
    fn rejects_map_and_public_hides_security() {
        assert_eq!(error_from_name(Some("NotFoundError")), CANCELLED);
        assert_eq!(error_from_name(Some("SecurityError")), SECURITY_FAILED);
        for n in [Some("SecurityError"), Some("NetworkError"), Some("X"), None] {
            let e = error_from_name(n);
            assert!(matches!(e, BluetoothLeError::Internal(_)));
            assert_eq!(for_public(Err(e)), Err(FAILED));
        }
        for e in [
            CANCELLED,
            BluetoothLeError::Unsupported("bluetooth_le"),
            START_FAILED,
            ID_MISSING,
        ] {
            assert_eq!(for_public(Err(e)), Err(e));
        }
    }
}

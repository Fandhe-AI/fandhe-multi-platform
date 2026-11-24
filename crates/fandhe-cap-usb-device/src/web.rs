//! usb-device の Web 経路（WebUSB の `navigator.usb.requestDevice()`・WebHID の `navigator.hid.requestDevice()`。
//! 旧 #508、#1511 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`start`]）を使う。
//! - 公開入口: `driver::begin_usb_device` が [`begin_public`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `usb_device_show_effect`（DOM 出力の画面）が [`mark_dispatched`] と [`start`] を呼び、
//!   結果を画面へ返す
//!
//! 契約（入口・開始の失敗・結果の写像・busy・discard）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # ブラウザ側の制約
//!
//! - `requestDevice()` は transient activation を要するため、ボタン押下から続く同期区間で呼ぶ（前に `await` を挟まない）
//! - secure context・Chromium 系のみ。`navigator.usb` / `navigator.hid` と `requestDevice` の実在は `Reflect` で境界で確かめる
//!   （security.md A03）。Permissions Policy の `usb` / `hid` で禁止された場合は `SecurityError`（失敗）
//! - web-sys の unstable API を避け、`Reflect` / `Function` / `Promise` だけで呼ぶ
//! - `requestDevice()` は `AbortSignal` を受けず、ページから選択ダイアログを閉じられない。期限は張らない
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、キャンセル・失敗を成功へ畳まないこと、
//! Promise の確定まで次の開始を断ること。守らない: Chromium 系以外、抜き差しへの追従、複数タブの同時操作、
//! 保護クラスの扱い（Chrome 任せ）。
//!
//! 読むのは `vendorId`・`productId`・`productName` だけ（`serialNumber` などの識別子は読まない。`getDevices()` で許可済みの
//! 機器を黙って列挙せず、機器は open しない）。製品名・例外の `message` は `console` 出力・送信・永続化をしない（security.md A09）。

use crate::contract::{UsbDeviceEntry, normalize};
use crate::error::UsbDeviceError;

/// 例外の `name` を結果へ写す。`NotFoundError`（ダイアログを閉じた）だけが `Cancelled`。`message` は受け取らない。
pub(crate) fn error_from_name(name: Option<&str>) -> UsbDeviceError {
    match name {
        Some("NotFoundError") => UsbDeviceError::Cancelled,
        _ => UsbDeviceError::Internal,
    }
}

/// JS の数値を u16 の ID へ。有限の整数かつ 0..=0xFFFF のときだけ `Some`（変換より前に範囲を検証する）。
pub(crate) fn id_from_js(v: Option<f64>) -> Option<u16> {
    let v = v?;
    (v.is_finite() && v.fract() == 0.0 && (0.0..=65535.0).contains(&v)).then_some(v as u16)
}

/// ブラウザが返した機器 1 台の `(vendorId, productId, productName)`（型を確かめた後の値。取れなければ `None`）。
pub(crate) type RawDevice = (Option<f64>, Option<f64>, Option<String>);

/// 選ばれた機器（vendorId・productId・productName）の写像。`None` は WebHID の resolve 値が配列でない（`Internal`）。
/// 空は `Cancelled`（WebHID でダイアログを閉じた。0 件の成功にしない）、ID が 1 件でも不正なら `Internal`
/// （偽の ID で成功にしない）。それ以外は [`normalize`] に通して返す。
pub(crate) fn outcome_from_picked(
    raw: Option<Vec<RawDevice>>,
) -> Result<Vec<UsbDeviceEntry>, UsbDeviceError> {
    let raw = raw.ok_or(UsbDeviceError::Internal)?;
    if raw.is_empty() {
        return Err(UsbDeviceError::Cancelled);
    }
    let entries = raw
        .into_iter()
        .map(|(v, p, name)| {
            Some(UsbDeviceEntry {
                vendor_id: id_from_js(v)?,
                product_id: id_from_js(p)?,
                name,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(UsbDeviceError::Internal)?;
    Ok(normalize(entries))
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_public, mark_dispatched, register_release, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    use super::{RawDevice, error_from_name, outcome_from_picked};
    use crate::contract::{UsbDeviceEntry, UsbPickApi};
    use crate::driver::bridge;
    use crate::error::UsbDeviceError;

    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "usb-device";

    thread_local! {
        /// DOM 出力の画面のマウントごとの発送済み世代。`mark_reading` はマイクロタスクへ退避されるため、その前の再描画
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

    /// `vendorId` / `productId` / `productName` だけを読む（`serialNumber` などは読まない）。
    fn read_device(d: &JsValue) -> RawDevice {
        (
            get(d, "vendorId").and_then(|v| v.as_f64()),
            get(d, "productId").and_then(|v| v.as_f64()),
            get(d, "productName").and_then(|v| v.as_string()),
        )
    }

    /// `navigator.usb|hid.requestDevice({ filters: [] })` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ
    /// （`spawn_local` の中から）。呼ぶ前の失敗は `Err` で返し、`on_done` は呼ばない: 非対応・secure context の外は
    /// `Unsupported`、要求の組み立て・Promise でない戻り値は `Internal`、同期例外は [`error_from_name`]（画面の表）。
    pub(crate) fn start(
        api: UsbPickApi,
        on_done: impl FnOnce(Result<Vec<UsbDeviceEntry>, UsbDeviceError>) + 'static,
    ) -> Result<(), UsbDeviceError> {
        let window = web_sys::window().ok_or(UsbDeviceError::Unsupported)?;
        let navigator: JsValue = window.navigator().into();
        let target = get(
            &navigator,
            match api {
                UsbPickApi::WebUsb => "usb",
                UsbPickApi::WebHid => "hid",
            },
        );
        let request_device = target
            .as_ref()
            .and_then(|t| get(t, "requestDevice"))
            .and_then(|f| f.dyn_into::<Function>().ok());
        let (Some(target), Some(request_device), true) =
            (target, request_device, window.is_secure_context())
        else {
            return Err(UsbDeviceError::Unsupported);
        };
        let options = Object::new();
        Reflect::set(&options, &JsValue::from_str("filters"), &Array::new())
            .map_err(|_| UsbDeviceError::Internal)?;
        // 押下の同期チェーン内での呼び出し（transient activation の要件）。ここより前に await しない。
        let promise = request_device
            .call1(&target, &options)
            .map_err(|e| error_from_name(error_name(&e).as_deref()))?
            .dyn_into::<Promise>()
            .map_err(|_| UsbDeviceError::Internal)?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match JsFuture::from(promise).await {
                // WebHID は配列、WebUSB は単一の USBDevice。
                Ok(v) => outcome_from_picked(match api {
                    UsbPickApi::WebHid => Array::is_array(&v).then(|| {
                        v.unchecked_into::<Array>()
                            .iter()
                            .map(|d| read_device(&d))
                            .collect()
                    }),
                    UsbPickApi::WebUsb => Some(vec![read_device(&v)]),
                }),
                Err(e) => Err(error_from_name(error_name(&e).as_deref())),
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の呼び出し（`driver::begin_usb_device` から）。開始の失敗は `Unsupported` 以外を `Internal` に寄せる
    /// （同期例外の `NotFoundError` も開始の失敗）。結果は id で照合して slot へ置き（discard 済みなら置かずに slot を空ける。
    /// [`bridge::settle_public`]）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす（捨てた要求の
    /// 確定でも起こすので、busy だった begin が次フレームで通る）。
    pub(crate) fn begin_public(api: UsbPickApi, request_id: u64) -> Result<(), UsbDeviceError> {
        start(api, move |result| {
            bridge::settle_public(request_id, result);
            fandhe_runtime::request_repaint();
        })
        .map_err(|e| match e {
            UsbDeviceError::Unsupported => e,
            _ => UsbDeviceError::Internal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_mapping() {
        assert_eq!(
            error_from_name(Some("NotFoundError")),
            UsbDeviceError::Cancelled
        );
        for n in [Some("SecurityError"), Some("X"), None] {
            assert_eq!(error_from_name(n), UsbDeviceError::Internal);
        }
    }

    #[test]
    fn id_range_checked() {
        assert_eq!(id_from_js(Some(0.0)), Some(0));
        assert_eq!(id_from_js(Some(65535.0)), Some(65535));
        for v in [Some(-1.0), Some(65536.0), Some(1.5), Some(f64::NAN), None] {
            assert_eq!(id_from_js(v), None);
        }
    }

    #[test]
    fn picked_maps_per_contract() {
        let ok = |n: &str| (Some(1.0), Some(2.0), Some(n.to_string()));
        // 配列でない resolve 値・空（閉じた）・不正な ID はどれも成功にしない。
        assert_eq!(outcome_from_picked(None), Err(UsbDeviceError::Internal));
        assert_eq!(
            outcome_from_picked(Some(vec![])),
            Err(UsbDeviceError::Cancelled)
        );
        assert_eq!(
            outcome_from_picked(Some(vec![ok("a"), (Some(70000.0), Some(1.0), None)])),
            Err(UsbDeviceError::Internal)
        );
        assert_eq!(
            outcome_from_picked(Some(vec![(Some(1.0), None, None)])),
            Err(UsbDeviceError::Internal)
        );
        let v = outcome_from_picked(Some(vec![
            ok("a\u{0}b "),
            ok("a\u{0}b "),
            (Some(1.0), Some(2.0), Some(String::new())),
        ]))
        .unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!((v[0].vendor_id, v[0].product_id), (1, 2));
        assert_eq!(v[2].name, None);
        assert!(!v[0].name.as_deref().unwrap().contains('\u{0}'));
        assert_eq!(
            outcome_from_picked(Some(vec![ok("x"); 65])).unwrap().len(),
            64
        );
    }
}

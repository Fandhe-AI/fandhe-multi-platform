//! device-info の Web 経路（`navigator.userAgentData`・`userAgent`・`deviceMemory`。旧 #1307、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ読み取り（`browser::start`）を使う。
//! - 公開入口: `driver::begin_device_info` が [`begin_read`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `device_info_show_effect`（DOM 出力の画面）が `start` を呼び、結果を画面へ返す
//!
//! 契約（写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # 読み取り方
//!
//! - OS 名: `navigator.userAgentData.platform`。無ければ `navigator.userAgent` から固定の OS 名（macOS / iOS 等）だけを
//!   判定する。UA の部分文字列は返さない
//! - OS の版・機種: `userAgentData.getHighEntropyValues(["platformVersion","model"])`。加工しない。Windows の
//!   `platformVersion` は 13 以上が Windows 11 を表す符号で、Windows 自体の版番号とは意味が違う。非対応ブラウザ
//!   （Safari・Firefox）・reject・同期例外は版と機種を `None` にするだけで、全体は失敗にしない
//! - メモリ: `navigator.deviceMemory`（GiB）。ブラウザが 2 のべき乗へ丸め上限も付けるため、実際の搭載量より小さく出ることがある
//! - 空き容量: 常に `None`。`StorageManager.estimate()` はオリジンへの割当の見積りで、端末の空き容量ではないため呼ばない
//!
//! 例外の `message` は読まない（security.md A09）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、不明と 0 と失敗の区別、空き容量を偽らないこと、
//! 失敗を成功値へ畳まないこと、個体識別子を取らないこと、Promise の確定まで次の開始を断ること。
//! 守らない: OS 間・ブラウザ間の粒度の一致、`deviceMemory` の丸めと上限、UA の偽装（iPadOS の Safari がデスクトップ版 UA で
//! macOS と出る等）、複数タブ間の一致、`getHighEntropyValues` が確定しない場合の期限。

use crate::contract::{DeviceInfoSnapshot, clean_text};
use crate::error::DeviceInfoError;

/// `userAgentData.platform` を OS 名へ。空と `"Unknown"` は不明。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn os_name_from_platform(raw: &str) -> Option<String> {
    clean_text(raw).filter(|s| s != "Unknown")
}

/// UA 文字列から固定の OS 名だけを判定する。iPhone / iPad / Android は `like Mac OS X` / `Linux` を含むため先に見る。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn os_name_from_ua(ua: &str) -> Option<&'static str> {
    const TABLE: [(&str, &str); 8] = [
        ("iPhone", "iOS"),
        ("iPad", "iPadOS"),
        ("Android", "Android"),
        ("CrOS", "ChromeOS"),
        ("Windows", "Windows"),
        ("Macintosh", "macOS"),
        ("Mac OS X", "macOS"),
        ("Linux", "Linux"),
    ];
    TABLE.iter().find(|(k, _)| ua.contains(k)).map(|(_, v)| *v)
}

/// `deviceMemory`（GiB）をバイトへ。有限で正の値だけ。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn memory_bytes_from_gib(gib: Option<f64>) -> Option<u64> {
    gib.filter(|g| g.is_finite() && *g > 0.0)
        .map(|g| (g * (1u64 << 30) as f64).round() as u64)
}

/// ブラウザから読んだ生値を結果へ写す純関数。5 項目すべて `None` のときだけ失敗（OS 名も読んだ値なので
/// `require_any` と違い判定に含める）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn snapshot_from_raw(
    platform: Option<&str>,
    ua: Option<&str>,
    platform_version: Option<&str>,
    model: Option<&str>,
    device_memory: Option<f64>,
) -> Result<DeviceInfoSnapshot, DeviceInfoError> {
    let snapshot = DeviceInfoSnapshot {
        os_name: platform
            .and_then(os_name_from_platform)
            .or_else(|| ua.and_then(os_name_from_ua).map(str::to_string)),
        os_version: platform_version.and_then(clean_text),
        model: model.and_then(clean_text),
        memory_bytes: memory_bytes_from_gib(device_memory),
        free_storage_bytes: None,
    };
    if snapshot == DeviceInfoSnapshot::default() {
        return Err(DeviceInfoError::Internal("device_info read"));
    }
    Ok(snapshot)
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Array, Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;

    use super::snapshot_from_raw;
    use crate::driver::bridge::{self, Outcome};
    use crate::error::DeviceInfoError;

    fn get(target: &JsValue, name: &str) -> JsValue {
        Reflect::get(target, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    /// 同期で読める値と `getHighEntropyValues` の呼び出しを済ませ、Promise の確定後に `on_done` を 1 度だけ呼ぶ
    /// （`spawn_local` の中から。Promise が無いときも次のマイクロタスクで呼ぶ）。`window` が無いときだけ `Err` で返し、
    /// `on_done` は呼ばない。
    pub(crate) fn start(on_done: impl FnOnce(Outcome) + 'static) -> Result<(), DeviceInfoError> {
        let window = web_sys::window().ok_or(DeviceInfoError::Unsupported)?;
        let navigator: JsValue = window.navigator().into();
        let ua = get(&navigator, "userAgent").as_string();
        let device_memory = get(&navigator, "deviceMemory").as_f64();
        let uad = get(&navigator, "userAgentData");
        let uad = if uad.is_object() {
            uad
        } else {
            JsValue::UNDEFINED
        };
        let platform = get(&uad, "platform").as_string();
        let high = get(&uad, "getHighEntropyValues");
        // 同期例外・Promise でない戻り値は版と機種を不明にするだけ（全体は失敗にしない）。
        let promise = if high.is_function() {
            let hints = Array::of2(&"platformVersion".into(), &"model".into());
            high.unchecked_into::<Function>()
                .call1(&uad, &hints)
                .ok()
                .and_then(|p| p.dyn_into::<Promise>().ok())
        } else {
            None
        };
        wasm_bindgen_futures::spawn_local(async move {
            // reject も版と機種を不明にするだけ。
            let values = match promise {
                Some(p) => wasm_bindgen_futures::JsFuture::from(p).await.ok(),
                None => None,
            };
            let (version, model) = match &values {
                Some(v) if v.is_object() => (
                    get(v, "platformVersion").as_string(),
                    get(v, "model").as_string(),
                ),
                _ => (None, None),
            };
            on_done(snapshot_from_raw(
                platform.as_deref(),
                ua.as_deref(),
                version.as_deref(),
                model.as_deref(),
                device_memory,
            ));
        });
        Ok(())
    }

    /// 公開入口の読み取り（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_read(request_id: u64) -> Result<(), DeviceInfoError> {
        start(move |result| {
            bridge::SLOT.deliver(request_id, result);
            fandhe_runtime::request_repaint();
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_read, start};

#[cfg(test)]
mod tests {
    use super::*;

    const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)";
    const ANDROID: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8)";

    #[test]
    fn platform_wins_over_ua_and_unknown_falls_back() {
        let r = snapshot_from_raw(Some("macOS"), Some(IPHONE), None, None, None).unwrap();
        assert_eq!(r.os_name.as_deref(), Some("macOS"));
        for p in [Some("Unknown"), Some(""), Some("  "), None] {
            let r = snapshot_from_raw(p, Some(IPHONE), None, None, None).unwrap();
            assert_eq!(r.os_name.as_deref(), Some("iOS"));
        }
    }

    #[test]
    fn ua_order_and_unknown_ua() {
        assert_eq!(os_name_from_ua(IPHONE), Some("iOS"));
        assert_eq!(os_name_from_ua(ANDROID), Some("Android"));
        assert_eq!(os_name_from_ua("X11; Linux x86_64"), Some("Linux"));
        assert_eq!(os_name_from_ua("Macintosh; Intel Mac OS X"), Some("macOS"));
        assert_eq!(os_name_from_ua("curl/8"), None);
    }

    #[test]
    fn version_and_model_blank_is_none_and_version_unmodified() {
        let r = snapshot_from_raw(Some("Windows"), None, Some("13.0.0"), Some(" "), None).unwrap();
        assert_eq!(r.os_version.as_deref(), Some("13.0.0"));
        assert_eq!(r.model, None);
    }

    #[test]
    fn memory_conversion() {
        assert_eq!(memory_bytes_from_gib(Some(8.0)), Some(8 << 30));
        assert_eq!(memory_bytes_from_gib(Some(0.25)), Some(1 << 28));
        for bad in [
            Some(0.0),
            Some(-1.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
            None,
        ] {
            assert_eq!(memory_bytes_from_gib(bad), None);
        }
    }

    #[test]
    fn free_storage_is_always_unknown() {
        let r = snapshot_from_raw(Some("macOS"), None, None, None, Some(8.0)).unwrap();
        assert_eq!(r.free_storage_bytes, None);
    }

    #[test]
    fn all_none_is_failure_but_os_only_is_success() {
        let e = snapshot_from_raw(None, Some("curl/8"), None, Some(""), Some(0.0));
        assert_eq!(e, Err(DeviceInfoError::Internal("device_info read")));
        let r = snapshot_from_raw(Some("Linux"), None, None, None, None).unwrap();
        assert_eq!(r.os_name.as_deref(), Some("Linux"));
        assert_eq!(r.os_version, None);
    }
}

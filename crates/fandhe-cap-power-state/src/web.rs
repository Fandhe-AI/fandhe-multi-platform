//! 電源状態の Web 実装（Issue #1277、親 #1128。#1507 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。`getBattery()` はページに 1 回だけ呼び、
//! 2 つの入口が同じ `BatteryManager` を読む。
//! - 同期の入口 [`WebPowerState`]: `driver::platform_power_state()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが `read` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `power_state_show_effect`（DOM 出力の `mount_with_effect`）が 1 秒ごとに [`poll`] を読む
//!
//! # 方式
//!
//! 初回の読み取りで `navigator.getBattery()` を呼ぶ。解決後は `level` / `charging` / `chargingTime` /
//! `dischargingTime` を読むたびに `Reflect` で読み直す（変化イベントは購読しない）。各値は境界で型を検証し、
//! 想定外の型の項目は不明へ倒す（security.md A03）。解決を待つ間は [`poll`] が `None`、`read` は全項目不明。
//!
//! 電池状態を報告できない環境は仕様上 `charging=true`・`chargingTime=0`・`level=1`・`dischargingTime=Infinity` を
//! 返し、「満充電で AC 接続中」と区別できない。この組は電池なしとも満充電とも断定せず [`Battery::Unknown`] にする。
//! 満充電を明示する手段が無いため [`Charging::Full`] は出さない。省電力・熱に API は無く、常に不明。
//!
//! 非 secure context・`getBattery` が無い・`NotAllowedError` / `SecurityError` は `Unsupported`、その他の reject と
//! 呼び出しの失敗は `Internal`。どちらもページの再読み込みまで呼び直さない（ponytail: 一時的な reject からの回復は
//! しない。要るなら失敗から一定時間後に `Idle` へ戻す）。
//!
//! 守る範囲 / 守らない範囲は `contract.rs` の「Web（wasm32）」を参照。例外の `message` は画面にも `console` にも
//! 出さない（security.md A09）。

use crate::contract::{Battery, Charging, PowerSnapshot, Thermal, percent_from_raw};
use crate::error::PowerStateError;

/// 解決を待つ間の読み取り（全項目不明。0% や電池なしで代用しない）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) const PENDING: PowerSnapshot = PowerSnapshot {
    battery: Battery::Unknown,
    low_power_mode: None,
    thermal: Thermal::Unknown,
};

/// Battery Status API の 4 項目（生値）を読み取り結果へ写す純関数。`None` は「型が想定外で読めなかった」項目。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn snapshot_from_raw(
    level: Option<f64>,
    charging: Option<bool>,
    charging_time: Option<f64>,
    discharging_time: Option<f64>,
) -> PowerSnapshot {
    let no_battery_report = charging == Some(true)
        && charging_time == Some(0.0)
        && level == Some(1.0)
        && discharging_time == Some(f64::INFINITY);
    let battery = if no_battery_report {
        Battery::Unknown
    } else {
        Battery::Present {
            level: level
                .filter(|l| l.is_finite())
                .filter(|l| (0.0..=1.0).contains(l))
                .and_then(|l| percent_from_raw((l * 100.0).round() as i64)),
            charging: match charging {
                Some(true) => Charging::Charging,
                Some(false) => Charging::Discharging,
                None => Charging::Unknown,
            },
        }
    };
    PowerSnapshot { battery, ..PENDING }
}

/// `getBattery()` が reject した例外の `name` を失敗へ写す純関数。permissions policy などによる恒久的な不許可は非対応。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn error_from_name(name: &str) -> PowerStateError {
    match name {
        "NotAllowedError" | "SecurityError" => PowerStateError::Unsupported,
        _ => PowerStateError::Internal,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebPowerState, poll};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{PENDING, error_from_name, snapshot_from_raw};
    use crate::contract::{PowerSnapshot, PowerState};
    use crate::error::PowerStateError;

    /// ページに 1 つの `getBattery()` の進み具合。
    enum Page {
        Idle,
        Pending,
        Ready(JsValue),
        Failed(PowerStateError),
    }

    thread_local! {
        static PAGE: RefCell<Page> = const { RefCell::new(Page::Idle) };
    }

    fn get(target: &JsValue, name: &str) -> JsValue {
        Reflect::get(target, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    fn set(next: Page) {
        PAGE.with(|p| *p.borrow_mut() = next);
    }

    /// `getBattery()` を呼ぶ。同期で分かる失敗はその場で確定する。
    fn begin() {
        let Some(window) = web_sys::window() else {
            return set(Page::Failed(PowerStateError::Unsupported));
        };
        let navigator: JsValue = window.navigator().into();
        let get_battery = get(&navigator, "getBattery");
        if !window.is_secure_context() || !get_battery.is_function() {
            return set(Page::Failed(PowerStateError::Unsupported));
        }
        let promise = get_battery
            .unchecked_into::<Function>()
            .call0(&navigator)
            .ok()
            .and_then(|p| p.dyn_into::<Promise>().ok());
        let Some(promise) = promise else {
            return set(Page::Failed(PowerStateError::Internal));
        };
        set(Page::Pending);
        wasm_bindgen_futures::spawn_local(async move {
            set(match JsFuture::from(promise).await {
                Ok(battery) if battery.is_object() => Page::Ready(battery),
                Ok(_) => Page::Failed(PowerStateError::Internal),
                Err(e) => Page::Failed(error_from_name(
                    &get(&e, "name").as_string().unwrap_or_default(),
                )),
            });
            // 入力が無いと次フレームが来ず、`#[fandhe::main]` の画面が解決待ちのまま止まる（契約表 4）。
            fandhe_runtime::request_repaint();
        });
    }

    /// 今の値を読む。`None` は `getBattery()` の解決待ち（初回はここで呼ぶ）。
    pub(crate) fn poll() -> Option<Result<PowerSnapshot, PowerStateError>> {
        if PAGE.with(|p| matches!(*p.borrow(), Page::Idle)) {
            begin();
        }
        PAGE.with(|p| match &*p.borrow() {
            Page::Idle | Page::Pending => None,
            Page::Ready(b) => Some(Ok(snapshot_from_raw(
                get(b, "level").as_f64(),
                get(b, "charging").as_bool(),
                get(b, "chargingTime").as_f64(),
                get(b, "dischargingTime").as_f64(),
            ))),
            Page::Failed(e) => Some(Err(*e)),
        })
    }

    /// wasm32 の [`PowerState`] 実装（状態はページに 1 つの [`PAGE`] に置く）。
    pub(crate) struct WebPowerState;

    impl PowerState for WebPowerState {
        fn read(&self) -> Result<PowerSnapshot, PowerStateError> {
            poll().unwrap_or(Ok(PENDING))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(level: Option<u8>, charging: Charging) -> Battery {
        Battery::Present { level, charging }
    }

    #[test]
    fn discharging_maps_level_to_percent() {
        let r = snapshot_from_raw(Some(0.42), Some(false), Some(f64::INFINITY), Some(3600.0));
        assert_eq!(r.battery, present(Some(42), Charging::Discharging));
        assert_eq!(r.low_power_mode, None);
        assert_eq!(r.thermal, Thermal::Unknown);
    }

    #[test]
    fn charging_below_full_is_present() {
        let r = snapshot_from_raw(Some(0.8), Some(true), Some(600.0), Some(f64::INFINITY));
        assert_eq!(r.battery, present(Some(80), Charging::Charging));
    }

    #[test]
    fn no_battery_report_is_unknown_not_full() {
        let r = snapshot_from_raw(Some(1.0), Some(true), Some(0.0), Some(f64::INFINITY));
        assert_eq!(r.battery, Battery::Unknown);
    }

    #[test]
    fn invalid_level_becomes_none_only_for_level() {
        for bad in [
            Some(f64::NAN),
            Some(1.5),
            Some(-0.1),
            Some(-0.001),
            Some(1.001),
            None,
        ] {
            let r = snapshot_from_raw(bad, Some(false), None, None);
            assert_eq!(r.battery, present(None, Charging::Discharging));
        }
    }

    #[test]
    fn missing_charging_is_unknown() {
        let r = snapshot_from_raw(Some(0.5), None, None, None);
        assert_eq!(r.battery, present(Some(50), Charging::Unknown));
    }

    #[test]
    fn never_reports_full() {
        let r = snapshot_from_raw(Some(1.0), Some(true), Some(0.0), Some(10.0));
        assert_eq!(r.battery, present(Some(100), Charging::Charging));
    }

    #[test]
    fn pending_is_all_unknown() {
        assert_eq!(PENDING.battery, Battery::Unknown);
        assert_eq!(PENDING.low_power_mode, None);
        assert_eq!(PENDING.thermal, Thermal::Unknown);
    }

    #[test]
    fn error_names_are_classified() {
        assert_eq!(
            error_from_name("NotAllowedError"),
            PowerStateError::Unsupported
        );
        assert_eq!(
            error_from_name("SecurityError"),
            PowerStateError::Unsupported
        );
        assert_eq!(error_from_name("UnknownError"), PowerStateError::Internal);
        assert_eq!(error_from_name(""), PowerStateError::Internal);
    }
}

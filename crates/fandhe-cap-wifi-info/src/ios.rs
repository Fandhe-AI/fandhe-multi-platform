//! iOS 向け Wi-Fi 情報実装。`ios/fandhe_ios_wifi_info.m`（`NEHotspotNetwork fetchCurrent` + CoreLocation の
//! 許可判定）を `unsafe extern "C"` 1 関数で呼ぶ。戻りコードと生データの変換は macOS と共通（`crate::macos`）。
//!
//! - 読むのは現在の接続の SSID だけ。iOS は周辺のスキャン結果と dBm を公開しないため、`nearby` は常に空、
//!   `rssi_dbm` は `None`（画面は `driver` の `NEARBY_UNREADABLE` で「読めない」と出し、0 件と見せない）
//! - 前提: Access Wi-Fi Information entitlement を宣言（`Cargo.toml`）から生成側が載せる。無いと OS は
//!   未接続と同じ nil を返し区別できない
//! - シミュレータは Wi-Fi が無いため、許可の判定の後に `Unsupported` を返す

use std::sync::Arc;

use crate::contract::{WifiInfo, WifiReport};
use crate::error::WifiInfoError;
use crate::macos::{RawNet, ZERO_NET, decode_code, net_from_raw};

// SAFETY: `ios/fandhe_ios_wifi_info.m`（`build.rs` が iOS 分岐でコンパイルする）が定義する C ABI。
// 契約は `.m` 冒頭コメント。
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_wifi_info_read(current: *mut RawNet, has_current: *mut i32) -> i32;
}

struct IosWifiInfo;

impl WifiInfo for IosWifiInfo {
    #[allow(unsafe_code)]
    fn read(&self) -> Result<WifiReport, WifiInfoError> {
        let mut current = ZERO_NET;
        let mut has_current = 0i32;
        // SAFETY: 両ポインタは呼び出しの間有効なローカル変数への排他ポインタ。`.m` は保持しない。
        let rc = unsafe { fandhe_ios_wifi_info_read(&mut current, &mut has_current) };
        if let Some(e) = decode_code(rc) {
            return Err(e);
        }
        Ok(WifiReport {
            current: (has_current != 0).then(|| net_from_raw(&current)),
            nearby: Vec::new(),
        })
    }
}

/// iOS の `WifiInfo` 実装を返す（`driver` の dispatch から呼ばれる）。
pub(crate) fn implementation() -> Arc<dyn WifiInfo> {
    Arc::new(IosWifiInfo)
}

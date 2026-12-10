//! iOS 向け「指定した Wi-Fi への接続」実装。`ios/fandhe_ios_wifi_connect.m`（NetworkExtension。
//! `build.rs` が iOS 分岐でコンパイルする）を `unsafe extern "C"` 1 関数で呼ぶ。`driver` の iOS 経路から
//! ワーカースレッドで呼ばれ、契約は `crate::contract`。
//!
//! - 守る: 成功は「apply が成功を返し、読み直した今の SSID が依頼した SSID とバイト一致」のときだけ。
//!   それ以外は `Internal(CONNECT_FAILED)`。SSID・パスワード・`NSError` をログに出さない
//! - 守らない: apply の直後に接続が終わっていない場合（失敗として出る。待ち・ポーリングはしない）、
//!   OS 呼び出しが戻らない場合、接続した後の変化
//! - 返さない: `NOT_FOUND`・`Disabled`・`PermissionDenied`（Wi-Fi の電源は公開 API で読めない。
//!   拒否・見つからないは契約の三値の節に合わせて失敗に畳む）
//! - 未確認（iOS 実機確認 #782）: 承認の直後の fetchCurrent で新しい SSID が読めること

#[cfg(target_os = "ios")]
use std::sync::Arc;

use crate::contract::CONNECT_FAILED;
#[cfg(target_os = "ios")]
use crate::contract::WifiConnect;
use crate::error::WifiConnectError;

/// `.m` の戻りコードを契約の結果へ写す。0 以外は成功にしない。
fn decode_code(rc: i32) -> Result<(), WifiConnectError> {
    if rc == 0 {
        Ok(())
    } else {
        Err(WifiConnectError::Internal(CONNECT_FAILED))
    }
}

#[cfg(target_os = "ios")]
mod ffi {
    // SAFETY: `ios/fandhe_ios_wifi_connect.m`（`build.rs` が iOS 分岐でコンパイルする）が定義する
    // C ABI。契約は `.m` 冒頭コメント。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_wifi_connect(
            ssid: *const u8,
            ssid_len: usize,
            password: *const u8,
            password_len: usize,
        ) -> i32;
    }

    /// 接続を要求して戻りコードを返す。`password` が空なら暗号なし。
    #[allow(unsafe_code)]
    pub(super) fn connect(ssid: &[u8], password: &[u8]) -> i32 {
        // SAFETY: `ssid`・`password` は呼び出しの間有効な読み取り専用スライスで、長さを一緒に渡す。
        // `.m` はこれらを呼び出しの外へ保持せず（`NSData`・`NSString` へ複製する）、書き込まない。
        unsafe {
            fandhe_ios_wifi_connect(ssid.as_ptr(), ssid.len(), password.as_ptr(), password.len())
        }
    }
}

#[cfg(target_os = "ios")]
struct IosWifiConnect;

#[cfg(target_os = "ios")]
impl WifiConnect for IosWifiConnect {
    fn connect(&self, request: &crate::contract::ConnectRequest) -> Result<(), WifiConnectError> {
        let password = request
            .password
            .as_ref()
            .map_or(&[][..], |p| p.expose().as_bytes());
        decode_code(ffi::connect(request.ssid.as_bytes(), password))
    }
}

/// iOS の `WifiConnect` 実装を返す（`driver` の dispatch から呼ばれる）。
#[cfg(target_os = "ios")]
pub(crate) fn implementation() -> Arc<dyn WifiConnect> {
    Arc::new(IosWifiConnect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_zero_is_success() {
        assert!(decode_code(0).is_ok());
        for rc in [1, 5, -1, i32::MAX, i32::MIN] {
            assert!(matches!(
                decode_code(rc),
                Err(WifiConnectError::Internal(CONNECT_FAILED))
            ));
        }
    }
}

//! iOS 向け「指定した Wi-Fi への接続」実装。`ios/fandhe_ios_wifi_connect.m`（NetworkExtension。
//! `build.rs` が iOS 分岐でコンパイルする）を `unsafe extern "C"` 1 関数で呼ぶ。`driver` の iOS 経路から
//! ワーカースレッドで呼ばれ、契約は `crate::contract`。
//!
//! - 守る: 成功は「apply が成功を返し、読み直した今の SSID が依頼した SSID とバイト一致」のときだけ。
//!   取り消しは `Cancelled`、それ以外は `Internal(CONNECT_FAILED)`（順は contract の「OS ごとの写像」の iOS）。
//!   SSID・パスワード・`NSError` をログに出さない
//! - 守らない: apply の直後に接続が終わっていない場合（失敗として出る。待ち・ポーリングはしない）、
//!   OS 呼び出しが戻らない場合、接続した後の変化
//! - 返さない: `NOT_FOUND`・`Disabled`・`PermissionDenied`（Wi-Fi の電源は公開 API で読めない）
//! - 未確認（iOS 実機確認 #782）: 承認の直後の fetchCurrent で新しい SSID が読めること

#[cfg(target_os = "ios")]
use std::sync::Arc;

use crate::contract::CONNECT_FAILED;
#[cfg(target_os = "ios")]
use crate::contract::WifiConnect;
use crate::error::WifiConnectError;

/// `.m` の戻りコード: apply が成功した。
const APPLIED: i32 = 0;
/// `.m` の戻りコード: 利用者が取り消した（`userDenied`）。
const USER_DENIED: i32 = 6;

/// `.m` の結果を契約の結果へ写す。成功は apply が成功し、`current` が `wanted` とバイト一致したときだけ。
fn decide(rc: i32, current: &[u8], wanted: &[u8]) -> Result<(), WifiConnectError> {
    match rc {
        APPLIED if !current.is_empty() && current == wanted => Ok(()),
        USER_DENIED => Err(WifiConnectError::Cancelled),
        _ => Err(WifiConnectError::Internal(CONNECT_FAILED)),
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
            current: *mut u8,
            current_cap: usize,
            current_len: *mut usize,
        ) -> i32;
    }

    /// 接続を要求し、戻りコードと読み直した今の SSID（読めなければ空）を返す。`password` が空なら暗号なし。
    #[allow(unsafe_code)]
    pub(super) fn connect(ssid: &[u8], password: &[u8]) -> (i32, Vec<u8>) {
        let mut current = [0u8; crate::contract::SSID_MAX_BYTES];
        let mut len = 0usize;
        // SAFETY: `ssid`・`password` は呼び出しの間有効な読み取り専用スライスで、長さを一緒に渡す。
        // `.m` はこれらを保持せず書き込まない。`current` は `current.len()` バイトの書き込み可能な領域で、
        // `.m` は `current_cap` 以下のときだけ書き、`len` に書いた長さを入れる。
        let rc = unsafe {
            fandhe_ios_wifi_connect(
                ssid.as_ptr(),
                ssid.len(),
                password.as_ptr(),
                password.len(),
                current.as_mut_ptr(),
                current.len(),
                &mut len,
            )
        };
        (rc, current[..len.min(current.len())].to_vec())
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
        let wanted = request.ssid.as_bytes();
        let (rc, current) = ffi::connect(wanted, password);
        decide(rc, &current, wanted)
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
    fn success_needs_applied_and_same_ssid() {
        assert!(decide(APPLIED, b"home", b"home").is_ok());
    }

    #[test]
    fn applied_but_other_or_unread_ssid_is_failure() {
        for current in [&b"other"[..], b"hom", b"home2", b""] {
            assert!(matches!(
                decide(APPLIED, current, b"home"),
                Err(WifiConnectError::Internal(CONNECT_FAILED))
            ));
        }
    }

    #[test]
    fn user_denied_is_cancelled_not_failure() {
        assert_eq!(
            decide(USER_DENIED, b"home", b"home"),
            Err(WifiConnectError::Cancelled)
        );
    }

    #[test]
    fn other_codes_are_failure_even_with_same_ssid() {
        for rc in [1, 5, -1, i32::MAX, i32::MIN] {
            assert!(matches!(
                decide(rc, b"home", b"home"),
                Err(WifiConnectError::Internal(CONNECT_FAILED))
            ));
        }
    }
}

//! iOS のサインイン実装（GameKit）。`ios/fandhe_ios_game_center.m` を C ABI の 1 関数で呼ぶ。
//! `driver` の dispatch から呼ばれ、契約は `contract`。戻りコードの写像 [`result_from_code`] は
//! ホストでも試験できるよう、モジュールは `cfg(any(ios, test))`。
//!
//! - 前提: App ID に Game Center の capability を付けたプロファイルで署名し、App Store Connect にアプリがある。
//!   無ければ GameKit が `GKErrorGameUnrecognized` を返し `NotConfigured` になる
//! - entitlement `com.apple.developer.game-center` は `Cargo.toml` の宣言から生成側が載せる

use crate::error::GameCenterError;

/// `.m` の戻りコードを契約の結果へ写す唯一の箇所。未知のコードは `Internal` に倒し成功を作らない。
pub(crate) fn result_from_code(code: i32) -> Result<(), GameCenterError> {
    match code {
        0 => Ok(()),
        1 => Err(GameCenterError::Unsupported),
        2 => Err(GameCenterError::NotSignedIn),
        3 => Err(GameCenterError::NotConfigured),
        4 => Err(GameCenterError::Restricted),
        _ => Err(GameCenterError::Internal),
    }
}

#[cfg(target_os = "ios")]
mod ffi {
    // SAFETY: `ios/fandhe_ios_game_center.m`（`build.rs` が iOS でだけコンパイルする）が定義する C ABI。契約は `.m` 冒頭。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_game_center_sign_in(timeout_ms: u64) -> i32;
    }

    #[allow(unsafe_code)]
    pub(super) fn sign_in(timeout_ms: u64) -> i32 {
        // SAFETY: 値の引数だけで、`.m` はポインタを受け取らず保持しない。
        unsafe { fandhe_ios_game_center_sign_in(timeout_ms) }
    }
}

#[cfg(target_os = "ios")]
struct IosGameCenter;

#[cfg(target_os = "ios")]
impl crate::contract::GameCenter for IosGameCenter {
    fn sign_in(&self, timeout: std::time::Duration) -> Result<(), GameCenterError> {
        // `.m` は ms を ns へ掛けるので、桁あふれしない範囲に抑える。
        let timeout_ms = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .min(u64::from(u32::MAX));
        result_from_code(ffi::sign_in(timeout_ms))
    }
}

/// iOS の実装を返す（`driver` の dispatch から呼ばれる）。
#[cfg(target_os = "ios")]
pub(crate) fn implementation() -> std::sync::Arc<dyn crate::contract::GameCenter> {
    std::sync::Arc::new(IosGameCenter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_table() {
        assert_eq!(result_from_code(0), Ok(()));
        assert_eq!(result_from_code(1), Err(GameCenterError::Unsupported));
        assert_eq!(result_from_code(2), Err(GameCenterError::NotSignedIn));
        assert_eq!(result_from_code(3), Err(GameCenterError::NotConfigured));
        assert_eq!(result_from_code(4), Err(GameCenterError::Restricted));
        for code in [5, 6, -1, i32::MAX] {
            assert_eq!(result_from_code(code), Err(GameCenterError::Internal));
        }
    }
}

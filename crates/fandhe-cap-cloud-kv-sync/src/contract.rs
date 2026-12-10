//! cloud-kv-sync の契約。iCloud のキー値ストア（`NSUbiquitousKeyValueStore`）の 1 キーの文字列の読み書きと、
//! 他の端末からの変更の通知。
//!
//! - 値は読むたびに OS から取り、写しを持たない
//! - iCloud アカウントの有無は事前に判定しない（無ければ端末内に留まるのが OS の挙動）
//! - 容量超過は書き込みの戻り値ではなく、外部変更の [`ChangeReason::QuotaViolation`] で届く
//! - 値は暗号化されずにディスクへ置かれるため、秘密値を置かない

use crate::error::CloudKvSyncError;

/// キーの上限（UTF-16 の長さ）。`NSUbiquitousKeyValueStore` の上限で、超えると OS が例外を投げる。
pub const MAX_KEY_UTF16: usize = 128;

/// キーが空でなく [`MAX_KEY_UTF16`] 以下か。外れたら [`CloudKvSyncError::InvalidKey`]。
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn check_key(key: &str) -> Result<(), CloudKvSyncError> {
    if key.is_empty() || key.encode_utf16().count() > MAX_KEY_UTF16 {
        return Err(CloudKvSyncError::InvalidKey);
    }
    Ok(())
}

/// 外部変更の理由（`NSUbiquitousKeyValueStoreChangeReasonKey`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeReason {
    /// 他の端末の変更がサーバーから届いた。
    ServerChange,
    /// 初回の同期。
    InitialSync,
    /// 容量の上限を超えた。
    QuotaViolation,
    /// iCloud のアカウントが変わった。
    AccountChange,
    /// 理由が無い・知らない値。
    Unknown,
}

impl ChangeReason {
    /// OS の値（`NSUbiquitousKeyValueStoreServerChange` = 0 〜 `AccountChange` = 3）から変換する。
    pub fn from_raw(raw: i32) -> Self {
        match raw {
            0 => Self::ServerChange,
            1 => Self::InitialSync,
            2 => Self::QuotaViolation,
            3 => Self::AccountChange,
            _ => Self::Unknown,
        }
    }
}

/// 外部変更 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalChange {
    /// 理由。
    pub reason: ChangeReason,
    /// 変わったキー。
    pub keys: Vec<String>,
}

/// iCloud のキー値ストア。キーは空でなく UTF-16 で [`MAX_KEY_UTF16`] 以下（外れたら [`CloudKvSyncError::InvalidKey`]）。
pub trait CloudKvSync: Send + Sync {
    /// 文字列を書き、同期を要求する。`synchronize()` が false なら [`CloudKvSyncError::SyncFailed`]。
    fn set_string(&self, key: &str, value: &str) -> Result<(), CloudKvSyncError>;
    /// 今の値を読む。未保存は `Ok(None)`、文字列以外は [`CloudKvSyncError::NotText`]。
    fn string(&self, key: &str) -> Result<Option<String>, CloudKvSyncError>;
    /// 前回から届いた外部変更を古い順に取り出す。通知の受信は最初の呼び出しで始まる。
    fn take_external_changes(&self) -> Vec<ExternalChange>;
}

/// 非対応の OS の実装。すべて [`CloudKvSyncError::Unsupported`]。
pub struct UnsupportedCloudKvSync;

impl CloudKvSync for UnsupportedCloudKvSync {
    fn set_string(&self, _key: &str, _value: &str) -> Result<(), CloudKvSyncError> {
        Err(CloudKvSyncError::Unsupported)
    }
    fn string(&self, _key: &str) -> Result<Option<String>, CloudKvSyncError> {
        Err(CloudKvSyncError::Unsupported)
    }
    fn take_external_changes(&self) -> Vec<ExternalChange> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_KEY_UTF16, check_key};
    use crate::error::CloudKvSyncError;

    #[test]
    fn key_must_be_non_empty_and_within_limit_in_utf16() {
        assert_eq!(check_key(""), Err(CloudKvSyncError::InvalidKey));
        assert_eq!(
            check_key(&"a".repeat(MAX_KEY_UTF16 + 1)),
            Err(CloudKvSyncError::InvalidKey)
        );
        // UTF-8 のバイト数ではなく UTF-16 の長さで数える（「あ」は 1、絵文字は 2）。
        assert_eq!(check_key(&"あ".repeat(MAX_KEY_UTF16)), Ok(()));
        assert_eq!(
            check_key(&"😀".repeat(MAX_KEY_UTF16 / 2 + 1)),
            Err(CloudKvSyncError::InvalidKey)
        );
    }
}

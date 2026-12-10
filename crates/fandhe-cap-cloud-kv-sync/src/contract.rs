//! cloud-kv-sync の契約。iCloud のキー値ストア（`NSUbiquitousKeyValueStore`）の 1 キーの文字列の読み書きと、
//! 他の端末からの変更の通知。
//!
//! - 値は読むたびに OS から取り、写しを持たない
//! - iCloud アカウントの有無は事前に判定しない（無ければ端末内に留まるのが OS の挙動）
//! - 容量超過は書き込みの戻り値ではなく、外部変更の [`ChangeReason::QuotaViolation`] で届く
//! - 値は暗号化されずにディスクへ置かれるため、秘密値を置かない

use crate::error::CloudKvSyncError;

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

/// iCloud のキー値ストア。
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

//! cloud-kv-sync の失敗の種類。表示文言に OS の文言・キー・値を持たない。

/// cloud-kv-sync の失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CloudKvSyncError {
    /// この OS では使えない。
    #[error("このプラットフォームでは未対応です: cloud-kv-sync")]
    Unsupported,
    /// `synchronize()` が false を返した（entitlement が無い等）。書き込みは端末内に残っている。
    #[error("iCloud と同期できません: cloud-kv-sync")]
    SyncFailed,
    /// キーに文字列以外の値が入っている。
    #[error("値が文字列ではありません: cloud-kv-sync")]
    NotText,
    /// それ以外（OS から想定外の値が返った）。
    #[error("内部エラーが発生しました: cloud-kv-sync")]
    Internal,
}

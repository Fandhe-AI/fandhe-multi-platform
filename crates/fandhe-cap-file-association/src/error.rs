//! file-association の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// file-association の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FileAssociationError {
    /// 入力が不正。
    #[error("入力が不正です: file-association")]
    InvalidInput,
    /// このプラットフォームでは未対応。
    #[error("このプラットフォームでは未対応です: file-association")]
    Unsupported,
    /// 権限が拒否された。
    #[error("権限が拒否されました: file-association")]
    PermissionDenied,
    /// 内部エラー。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                FileAssociationError::InvalidInput,
                "入力が不正です: file-association",
            ),
            (
                FileAssociationError::Unsupported,
                "このプラットフォームでは未対応です: file-association",
            ),
            (
                FileAssociationError::PermissionDenied,
                "権限が拒否されました: file-association",
            ),
            (
                FileAssociationError::Internal("file-association"),
                "内部エラーが発生しました: file-association",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

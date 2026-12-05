//! translation の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// translation の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TranslationError {
    /// この OS・環境では翻訳できない。
    #[error("このプラットフォームでは未対応です: translation")]
    Unsupported,
    /// 入力が不正。呼び出し側が固定の識別子を渡す。
    #[error("入力が不正です: {0}")]
    InvalidInput(&'static str),
    /// 内部エラー。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// 権限が拒否された。
    #[error("権限が拒否されました: translation")]
    PermissionDenied,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                TranslationError::Unsupported,
                "このプラットフォームでは未対応です: translation",
            ),
            (
                TranslationError::InvalidInput("translation"),
                "入力が不正です: translation",
            ),
            (
                TranslationError::Internal("translation"),
                "内部エラーが発生しました: translation",
            ),
            (
                TranslationError::PermissionDenied,
                "権限が拒否されました: translation",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

//! clipboard の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言・クリップボードの内容は持たない（ログ・`Debug` に出さない契約）。

/// clipboard の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    /// このプラットフォームでは未対応。
    #[error("このプラットフォームでは未対応です: clipboard")]
    Unsupported,
    /// 内部エラー。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        assert_eq!(
            ClipboardError::Unsupported.to_string(),
            "このプラットフォームでは未対応です: clipboard"
        );
        assert_eq!(
            ClipboardError::Internal("clipboard read").to_string(),
            "内部エラーが発生しました: clipboard read"
        );
    }
}

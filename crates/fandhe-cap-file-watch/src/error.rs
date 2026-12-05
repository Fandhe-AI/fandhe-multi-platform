//! file-watch の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// file-watch の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FileWatchError {
    /// このプラットフォームでは提供できない。
    #[error("このプラットフォームでは未対応です: file-watch")]
    Unsupported,
    /// 内部要因で失敗した。
    #[error("内部エラーが発生しました: file-watch")]
    Internal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                FileWatchError::Unsupported,
                "このプラットフォームでは未対応です: file-watch",
            ),
            (
                FileWatchError::Internal,
                "内部エラーが発生しました: file-watch",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

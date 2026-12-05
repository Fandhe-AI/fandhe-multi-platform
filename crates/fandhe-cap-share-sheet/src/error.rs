//! share-sheet の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// share-sheet の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ShareSheetError {
    /// このプラットフォームでは未対応。
    #[error("このプラットフォームでは未対応です: share-sheet")]
    Unsupported,
    /// 入力が不正。
    #[error("入力が不正です: share-sheet")]
    InvalidInput,
    /// 内部エラー。
    #[error("内部エラーが発生しました: share-sheet")]
    Internal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                ShareSheetError::Unsupported,
                "このプラットフォームでは未対応です: share-sheet",
            ),
            (ShareSheetError::InvalidInput, "入力が不正です: share-sheet"),
            (
                ShareSheetError::Internal,
                "内部エラーが発生しました: share-sheet",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

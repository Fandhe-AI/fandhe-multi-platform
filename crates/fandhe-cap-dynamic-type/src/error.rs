//! dynamic-type の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// dynamic-type の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DynamicTypeError {
    /// このプラットフォームでは使えない。
    #[error("このプラットフォームでは未対応です: dynamic-type")]
    Unsupported,
    /// 内部エラー。
    #[error("内部エラーが発生しました: dynamic-type")]
    Internal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                DynamicTypeError::Unsupported,
                "このプラットフォームでは未対応です: dynamic-type",
            ),
            (
                DynamicTypeError::Internal,
                "内部エラーが発生しました: dynamic-type",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

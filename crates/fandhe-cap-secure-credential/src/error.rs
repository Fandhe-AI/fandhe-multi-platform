//! secure-credential の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// secure-credential の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecureCredentialError {
    /// 入力が不正。呼び出し側が固定の識別子を渡す。
    #[error("入力が不正です: {0}")]
    InvalidInput(&'static str),
    /// 不正な key。key は秘密値ではないため、表示は固定文言の後ろに key を付ける。
    #[error("不正な key: {0}")]
    InvalidKey(String),
    /// このプラットフォームでは未対応。
    #[error("このプラットフォームでは未対応です: secure-credential")]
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
        for (e, expected) in [
            (
                SecureCredentialError::InvalidInput("secure-credential"),
                "入力が不正です: secure-credential",
            ),
            (
                SecureCredentialError::InvalidKey("a/b".into()),
                "不正な key: a/b",
            ),
            (
                SecureCredentialError::Unsupported,
                "このプラットフォームでは未対応です: secure-credential",
            ),
            (
                SecureCredentialError::Internal("secure-credential"),
                "内部エラーが発生しました: secure-credential",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

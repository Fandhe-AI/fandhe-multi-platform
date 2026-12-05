//! memory-pressure の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// memory-pressure の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MemoryPressureError {
    /// このプラットフォームでは未対応。呼び出し側が固定の識別子を渡す。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
    /// 内部エラー。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// 権限の拒否。呼び出し側が固定の識別子を渡す。
    #[error("権限が拒否されました: {0}")]
    PermissionDenied(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                MemoryPressureError::Unsupported("memory-pressure"),
                "このプラットフォームでは未対応です: memory-pressure",
            ),
            (
                MemoryPressureError::Internal("memory-pressure"),
                "内部エラーが発生しました: memory-pressure",
            ),
            (
                MemoryPressureError::PermissionDenied("memory-pressure"),
                "権限が拒否されました: memory-pressure",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

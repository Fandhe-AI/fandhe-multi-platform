//! spell-check の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。
//! `Internal` / `Disabled` は識別子（`TIMEOUT`・`LANGUAGE_UNAVAILABLE` など）で画面の失敗種別へ分岐するため、
//! `&'static str` を持つ。

/// spell-check の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SpellCheckError {
    /// この OS・環境ではスペルチェックできない。
    #[error("このプラットフォームでは未対応です: spell-check")]
    Unsupported,
    /// 入力が不正。
    #[error("入力が不正です: spell-check")]
    InvalidInput,
    /// 内部エラー。識別子は契約の定数（`TIMEOUT` など）。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// OS 側でスペルチェッカーが無効。
    #[error("端末側で機能が無効化されています: {0}")]
    Disabled(&'static str),
    /// 権限が拒否された。
    #[error("権限が拒否されました: spell-check")]
    PermissionDenied,
    /// 操作がキャンセルされた。
    #[error("操作がキャンセルされました: spell-check")]
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                SpellCheckError::Unsupported,
                "このプラットフォームでは未対応です: spell-check",
            ),
            (SpellCheckError::InvalidInput, "入力が不正です: spell-check"),
            (
                SpellCheckError::Internal("spell_check"),
                "内部エラーが発生しました: spell_check",
            ),
            (
                SpellCheckError::Disabled("spell_check"),
                "端末側で機能が無効化されています: spell_check",
            ),
            (
                SpellCheckError::PermissionDenied,
                "権限が拒否されました: spell-check",
            ),
            (
                SpellCheckError::Cancelled,
                "操作がキャンセルされました: spell-check",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

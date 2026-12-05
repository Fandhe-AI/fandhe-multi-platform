//! pdf-viewer の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// pdf-viewer の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PdfViewerError {
    /// このプラットフォームでは未対応。
    #[error("このプラットフォームでは未対応です: pdf-viewer")]
    Unsupported,
    /// 入力が不正。
    #[error("入力が不正です: pdf-viewer")]
    InvalidInput,
    /// 内部エラー。識別子（`contract` の `BROKEN` など、固定の `&'static str`）で
    /// 画面の失敗種別を分ける。OS の文言は持たず、表示文言にも出さない。
    #[error("内部エラーが発生しました: pdf-viewer")]
    Internal(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                PdfViewerError::Unsupported,
                "このプラットフォームでは未対応です: pdf-viewer",
            ),
            (PdfViewerError::InvalidInput, "入力が不正です: pdf-viewer"),
            (
                PdfViewerError::Internal("x"),
                "内部エラーが発生しました: pdf-viewer",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

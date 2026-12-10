//! age-range の失敗の種類。表示文言に OS の文言を持たず、固定の識別子（OS のエラー名）だけを持つ。

/// age-range の失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AgeRangeError {
    /// この OS・OS 版では問い合わせられない。
    #[error("このプラットフォームでは未対応です: age-range")]
    Unsupported,
    /// 問い合わせの失敗。中身は OS のエラー名（`invalidRequest`・`network` など）。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
}

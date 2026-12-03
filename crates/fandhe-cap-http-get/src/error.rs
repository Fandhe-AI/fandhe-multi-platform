//! http-get の失敗の種類。`fandhe-device` の `DeviceError` に依存しないよう機能 crate ごとに持つ（Issue #1183）。
//! 表示文言は移行前の `DeviceError::Http` と同じ。メッセージに URL 全体・応答本文は含めない（security.md A09）。

/// http-get の失敗。種類は増えうる（#1456 で `Unsupported` を足した）ので、利用者の `match` には `_` の腕を要する。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HttpGetError {
    /// 通信・許可 URL 検証・応答上限超過などの失敗。この crate は短い固定の理由だけを入れる（URL と `ureq` の文言は入れない）。
    #[error("HTTP エラー: {0}")]
    Http(String),
    /// 同期の入口がこのターゲットに無い（wasm32。呼び出し側が固定の識別子を渡す）。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_is_fixed() {
        assert_eq!(HttpGetError::Http("x".into()).to_string(), "HTTP エラー: x");
        assert_eq!(
            HttpGetError::Unsupported("http_get").to_string(),
            "このプラットフォームでは未対応です: http_get"
        );
    }
}

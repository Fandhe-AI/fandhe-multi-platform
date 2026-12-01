//! http-request の失敗の種類（docs/architecture/http-request.md §5）。
//!
//! 要求は秘密（認証のトークン・URL のクエリ・本文）を持つため、どの種類も固定の文言だけを持つ（§6）。
//! `ureq` のエラーの文字列（`BadUri` は URI を含む）やブラウザの例外の文字列を入れる口を作らない（#1745 と同じ穴を避ける）。

/// http-request の失敗。種類は増えうるので、利用者の `match` には `_` の腕を要する。
///
/// `Network`・`Timeout`・`Redirected`・`TooLarge` は、サーバーが要求を処理しなかったことを意味しない
/// （`POST` の再試行は重複しうる。冪等にするのはアプリとサーバーの責務）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HttpRequestError {
    /// 送る前の検証（§4）で断った。通信していない。理由は固定の文字列。
    #[error("HTTP の要求が不正です: {0}")]
    InvalidRequest(&'static str),
    /// 接続・名前解決・TLS の失敗、応答の途中切れ。Web は CORS の拒否とリダイレクトも（区別できないため）。
    #[error("HTTP の通信に失敗しました")]
    Network,
    /// 期限を過ぎた。
    #[error("HTTP の通信が期限を過ぎました")]
    Timeout,
    /// 3xx を受けた（リダイレクトは追わない）。
    #[error("HTTP のリダイレクトは追いません")]
    Redirected,
    /// 応答の本文が上限（`MAX_BODY_BYTES`）を超えた。
    #[error("HTTP の応答が大きすぎます")]
    TooLarge,
    /// 非同期の入口の同時の要求が上限に達した。`poll` か `discard` で空ける。
    #[error("HTTP の要求が多すぎます")]
    Busy,
    /// 同期の入口がこのターゲットに無い（呼び出し側が固定の識別子を渡す）。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
    /// 結果が届かないまま失われた（固定の識別子）。
    #[error("HTTP の内部エラー: {0}")]
    Internal(&'static str),
}

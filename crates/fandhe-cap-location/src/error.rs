//! location の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ（Issue #1183）。
//! 表示文言は移行前の `DeviceError` と同じ書き出しで、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// location の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LocationError {
    /// `DeviceError::PermissionDenied` に相当する。
    #[error("権限が拒否されました: location")]
    PermissionDenied,
    /// `DeviceError::Internal` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// `DeviceError::Unsupported` に相当する。
    #[error("このプラットフォームでは未対応です: location")]
    Unsupported,
    /// `DeviceError::Disabled` に相当する。端末側（位置情報サービスの無効化）で機能が使えないとき。呼び出し側が固定の識別子を渡す。
    #[error("端末側で機能が無効化されています: {0}")]
    Disabled(&'static str),
    /// 1 回取得（`begin_location`）の期限（`LOCATION_TIMEOUT`）までに位置が届かなかった。Windows の測位 1 回の期限切れもこれになる。
    #[error("時間内に現在地を取得できませんでした")]
    Timeout,
    /// 1 回取得の要求が期限内で未回収のまま残っている（次の `begin_location` を断る）。
    #[error("現在地の取得はすでに進行中です")]
    Busy,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                LocationError::PermissionDenied,
                "権限が拒否されました: location",
            ),
            (
                LocationError::Internal("location"),
                "内部エラーが発生しました: location",
            ),
            (
                LocationError::Unsupported,
                "このプラットフォームでは未対応です: location",
            ),
            (
                LocationError::Disabled("location"),
                "端末側で機能が無効化されています: location",
            ),
            (
                LocationError::Timeout,
                "時間内に現在地を取得できませんでした",
            ),
            (LocationError::Busy, "現在地の取得はすでに進行中です"),
        ] {
            assert_eq!(e.to_string(), expected);
        }
        // 利用者にそのまま見せる文言なので、英字の識別子を含めない。
        for e in [LocationError::Timeout, LocationError::Busy] {
            assert!(!e.to_string().chars().any(|c| c.is_ascii_alphabetic()));
        }
    }
}

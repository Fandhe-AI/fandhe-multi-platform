//! bluetooth-le の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! OS の文言は持たず、識別子は呼び出し側が固定の `&'static str` で渡す（ログ・`Debug` に出さない契約）。

/// bluetooth-le の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BluetoothLeError {
    /// このプラットフォームでは未対応。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
    /// 権限が拒否された。
    #[error("権限が拒否されました: {0}")]
    PermissionDenied(&'static str),
    /// 操作がキャンセルされた。
    #[error("操作がキャンセルされました: {0}")]
    Cancelled(&'static str),
    /// 内部エラー。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// 端末側（OS の設定・電源）で機能が無効。
    #[error("端末側で機能が無効化されています: {0}")]
    Disabled(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                BluetoothLeError::Unsupported("bluetooth-le"),
                "このプラットフォームでは未対応です: bluetooth-le",
            ),
            (
                BluetoothLeError::PermissionDenied("bluetooth-le"),
                "権限が拒否されました: bluetooth-le",
            ),
            (
                BluetoothLeError::Cancelled("bluetooth-le"),
                "操作がキャンセルされました: bluetooth-le",
            ),
            (
                BluetoothLeError::Internal("bluetooth-le"),
                "内部エラーが発生しました: bluetooth-le",
            ),
            (
                BluetoothLeError::Disabled("bluetooth-le"),
                "端末側で機能が無効化されています: bluetooth-le",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

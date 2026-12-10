//! focus-mode-status の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言に OS の文言を持たない（ログ・`Debug` に出さない契約）。

/// focus-mode-status の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FocusModeStatusError {
    /// `DeviceError::Unsupported` に相当する。
    #[error("このプラットフォームでは未対応です: focus-mode-status")]
    Unsupported,
    /// `DeviceError::Internal` に相当する。
    #[error("内部エラーが発生しました: focus-mode-status")]
    Internal,
    /// 利用者が読み取りを許可していない（拒否・制限）。iOS だけが返す。
    #[error("許可されていません: focus-mode-status")]
    PermissionDenied,
    /// 許可ダイアログの応答待ち。iOS だけが返す。
    #[error("許可の応答を待っています: focus-mode-status")]
    AwaitingPermission,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                FocusModeStatusError::Unsupported,
                "このプラットフォームでは未対応です: focus-mode-status",
            ),
            (
                FocusModeStatusError::Internal,
                "内部エラーが発生しました: focus-mode-status",
            ),
            (
                FocusModeStatusError::PermissionDenied,
                "許可されていません: focus-mode-status",
            ),
            (
                FocusModeStatusError::AwaitingPermission,
                "許可の応答を待っています: focus-mode-status",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

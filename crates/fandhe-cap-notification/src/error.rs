//! notification の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言は移行前の `DeviceError` と同じ書き出しで、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// notification の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotificationError {
    /// `DeviceError::InvalidInput` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("入力が不正です: {0}")]
    InvalidInput(&'static str),
    /// `DeviceError::Unsupported` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
    /// `DeviceError::Internal` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// `DeviceError::PermissionDenied` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("権限が拒否されました: {0}")]
    PermissionDenied(&'static str),
    /// `DeviceError::Disabled` に相当する。OS 全体・グループポリシーで通知が無効なとき。呼び出し側が固定の識別子を渡す。
    #[error("端末側で機能が無効化されています: {0}")]
    Disabled(&'static str),
}

/// Windows のトーストの送り手で `ToastNotifier::Setting()` を読んだ結果を、送ってよいかへ写す。
/// - `None`（読めなかった）: 止めない。パッケージ ID の無い送り手は 1 度送るまで読めないため
///   （Windows Community Toolkit の `ToastNotifierCompat.Setting`）
/// - `Some(code)`: `NotificationSetting` の値（0=Enabled, 1=DisabledForApplication, 2=DisabledForUser,
///   3=DisabledByGroupPolicy, 4=DisabledByManifest）。未知の値は `Internal(internal)`
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn toast_setting_result(
    read: Option<i32>,
    feature: &'static str,
    internal: &'static str,
) -> Result<(), NotificationError> {
    match read {
        None | Some(0) => Ok(()),
        Some(1) => Err(NotificationError::PermissionDenied(feature)),
        Some(2 | 3) => Err(NotificationError::Disabled(feature)),
        Some(4) => Err(NotificationError::Unsupported(feature)),
        Some(_) => Err(NotificationError::Internal(internal)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                NotificationError::InvalidInput("notification"),
                "入力が不正です: notification",
            ),
            (
                NotificationError::Unsupported("notification"),
                "このプラットフォームでは未対応です: notification",
            ),
            (
                NotificationError::Internal("notification"),
                "内部エラーが発生しました: notification",
            ),
            (
                NotificationError::PermissionDenied("notification"),
                "権限が拒否されました: notification",
            ),
            (
                NotificationError::Disabled("notification"),
                "端末側で機能が無効化されています: notification",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }

    fn setting(read: Option<i32>) -> Result<(), NotificationError> {
        toast_setting_result(read, "notification", "notification setting")
    }

    #[test]
    fn unreadable_toast_setting_does_not_block_sending() {
        assert_eq!(setting(None), Ok(()));
    }

    #[test]
    fn toast_setting_values_map_to_errors() {
        assert_eq!(setting(Some(0)), Ok(()));
        assert_eq!(
            setting(Some(1)),
            Err(NotificationError::PermissionDenied("notification"))
        );
        assert_eq!(
            setting(Some(2)),
            Err(NotificationError::Disabled("notification"))
        );
        assert_eq!(
            setting(Some(3)),
            Err(NotificationError::Disabled("notification"))
        );
        assert_eq!(
            setting(Some(4)),
            Err(NotificationError::Unsupported("notification"))
        );
        assert_eq!(
            setting(Some(99)),
            Err(NotificationError::Internal("notification setting"))
        );
    }
}

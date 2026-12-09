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

/// ID の無い送り手が 1 度も送らずに `ToastNotifier::Setting()` を読んだときの HRESULT
/// （`HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`、「要素が見つかりません」）。
pub(crate) const SETTING_NOT_YET_SENT: i32 = 0x8007_0490_u32 as i32;

/// Windows のトーストの送り手で `ToastNotifier::Setting()` を読んだ結果を、送ってよいかへ写す。
/// - `Ok(code)`: `NotificationSetting` の値（0=Enabled, 1=DisabledForApplication, 2=DisabledForUser,
///   3=DisabledByGroupPolicy, 4=DisabledByManifest）。未知の値は `Internal(internal)`
/// - `Err(hresult)`: パッケージ ID が無く [`SETTING_NOT_YET_SENT`] のときだけ止めない（ID の無い送り手は
///   1 度送るまで読めない。Windows Community Toolkit の `ToastNotifierCompat.Setting`）。他は `Internal(internal)`
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn toast_setting_result(
    read: Result<i32, i32>,
    packaged: bool,
    feature: &'static str,
    internal: &'static str,
) -> Result<(), NotificationError> {
    match read {
        Err(SETTING_NOT_YET_SENT) if !packaged => Ok(()),
        Ok(0) => Ok(()),
        Ok(1) => Err(NotificationError::PermissionDenied(feature)),
        Ok(2 | 3) => Err(NotificationError::Disabled(feature)),
        Ok(4) => Err(NotificationError::Unsupported(feature)),
        Ok(_) | Err(_) => Err(NotificationError::Internal(internal)),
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

    fn setting(read: Result<i32, i32>, packaged: bool) -> Result<(), NotificationError> {
        toast_setting_result(read, packaged, "notification", "notification setting")
    }

    const INTERNAL: Result<(), NotificationError> =
        Err(NotificationError::Internal("notification setting"));

    #[test]
    fn not_yet_sent_setting_error_does_not_block_unpackaged_sender() {
        assert_eq!(setting(Err(SETTING_NOT_YET_SENT), false), Ok(()));
    }

    #[test]
    fn other_setting_read_errors_stop_sending() {
        assert_eq!(setting(Err(SETTING_NOT_YET_SENT), true), INTERNAL);
        // E_ACCESSDENIED・E_FAIL は止める
        assert_eq!(setting(Err(0x8007_0005_u32 as i32), false), INTERNAL);
        assert_eq!(setting(Err(0x8000_4005_u32 as i32), false), INTERNAL);
    }

    #[test]
    fn toast_setting_values_map_to_errors() {
        assert_eq!(setting(Ok(0), false), Ok(()));
        assert_eq!(
            setting(Ok(1), false),
            Err(NotificationError::PermissionDenied("notification"))
        );
        assert_eq!(
            setting(Ok(2), false),
            Err(NotificationError::Disabled("notification"))
        );
        assert_eq!(
            setting(Ok(3), false),
            Err(NotificationError::Disabled("notification"))
        );
        assert_eq!(
            setting(Ok(4), false),
            Err(NotificationError::Unsupported("notification"))
        );
        assert_eq!(
            setting(Ok(99), false),
            Err(NotificationError::Internal("notification setting"))
        );
    }
}

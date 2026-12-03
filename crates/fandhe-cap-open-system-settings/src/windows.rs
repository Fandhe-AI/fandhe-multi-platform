//! Windows 向け「OS の設定画面を開く」の実装（親 #171、Issue #798）。`driver.rs` の
//! Windows 経路（dispatch）から呼ばれる。契約は `crate::contract`。
//!
//! 通知は固定の `ms-settings:notifications` を `ShellExecuteW`（Windows 共通層の
//! `fandhe_platform_windows::open_url`）で開き、戻り値をそのまま写す。自アプリの設定（`ms-settings:appsfeatures-app?<PFN>`）は
//! パッケージ ファミリー名（PFN）が要る。実行時に OS へ聞き、パッケージ ID が無ければ（素の exe）頁を開かずに
//! `PageUnavailable` を返す（別の頁で代わりに開かない）。渡す URI は定数と OS が返した PFN だけで作り、外から URI を
//! 受ける経路は作らない。
//!
//! 写像は純関数 [`uri_for`] / [`outcome_from_shell`] に置き、ホストでもテストできるよう
//! モジュールは `cfg(any(windows, test))`。
//!
//! # 既知の天井
//!
//! - 戻り値 `> 32` は「OS が受け付けた」だけで、設定画面が出たかは不明（`HandedOff`）
//! - `ms-settings:` の頁の有無は Windows の版・SKU で変わる（公式）
//! - 関連付けが無くても「アプリを選ぶ」が出て `> 32` になりうる
//!
//! いずれも Windows 実機確認（#795）で見る。

use crate::contract::{OpenSettingsOutcome, SettingsPage};
use crate::error::OpenSystemSettingsError;

// Windows では共通層の定義を使い、ホストのテストでも写像を検証できるようそれ以外の OS では同じ値
// （`ShellExecuteW` の公式の表）を置く。
#[cfg(target_os = "windows")]
use fandhe_platform_windows::SE_ERR_NOASSOC;
#[cfg(not(target_os = "windows"))]
const SE_ERR_NOASSOC: isize = 31;

/// 通知の設定の URI。固定値で、外から URI を受ける経路は作らない。
const NOTIFICATIONS_URI: &str = "ms-settings:notifications";

/// 自アプリの設定の URI の頭。後ろに自アプリの PFN を付ける。
const APP_SETTINGS_URI: &str = "ms-settings:appsfeatures-app?";

/// 頁に対応する URI。自アプリの設定は、PFN が無い（パッケージ ID が無い）と開けないため `None`。
pub(crate) fn uri_for(page: SettingsPage, family_name: Option<&str>) -> Option<String> {
    match page {
        SettingsPage::AppSettings => family_name.map(|name| format!("{APP_SETTINGS_URI}{name}")),
        SettingsPage::Notifications => Some(NOTIFICATIONS_URI.to_owned()),
    }
}

/// `ShellExecuteW` の戻り値 → 結果の写像。`> 32` が受理、31 が関連付け無し、それ以外は失敗。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn outcome_from_shell(
    code: isize,
) -> Result<OpenSettingsOutcome, OpenSystemSettingsError> {
    match code {
        c if c > 32 => Ok(OpenSettingsOutcome::HandedOff),
        SE_ERR_NOASSOC => Ok(OpenSettingsOutcome::NotOpened),
        _ => Err(OpenSystemSettingsError::Internal("open settings shell")),
    }
}

#[cfg(target_os = "windows")]
struct WindowsOpenSystemSettings;

#[cfg(target_os = "windows")]
impl crate::contract::OpenSystemSettings for WindowsOpenSystemSettings {
    fn open(&self, page: SettingsPage) -> Result<OpenSettingsOutcome, OpenSystemSettingsError> {
        let family_name = match page {
            SettingsPage::AppSettings => fandhe_platform_windows::package_family_name()
                .map_err(|_| OpenSystemSettingsError::Internal("open settings package"))?,
            SettingsPage::Notifications => None,
        };
        match uri_for(page, family_name.as_deref()) {
            None => Ok(OpenSettingsOutcome::PageUnavailable),
            Some(uri) => outcome_from_shell(fandhe_platform_windows::open_url(&uri)),
        }
    }
}

/// Windows の `OpenSystemSettings` 実装を返す（`driver.rs` の dispatch から呼ばれる）。
#[cfg(target_os = "windows")]
pub(crate) fn implementation() -> Box<dyn crate::contract::OpenSystemSettings> {
    Box::new(WindowsOpenSystemSettings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_settings_needs_package_identity_and_notifications_does_not() {
        assert_eq!(uri_for(SettingsPage::AppSettings, None), None);
        assert_eq!(
            uri_for(SettingsPage::AppSettings, Some("App_8wekyb3d8bbwe")).as_deref(),
            Some("ms-settings:appsfeatures-app?App_8wekyb3d8bbwe")
        );
        assert_eq!(
            uri_for(SettingsPage::Notifications, None).as_deref(),
            Some("ms-settings:notifications")
        );
    }

    /// テストの実行ファイルは素の exe なので、設定アプリを開かずに非対応を返す。
    #[cfg(target_os = "windows")]
    #[test]
    fn app_settings_is_unavailable_without_package_identity() {
        assert_eq!(
            implementation().open(SettingsPage::AppSettings),
            Ok(OpenSettingsOutcome::PageUnavailable)
        );
    }

    #[test]
    fn shell_code_table() {
        assert_eq!(
            outcome_from_shell(33).unwrap(),
            OpenSettingsOutcome::HandedOff
        );
        assert_eq!(
            outcome_from_shell(31).unwrap(),
            OpenSettingsOutcome::NotOpened
        );
        for c in [0, 2, 5, 32, -1, isize::MIN] {
            assert!(outcome_from_shell(c).is_err(), "{c}");
        }
    }
}

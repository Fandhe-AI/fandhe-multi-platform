//! app-shortcuts の Web（wasm32）実装（#1519 で `fandhe-web-dom` の `url_scheme` から移した。契約は `contract` の「Web（wasm32）」）。
//!
//! 項目は Web App Manifest の `shortcuts` の静的宣言（今は `fandhe-web-dom` の基礎 manifest）で、`url` を url-scheme の
//! 受け口（クエリ `url`）へ向ける。新しい受信経路は持たない。項目が出たかは検知できないため `Installed` にはせず、
//! 成功側は `Declared` 止まり。ブラウザの API を呼ばず副作用が無いので、呼ぶたびに同じ判定をする。
//! 画面の型には触れない（画面の区分への写しは `driver`）。
//!
//! 守らない範囲: 未インストール PWA・Firefox / Safari での非表示、他ページからの同一 URL との区別。

use crate::contract::Registration;
use crate::error::AppShortcutsError;

/// secure context と manifest の有無を結果へ写す純関数。
/// 非 secure は PWA を入れられないので `Unsupported`、manifest 欠落は構成の不備なので `Internal`。どちらも成功にしない。
pub(crate) fn classify(
    secure: bool,
    has_manifest: bool,
) -> Result<Registration, AppShortcutsError> {
    if !secure {
        Err(AppShortcutsError::Unsupported("app_shortcuts"))
    } else if !has_manifest {
        Err(AppShortcutsError::Internal("app_shortcuts manifest"))
    } else {
        Ok(Registration::Declared)
    }
}

#[cfg(target_arch = "wasm32")]
struct WebAppShortcuts;

#[cfg(target_arch = "wasm32")]
impl crate::contract::AppShortcuts for WebAppShortcuts {
    /// `spec` はブラウザへ渡さず、manifest の宣言との一致も照合しない（検査は入口の wrapper が先に通す）。
    fn install(
        &self,
        _spec: &crate::contract::ShortcutSpec<'_>,
    ) -> Result<Registration, AppShortcutsError> {
        let (secure, has_manifest) = web_sys::window()
            .map(|w| {
                let has = w
                    .document()
                    .and_then(|d| d.query_selector("link[rel=manifest]").ok().flatten())
                    .is_some();
                (w.is_secure_context(), has)
            })
            .unwrap_or((false, false));
        classify(secure, has_manifest)
    }
}

/// Web の実装を返す（`driver::platform_app_shortcuts` の wasm32 分岐）。
#[cfg(target_arch = "wasm32")]
pub(crate) fn implementation() -> &'static dyn crate::contract::AppShortcuts {
    &WebAppShortcuts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_never_claims_without_prerequisites() {
        assert!(matches!(
            classify(false, true),
            Err(AppShortcutsError::Unsupported(_))
        ));
        assert!(matches!(
            classify(true, false),
            Err(AppShortcutsError::Internal(_))
        ));
        assert_eq!(classify(true, true), Ok(Registration::Declared));
    }
}

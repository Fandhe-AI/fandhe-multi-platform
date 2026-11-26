//! 型サンプル「カスタム URL scheme」画面のショートカットの状態（親 #1116、Issue #1219）。
//!
//! 受信と登録は `fandhe-cap-url-scheme` の wasm32 版 `driver::url_scheme_show_effect` へ移した（#1519）。ここに残るのは
//! app-shortcuts の Web の部分で、app-shortcuts の機能 crate へ移すまで置く。2 つの effect の合成は `demo` が持つ。
//!
//! - ショートカット: manifest の `shortcuts`（`web/manifest.webmanifest`）で宣言し、`url` を url-scheme の
//!   受け口（`?screen=url_scheme_show&url=`）へ向ける。新しい受信経路は持たない。項目が出たかは
//!   検知できないため `Installed` にはせず、読み込み時に 1 回 `Declared` / `Unsupported` / `Failed` を注入する。
//!   守らない範囲: 未インストール PWA・Firefox / Safari での非表示、他ページからの同一 URL との区別

use fandhe_core::screens::url_scheme_show::ShortcutStatus;

/// ショートカット宣言の状態を画面区分へ写す純関数。
/// 表示は検知できないので成功側は `Declared` 止まり。非 secure は PWA を入れられず、
/// manifest 欠落は構成の不備なので、どちらも成功にしない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn classify_shortcut(secure: bool, has_manifest: bool) -> ShortcutStatus {
    if !secure {
        ShortcutStatus::Unsupported
    } else if !has_manifest {
        ShortcutStatus::Failed
    } else {
        ShortcutStatus::Declared
    }
}

/// ショートカットの状態を未注入のときに 1 回だけ注入する effect（`demo` が url-scheme の effect と合成する）。
#[cfg(target_arch = "wasm32")]
pub fn shortcut_status_effect(
    state: &fandhe_core::screens::url_scheme_show::UrlSchemeShowState,
    applier: &crate::mount::Applier<fandhe_core::screens::url_scheme_show::UrlSchemeShowState>,
) {
    use fandhe_core::screens::url_scheme_show::apply_shortcut_status;

    if state.shortcut_status() != ShortcutStatus::Unread {
        return;
    }
    let (secure, has_manifest) = web_sys::window()
        .map(|w| {
            let has = w
                .document()
                .and_then(|d| d.query_selector("link[rel=manifest]").ok().flatten())
                .is_some();
            (w.is_secure_context(), has)
        })
        .unwrap_or((false, false));
    let st = classify_shortcut(secure, has_manifest);
    applier.apply(move |s| apply_shortcut_status(s, st));
}

#[cfg(test)]
mod tests {
    use fandhe_platform_web::query_param_bytes;

    use super::*;

    #[test]
    fn classify_shortcut_never_claims_without_prerequisites() {
        assert_eq!(classify_shortcut(false, true), ShortcutStatus::Unsupported);
        assert_eq!(classify_shortcut(true, false), ShortcutStatus::Failed);
        assert_eq!(classify_shortcut(true, true), ShortcutStatus::Declared);
    }

    #[test]
    fn manifest_shortcut_matches_core_constants() {
        use fandhe_core::screens::url_scheme_show::{SHORTCUT_TITLE, WEB_SHORTCUT_URL};
        let m = include_str!("../web/manifest.webmanifest");
        assert!(m.contains(&format!("\"name\": \"{SHORTCUT_TITLE}\"")));
        let url = m
            .lines()
            .find_map(|l| l.trim().strip_prefix("\"url\": \""))
            .and_then(|l| l.strip_suffix('"'))
            .expect("shortcuts.url");
        let q = &url[url.find('?').unwrap()..];
        let raw = query_param_bytes(q, "url").unwrap();
        assert_eq!(raw, WEB_SHORTCUT_URL.as_bytes());
        fandhe_device::url_scheme::validate_url(
            std::str::from_utf8(&raw).unwrap(),
            fandhe_device::url_scheme::WEB_SCHEME,
        )
        .unwrap();
    }
}

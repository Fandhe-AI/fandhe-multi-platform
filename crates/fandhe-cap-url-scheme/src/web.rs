//! url-scheme の Web（wasm32）実装（#1519 で `fandhe-web-dom` の `url_scheme` から移した。契約は `contract` の「Web（wasm32）」）。
//!
//! - 受信: `web+fandhe` のハンドラや manifest の `shortcuts` が自ページを開き直すと、URL はクエリ `url` に載る。
//!   公開入口（[`WebUrlScheme`]）と DOM 出力の画面（`driver` の wasm32 版 effect）の先に呼ばれた方が [`snapshot`] で 1 回だけ読み、
//!   受け口を共有する（ポーリング不要）。検査を通ったものだけ表示し、弾いたものは件数のみ
//! - 登録: DOM 出力の画面のボタンだけが持つ（[`try_register`]）。`navigator.registerProtocolHandler("web+fandhe", <自オリジンの URL>)`。
//!   `Ok` は「登録を要求した」まで。ブラウザの確認結果は検知できない
//!
//! URL・例外の中身は `console` へ出さない（security.md A09）。受信時刻は `Date.now()`（wasm32 では `SystemTime::now()` が panic する）。

use fandhe_core::screens::url_scheme_show::{ActionFailure, ActionOutcome};

use crate::contract::{UrlInbox, WEB_SCHEME};

/// 登録時に付ける画面指定とクエリ。`%s` はブラウザが URL エンコードして埋める。
const HANDLER_QUERY: &str = "?screen=url_scheme_show&url=%s";

/// 非 secure context のときの案内。
const INSECURE: &str = "https（または localhost）のページでのみ登録できます";

/// 登録呼び出しが例外になったときの固定文言。
const THREW: &str = "ブラウザが登録を受け付けませんでした";

/// 登録 API の有無・secure context・例外の有無を画面結果へ写す純関数。
/// insecure では関数自体が露出しないため、`Unsupported` と区別するよう secure を先に見る。
pub(crate) fn classify_register(
    has_fn: bool,
    secure: bool,
    threw: bool,
) -> Result<ActionOutcome, ActionFailure> {
    if !secure {
        return Err(ActionFailure::Failed(INSECURE.to_string()));
    }
    if !has_fn {
        return Err(ActionFailure::Unsupported);
    }
    if threw {
        return Err(ActionFailure::Failed(THREW.to_string()));
    }
    Ok(ActionOutcome::AwaitingConfirmation)
}

/// クエリ文字列（`location.search`）の `url` を受け口へ通す純関数。`url` が無ければ受信として数えない。
/// UrlSearchParams は不正 UTF-8 を U+FFFD へ置換して検査をすり抜けるため使わず、置換なしで復号する。
pub(crate) fn ingest_search(inbox: &UrlInbox, search: &str, now_unix_ms: u64) {
    if let Some(raw) = fandhe_platform_web::query_param_bytes(search, "url") {
        // 弾いた場合も件数へ反映済みのため結果は捨てる。
        let _ = inbox.receive_bytes(Some(&raw), WEB_SCHEME, now_unix_ms);
    }
}

/// 自オリジン + 現在のパスからハンドラ URL を組み立てる（外部入力は混ぜない）。
pub(crate) fn handler_url(origin: &str, pathname: &str) -> String {
    format!("{origin}{pathname}{HANDLER_QUERY}")
}

#[cfg(target_arch = "wasm32")]
pub(crate) use wasm::{WebUrlScheme, snapshot, try_register};

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::sync::Once;

    use fandhe_core::screens::url_scheme_show::{ActionFailure, ActionOutcome};
    use js_sys::{Function, Reflect};
    use wasm_bindgen::JsValue;

    use super::{classify_register, handler_url, ingest_search};
    use crate::contract::{InboxSnapshot, UrlInbox, UrlScheme, WEB_SCHEME};
    use crate::error::UrlSchemeError;

    /// 公開入口と DOM 出力の画面が共有する受け口（起動時の URL はページに 1 つ）。
    static INBOX: UrlInbox = UrlInbox::new();
    static INGEST: Once = Once::new();

    /// 起動時のクエリ `url` を 1 回だけ受け口へ通してから、受信状態を返す。
    pub(crate) fn snapshot() -> InboxSnapshot {
        INGEST.call_once(|| {
            let Some(window) = web_sys::window() else {
                return;
            };
            let Ok(search) = window.location().search() else {
                return;
            };
            ingest_search(&INBOX, &search, js_sys::Date::now() as u64);
        });
        INBOX.snapshot()
    }

    /// `platform_url_scheme()` の wasm32 分岐が返す実装。クエリの受け取りはどのブラウザでもできるので常に `Ok`。
    pub(crate) struct WebUrlScheme;

    impl UrlScheme for WebUrlScheme {
        fn snapshot(&self) -> Result<InboxSnapshot, UrlSchemeError> {
            Ok(snapshot())
        }
    }

    /// `registerProtocolHandler` を呼ぶ（DOM 出力の画面の登録ボタンから）。
    pub(crate) fn try_register() -> Result<ActionOutcome, ActionFailure> {
        let Some(window) = web_sys::window() else {
            return classify_register(false, false, false);
        };
        let secure = window.is_secure_context();
        let nav: JsValue = window.navigator().into();
        let f = Reflect::get(&nav, &JsValue::from_str("registerProtocolHandler"))
            .ok()
            .filter(|v| v.is_function());
        let Some(f) = f else {
            return classify_register(false, secure, false);
        };
        let loc = window.location();
        let url = handler_url(
            &loc.origin().unwrap_or_default(),
            &loc.pathname().unwrap_or_default(),
        );
        let threw = Function::from(f)
            .call2(
                &nav,
                &JsValue::from_str(WEB_SCHEME),
                &JsValue::from_str(&url),
            )
            .is_err();
        classify_register(true, secure, threw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_covers_four_cases() {
        assert_eq!(
            classify_register(false, true, false),
            Err(ActionFailure::Unsupported)
        );
        assert!(matches!(
            classify_register(false, false, false),
            Err(ActionFailure::Failed(_))
        ));
        assert!(matches!(
            classify_register(true, true, true),
            Err(ActionFailure::Failed(_))
        ));
        assert_eq!(
            classify_register(true, true, false),
            Ok(ActionOutcome::AwaitingConfirmation)
        );
    }

    /// 起動時のクエリの読み方（`url` が無ければ数えない・置換なしで復号して検査に通す）を固める。
    #[test]
    fn ingest_search_counts_only_url_and_rejects_invalid_bytes() {
        let inbox = UrlInbox::new();
        ingest_search(&inbox, "?screen=url_scheme_show", 1);
        assert_eq!(inbox.snapshot().seq, 0);

        ingest_search(
            &inbox,
            "?screen=url_scheme_show&url=web%2Bfandhe%3A%2F%2Fa%2Fb",
            2,
        );
        let snap = inbox.snapshot();
        assert_eq!((snap.seq, snap.rejected), (1, 0));
        let last = snap.last.expect("受け取った URL");
        assert_eq!(
            (last.url.as_str(), last.received_at_unix_ms),
            ("web+fandhe://a/b", 2)
        );

        // 不正 UTF-8・scheme 違いは弾いて件数だけ数え、最新の 1 件は残る。
        ingest_search(&inbox, "?url=web%2Bfandhe%3A%2F%2F%FF", 3);
        ingest_search(&inbox, "?url=https%3A%2F%2Fx", 4);
        let snap = inbox.snapshot();
        assert_eq!((snap.seq, snap.rejected), (3, 2));
        assert_eq!(snap.last.expect("前の 1 件").url, "web+fandhe://a/b");
    }

    #[test]
    fn handler_url_has_placeholder_and_screen() {
        let u = handler_url("https://a.example", "/app/");
        assert_eq!(u, "https://a.example/app/?screen=url_scheme_show&url=%s");
    }
}

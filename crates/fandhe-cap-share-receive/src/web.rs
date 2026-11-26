//! share-receive の Web（wasm32）実装（#1519 で `fandhe-web-dom` の `share_receive` から移した。契約は crate doc の「Web（wasm32）」）。
//!
//! - 受け方: manifest の `share_target`（本 crate の `web.manifest`、`cargo fandhe gen --os web` が足す。`method: GET`、Service Worker なし）。
//!   インストール済み PWA が共有先に選ばれると、ブラウザが共有内容をクエリ `share_text` / `share_url` に載せて自ページを開く。
//!   公開入口（[`WebShareReceive`]）と DOM 出力の画面（`driver` の wasm32 版 effect）の先に呼ばれた方が [`snapshot`] で 1 回だけ読み、
//!   受け口を共有する。読んだら `history.replaceState` で共有パラメーターを消す（消した後の URL は先に読んだ側が決める）
//! - 範囲: テキスト 1 件（URL もテキストとして扱う）。件名・画像・ファイル・複数件は扱わない
//! - `share_target` には機能検出 API が無く、共有先になれるかは判定できない。「使えます」とは表示しない
//!
//! 守る範囲: 1 プロセス内の検査と最新 1 件の保持、嘘の成功の禁止（secure context 外は未対応）。
//! 守らない範囲: Chromium 以外・未インストール PWA・複数タブ・POST やファイル共有、
//! GET の性質で本文が配信サーバーのアクセスログに残りうること。
//!
//! 本文・例外の中身は `console` へ出さない（security.md A09）。受信時刻は `Date.now()`（wasm32 では `SystemTime::now()` が panic する）。

use crate::ShareInbox;

/// manifest の `share_target.params.text` に対応するクエリ名。manifest とテストで一致を確かめる。
const SHARE_TEXT_PARAM: &str = "share_text";

/// manifest の `share_target.params.url` に対応するクエリ名（url-scheme の `url` とは別名）。
const SHARE_URL_PARAM: &str = "share_url";

/// `needle` が `hay` の部分列（連続したバイト列）として含まれるか。
fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// クエリから共有テキストの生バイト列を選ぶ純関数。
/// どちらのキーも無ければ `None`（通常起動。受信として数えない）。値は置換なしでデコードし、
/// 不正 UTF-8 は受け口（`receive_bytes`）に拒否させる。上限もここでは切り詰めない。
fn shared_payload(search: &str) -> Option<Vec<u8>> {
    let text = fandhe_platform_web::query_param_bytes(search, SHARE_TEXT_PARAM);
    let url = fandhe_platform_web::query_param_bytes(search, SHARE_URL_PARAM);
    if text.is_none() && url.is_none() {
        return None;
    }
    let text = text.unwrap_or_default();
    let url = url.unwrap_or_default();
    Some(match (text.is_empty(), url.is_empty()) {
        (false, false) if contains_bytes(&text, &url) => text,
        (false, false) => {
            let mut v = text;
            v.push(b'\n');
            v.extend_from_slice(&url);
            v
        }
        (false, true) => text,
        (true, false) => url,
        (true, true) => Vec::new(),
    })
}

/// クエリ（`location.search`）の共有パラメーターを受け口へ通す純関数。どちらのキーも無ければ数えず `false`
/// （履歴も書き換えない）。弾いた場合も件数へ反映済みのため検査の結果は捨て、読んだことだけを返す。
pub(crate) fn ingest_search(inbox: &ShareInbox, search: &str, now_unix_ms: u64) -> bool {
    let Some(raw) = shared_payload(search) else {
        return false;
    };
    let _ = inbox.receive_bytes(Some(&raw), now_unix_ms);
    true
}

/// DOM 出力の画面が読んだときの書き換え先（パス + 固定の画面指定。移す前と同じ）。受信値は混ぜない。
pub(crate) fn cleaned_url(pathname: &str, _search: &str, _hash: &str) -> String {
    format!("{pathname}?screen=share_receive_show")
}

/// 公開入口が読んだときの書き換え先。`share_text`・`share_url` だけを外し、残りのクエリと `#` 以降は保つ。
pub(crate) fn kept_url(pathname: &str, search: &str, hash: &str) -> String {
    let q = search.strip_prefix('?').unwrap_or(search);
    let kept: Vec<&str> = q
        .split('&')
        .filter(|kv| {
            let k = kv.split_once('=').map_or(*kv, |(k, _)| k);
            !kv.is_empty() && k != SHARE_TEXT_PARAM && k != SHARE_URL_PARAM
        })
        .collect();
    let query = if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    };
    format!("{pathname}{query}{hash}")
}

#[cfg(target_arch = "wasm32")]
pub(crate) use wasm::{WebShareReceive, snapshot};

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::sync::Once;

    use wasm_bindgen::JsValue;

    use super::{ingest_search, kept_url};
    use crate::{ShareInbox, ShareReceive, ShareReceiveError, ShareSnapshot};

    /// 公開入口と DOM 出力の画面が共有する受け口（起動時の URL はページに 1 つ）。
    static INBOX: ShareInbox = ShareInbox::new();
    static INGEST: Once = Once::new();

    /// secure context 外は `Err(Unsupported)`（PWA を入れられず共有先になれない。クエリも読まない）。
    /// それ以外は起動時のクエリを 1 回だけ受け口へ通し、読んだら履歴を `after(pathname, search, hash)` へ置き換えてから受信状態を返す。
    pub(crate) fn snapshot(
        after: fn(&str, &str, &str) -> String,
    ) -> Result<ShareSnapshot, ShareReceiveError> {
        let Some(window) = web_sys::window().filter(|w| w.is_secure_context()) else {
            return Err(ShareReceiveError::Unsupported);
        };
        INGEST.call_once(|| {
            let location = window.location();
            let Ok(search) = location.search() else {
                return;
            };
            // 受信時刻は表示用で経過時間には使わないため壁時計でよい。
            if !ingest_search(&INBOX, &search, js_sys::Date::now() as u64) {
                return;
            }
            let url = after(
                &location.pathname().unwrap_or_default(),
                &search,
                &location.hash().unwrap_or_default(),
            );
            if let Ok(history) = window.history() {
                // 失敗しても受信には影響させない。
                let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&url));
            }
        });
        Ok(INBOX.snapshot())
    }

    /// `platform_share_receive()` の wasm32 分岐が返す実装。
    pub(crate) struct WebShareReceive;

    impl ShareReceive for WebShareReceive {
        fn snapshot(&self) -> Result<ShareSnapshot, ShareReceiveError> {
            snapshot(kept_url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_TEXT_BYTES;

    #[test]
    fn no_keys_is_none() {
        assert_eq!(shared_payload(""), None);
        assert_eq!(shared_payload("?screen=share_receive_show"), None);
    }

    #[test]
    fn text_or_url_alone() {
        assert_eq!(shared_payload("?share_text=hi").unwrap(), b"hi");
        assert_eq!(
            shared_payload("?share_url=https%3A%2F%2Fa.b").unwrap(),
            b"https://a.b"
        );
    }

    #[test]
    fn both_contained_or_joined() {
        let q = "?share_text=see%20https%3A%2F%2Fa.b&share_url=https%3A%2F%2Fa.b";
        assert_eq!(shared_payload(q).unwrap(), b"see https://a.b");
        let q = "?share_text=hello&share_url=https%3A%2F%2Fa.b";
        assert_eq!(shared_payload(q).unwrap(), b"hello\nhttps://a.b");
    }

    #[test]
    fn empty_text_falls_back_to_url_and_all_empty_is_some_empty() {
        assert_eq!(shared_payload("?share_text=&share_url=x").unwrap(), b"x");
        assert_eq!(
            shared_payload("?share_text=&share_url=").unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn plus_and_percent20_become_space() {
        assert_eq!(shared_payload("?share_text=a+b%20c").unwrap(), b"a b c");
    }

    #[test]
    fn invalid_utf8_and_nul_are_rejected_by_inbox() {
        let inbox = ShareInbox::new();
        let raw = shared_payload("?share_text=%FF").unwrap();
        assert_eq!(raw, vec![0xFF]);
        assert!(inbox.receive_bytes(Some(&raw), 1).is_err());
        let raw = shared_payload("?share_text=a%00b").unwrap();
        assert!(inbox.receive_bytes(Some(&raw), 2).is_err());
        let snap = inbox.snapshot();
        assert_eq!(snap.rejected, 2);
        assert!(snap.last.is_none());
    }

    #[test]
    fn over_limit_is_rejected_after_join() {
        let text = "a".repeat(MAX_TEXT_BYTES - 1);
        let q = format!("?share_text={text}&share_url=zz");
        let raw = shared_payload(&q).unwrap();
        assert_eq!(raw.len(), MAX_TEXT_BYTES + 2);
        let inbox = ShareInbox::new();
        assert!(inbox.receive_bytes(Some(&raw), 1).is_err());
        assert_eq!(inbox.snapshot().rejected, 1);
    }

    /// 読み込み時の流れ（キーが無ければ数えない・あれば 1 件として検査に通す）を固める。
    #[test]
    fn ingest_search_counts_only_share_keys() {
        let inbox = ShareInbox::new();
        assert!(!ingest_search(&inbox, "?screen=share_receive_show", 1));
        assert_eq!(inbox.snapshot().seq, 0);

        assert!(ingest_search(
            &inbox,
            "?share_text=hi&share_url=https%3A%2F%2Fa.b",
            2
        ));
        let snap = inbox.snapshot();
        assert_eq!((snap.seq, snap.rejected), (1, 0));
        let last = snap.last.expect("受け取ったテキスト");
        assert_eq!(
            (last.text.as_str(), last.received_at_unix_ms),
            ("hi\nhttps://a.b", 2)
        );

        // 空・不正 UTF-8 は読んだ扱い（履歴を消す）で、件数だけ数えて最新の 1 件は残す。
        assert!(ingest_search(&inbox, "?share_text=", 3));
        assert!(ingest_search(&inbox, "?share_text=%FF", 4));
        let snap = inbox.snapshot();
        assert_eq!((snap.seq, snap.rejected), (3, 2));
        assert_eq!(snap.last.expect("前の 1 件").text, "hi\nhttps://a.b");
    }

    #[test]
    fn cleaned_url_has_no_input() {
        assert_eq!(
            cleaned_url("/app/", "?share_text=x&a=1", "#h"),
            "/app/?screen=share_receive_show"
        );
    }

    #[test]
    fn kept_url_drops_only_share_params() {
        assert_eq!(
            kept_url("/app/", "?a=1&share_text=x&b&share_url=y", "#h"),
            "/app/?a=1&b#h"
        );
        assert_eq!(kept_url("/", "?share_text=x&share_url=y", ""), "/");
        // 似た名前のキーは外さない。
        assert_eq!(kept_url("/", "?share_textx=1", ""), "/?share_textx=1");
    }

    #[test]
    fn manifest_declares_get_share_target() {
        // share_target は機能の宣言（fandhe-cap-share-receive の web.manifest）にある（#1238）。
        let m = include_str!("../Cargo.toml");
        let section = m
            .split("[package.metadata.fandhe.web.manifest.share_target]")
            .nth(1)
            .expect("share_target の宣言")
            .split("\n[")
            .next()
            .unwrap();
        assert!(section.contains("method = \"GET\""));
        assert!(section.contains(&format!("text = \"{SHARE_TEXT_PARAM}\"")));
        assert!(section.contains(&format!("url = \"{SHARE_URL_PARAM}\"")));
        let action = section
            .lines()
            .find_map(|l| l.trim().strip_prefix("action = \""))
            .expect("share_target.action");
        assert!(!action.contains('?'));
    }
}

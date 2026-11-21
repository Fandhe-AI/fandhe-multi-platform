//! `fandhe_core::screens::http_fetch`（Issue #748）の effect ドライバ。画面の
//! `FetchPhase::Requested` を観測し、`crate::contract::UreqHttp` で
//! ローカル検証用ダミー API を別スレッドから取得、`CompletionSender` 経由で
//! `mark_loading` / `finish_fetch` を送る（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画
//! から `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//!
//! 画面の状態型を参照してよいのは本モジュールだけ（契約は `crate::contract`）。
//!
//! wasm32 では、同名の `http_fetch_effect`（`fandhe_platform_web::Applier` 版）が `crate::web::fetch_once`
//! （状態型に依存しない fetch の口）を呼んで結果を書き戻す。画面の状態の観測と反映だけを本モジュールが持つ。
//!
//! # 二重起動防止（wasm32）
//!
//! `Applier::apply` は effect 実行中（`state` が借用中）の同期呼び出しをマイクロタスクへ退避する。
//! `Requested` を見たらまず `spawn_local` へ丸ごと逃がし、その中で `apply` により「`Requested` のままか」を
//! 確認しつつ `mark_loading` を適用する。`spawn_local` のタスク実行時には元の `render_once` は終わっており
//! `state` の借用は外れているため、`apply` は同期的に実行され `Rc<Cell<bool>>` へ成否を記録できる。
//! これが `true` のときだけ `fetch` を始めるので、同じ `Requested` を複数回の再描画で観測しても二重取得しない
//! （`Requested` → `Loading` 二段階契約、device-bridge-contracts.md 2 節）。
//!
//! # 画面の固定（wasm32、他 Web 画面と同じ既知の制約）
//!
//! `mount` は `Screen<S>` の再構築に対応しないため、`current_screen(&HttpFetchState::default())`
//! （「取得」ボタン）で固定する。`Failed` 時の「再試行」ボタンは表示されないが、「取得」の `start_fetch` は
//! `Failed` からも `Requested` へ進むため、`Failed` の表示のまま再度「取得」を押せば再試行できる。

use crate::contract::Http;
#[cfg(target_arch = "wasm32")]
use crate::contract::UnsupportedHttp;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::UreqHttp;
use fandhe_core::screens::http_fetch::{FetchPhase, HttpFetchState, finish_fetch, mark_loading};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// ローカル検証用ダミー API の URL（受入 2: `node scripts/web/serve-brotli.mjs`
/// 等で 8787 番へ立てる想定、docs/operations/http-fetch-device-check.md 参照）。文言・URL はダミー。
/// 実機テスト（iPhone から Mac の LAN IP へ取得しに行く場合等）ではループバックへ
/// 到達できないため、ビルド時 `FANDHE_ITEMS_URL` で差し替え可能にする（Issue #660）。
/// `fandhe-gallery` の `select.rs` の `FANDHE_PROXY_APP`（画面切り替え）と同じ `option_env!` 方式を使うのは、
/// rustc がこの環境変数への依存をコンパイル成果物に記録し、値を変えれば再ビルドが
/// 走るようになるため（build.rs で `cargo:rerun-if-env-changed` を書く必要がない）。
#[cfg(not(target_arch = "wasm32"))]
const ITEMS_URL: &str = match option_env!("FANDHE_ITEMS_URL") {
    Some(url) => url,
    None => "http://127.0.0.1:8787/items.json",
};

/// 取得に使う共通の `Http` 実装を返す。ネイティブは [`UreqHttp`]。
/// 状態型に依存しない入口（consumer-app-structure.md §8.2）。フレームワークの外のアプリも、自分の状態型の effect から使える。
///
/// wasm32 は [`UnsupportedHttp`]（`get` が常に `HttpGetError::Unsupported`）。ブラウザの `fetch` は非同期で同期の
/// `Http::get` に載らないため。`#[fandhe::main]` の Web からも呼べるが取得はできない（#1456。状態型に依存しない
/// 非同期の入口は後続）。DOM 出力の画面 effect（wasm32 版 [`http_fetch_effect`]）は `web.rs` の fetch を使う。
pub fn platform_http_get() -> Box<dyn Http> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Box::new(UreqHttp::new())
    }
    #[cfg(target_arch = "wasm32")]
    {
        Box::new(UnsupportedHttp)
    }
}

/// `url` が `http://<host>...` 形式（スキームの後にホスト部が 1 文字以上続き、
/// ASCII 空白・制御文字を含まない）かどうかを判定する。`FANDHE_ITEMS_URL` の
/// ビルド時検証（下の `assert!`）専用の構文チェックであり、接続先ホストが
/// ループバック・私設 IP かどうかの信頼境界判定は含まない（実行時に
/// `crate::contract::UreqHttp::get` が担う、security.md A02/A03）。
// `const _: () = assert!(...)` の中でしか呼ばれておらず、rustc の dead_code 解析は
// 無名 const（`_`）の初期化式を到達可能グラフに含めないため、実際には使われていても
// 誤検出される（コンパイル時アサーション定石のよくある制約）。テストからも呼ぶため
// 完全な未使用ではない。
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
const fn is_plain_http_url(url: &str) -> bool {
    let bytes = url.as_bytes();
    let prefix = b"http://";
    if bytes.len() <= prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if bytes[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    // ホスト部の先頭がポート・パス・クエリ・フラグメントの区切りならホストが空。
    let first = bytes[prefix.len()];
    if first == b'/' || first == b':' || first == b'?' || first == b'#' {
        return false;
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b <= 0x20 || b == 0x7f {
            return false;
        }
        i += 1;
    }
    true
}

// ビルド時検証（Issue #660）: `FANDHE_ITEMS_URL` に構文の外れた値を渡した場合、
// 実機ビルドを進めず即座に失敗させる。ここでは構文のみ検証し、接続先ホストの
// 信頼境界（ループバック・私設 IP 限定）は `crate::contract::UreqHttp::get` が
// 実行時に担う。
#[cfg(not(target_arch = "wasm32"))]
const _: () = assert!(
    is_plain_http_url(ITEMS_URL),
    "FANDHE_ITEMS_URL は http://<host>... 形式のみ許容（ビルド時検証、Issue #660）"
);

/// `http.get(url)` の応答（JSON 配列）を `Vec<String>` へ変換する。解析・件数上限
/// （`crate::contract::MAX_ITEMS`）は Web 実装（`web.rs`）と共有する
/// `crate::contract::parse_items` に委譲する（Issue #985、二重管理を避ける SSOT 方針）。
/// エラーメッセージに応答本文・URL 全体は含めない（security.md A09 ログ方針、
/// `DeviceError` の踏襲）。wasm32 では [`platform_http_get`] が非対応のため、それを渡すと `Unsupported` の文言で失敗する。
pub fn fetch_items(http: &dyn Http, url: &str) -> Result<Vec<String>, String> {
    let body = http.get(url).map_err(|err| err.to_string())?;
    crate::contract::parse_items(&body)
}

/// `state.phase == Requested` のときだけ、`mark_loading` の完了を同期的に送り
/// （二重起動防止マーカー、`screens::http_fetch` モジュール doc 参照）、続けて
/// 別スレッドで実取得 → `finish_fetch` の完了を送る。`url` を引数化しているのは
/// テストがローカルサーバーの実ポートへ差し替えられるようにするため
/// （固定 `ITEMS_URL` へは [`http_fetch_effect`] からのみ渡す）。
#[cfg(not(target_arch = "wasm32"))]
fn spawn_fetch(state: &HttpFetchState, sender: &CompletionSender<HttpFetchState>, url: &str) {
    if state.phase != FetchPhase::Requested {
        return;
    }
    // 受信側（ProxyApp）がドロップ済み（アプリ終了中）の送信失敗は無視してよい
    // （coding-rust.md: panic を API 契約にしない）。
    let _ = sender.send(Box::new(mark_loading));

    let sender = sender.clone();
    let url = url.to_string();
    std::thread::spawn(move || {
        let result = fetch_items(&*platform_http_get(), &url);
        let _ = sender.send(Box::new(move |state: &mut HttpFetchState| {
            finish_fetch(state, result);
        }));
    });
}

/// `registry.rs` の `effect` 区画から `http_fetch` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn http_fetch_effect(state: &HttpFetchState, sender: &CompletionSender<HttpFetchState>) {
    spawn_fetch(state, sender, ITEMS_URL);
}

/// `mount_with_effect` へ渡す effect（wasm32 版）。`http_fetch` 画面の取得要求を処理する。
///
/// `Requested` 以外では何もしない（`mount` の「effect フック」節の契約）。fetch 本体は
/// `crate::web::fetch_once`（状態型に依存しない口）。二重起動防止はモジュール doc 参照。
#[cfg(target_arch = "wasm32")]
pub fn http_fetch_effect(
    state: &HttpFetchState,
    applier: &fandhe_platform_web::Applier<HttpFetchState>,
) {
    use std::cell::Cell;
    use std::rc::Rc;

    if state.phase != FetchPhase::Requested {
        return;
    }

    let applier = applier.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let started = Rc::new(Cell::new(false));
        {
            let started = started.clone();
            applier.apply(move |s: &mut HttpFetchState| {
                if s.phase == FetchPhase::Requested {
                    mark_loading(s);
                    started.set(true);
                }
            });
        }
        if !started.get() {
            // 別のタスクが先に mark_loading 済み（二重起動防止が働いた）。
            return;
        }

        let result = crate::web::fetch_once().await;
        applier.apply(move |s| finish_fetch(s, result));
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::error::HttpGetError;
    use fandhe_core::screens::http_fetch::start_fetch;
    use fandhe_runtime::RepaintWaker;
    use std::sync::Arc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// テスト用の固定応答 `Http` 実装（実ネットワークに出ない）。
    struct MockHttp(Result<Vec<u8>, String>);

    impl Http for MockHttp {
        fn get(&self, _url: &str) -> Result<Vec<u8>, HttpGetError> {
            self.0.clone().map_err(HttpGetError::Http)
        }
    }

    #[test]
    fn is_plain_http_url_accepts_valid_forms() {
        assert!(is_plain_http_url("http://192.168.1.2:8787/items.json"));
        assert!(is_plain_http_url(ITEMS_URL));
    }

    #[test]
    fn is_plain_http_url_rejects_non_http_scheme() {
        assert!(!is_plain_http_url("https://192.168.1.2:8787/items.json"));
    }

    #[test]
    fn is_plain_http_url_rejects_empty_host() {
        assert!(!is_plain_http_url("http://"));
        assert!(!is_plain_http_url("http:///x"));
        assert!(!is_plain_http_url("http://:8787/items.json"));
        assert!(!is_plain_http_url("http://?x"));
        assert!(!is_plain_http_url("http://#f"));
    }

    #[test]
    fn is_plain_http_url_rejects_whitespace() {
        assert!(!is_plain_http_url("http://192.168.1.2 /items.json"));
        assert!(!is_plain_http_url("http://192.168.1.2\t/items.json"));
    }

    #[test]
    fn fetch_items_parses_json_array() {
        let http = MockHttp(Ok(r#"["りんご","みかん","ぶどう"]"#.as_bytes().to_vec()));
        let items = fetch_items(&http, "http://127.0.0.1/items.json").expect("成功する");
        assert_eq!(
            items,
            vec![
                "りんご".to_string(),
                "みかん".to_string(),
                "ぶどう".to_string()
            ]
        );
    }

    #[test]
    fn fetch_items_rejects_invalid_json() {
        let http = MockHttp(Ok(b"not json".to_vec()));
        assert!(fetch_items(&http, "http://127.0.0.1/items.json").is_err());
    }

    #[test]
    fn fetch_items_propagates_http_error() {
        let http = MockHttp(Err("boom".to_string()));
        assert!(fetch_items(&http, "http://127.0.0.1/items.json").is_err());
    }

    /// 固定 JSON 応答を 1 回返すローカルサーバー（`crate::contract::UreqHttp` の
    /// テストと同じ決定的手法。ポート番号は OS 割り当てのため衝突しない）。
    fn spawn_fixed_json_server(body: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind は成功する");
        let port = listener.local_addr().expect("local_addr は成功する").port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        port
    }

    /// `Requested` 状態で `spawn_fetch` を呼ぶと、`mark_loading` の完了が同期的に届き、
    /// 続いて別スレッドからの `finish_fetch(Ok)` の完了が届くことを確認する
    /// （effect ドライバの実スレッド起動・完了配線の結合テスト）。
    #[test]
    fn spawn_fetch_delivers_loading_then_loaded_completions() {
        let port = spawn_fixed_json_server(r#"["x","y"]"#);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, Arc::new(NoopWaker));
        let mut state = HttpFetchState::default();
        start_fetch(&mut state);
        assert_eq!(state.phase, FetchPhase::Requested);

        spawn_fetch(&state, &sender, &format!("http://127.0.0.1:{port}/"));

        let mark_loading_completion = rx.recv().expect("mark_loading の完了が届く");
        mark_loading_completion(&mut state);
        assert_eq!(state.phase, FetchPhase::Loading);

        let finish_completion = rx.recv().expect("finish_fetch の完了が届く");
        finish_completion(&mut state);
        assert_eq!(
            state.phase,
            FetchPhase::Loaded(vec!["x".to_string(), "y".to_string()])
        );
    }

    /// 接続を拒否するポートへの取得は `Failed` へ落ちることを確認する（失敗経路）。
    #[test]
    fn spawn_fetch_delivers_failed_completion_on_connection_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind は成功する");
        let port = listener.local_addr().expect("local_addr は成功する").port();
        drop(listener);

        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, Arc::new(NoopWaker));
        let mut state = HttpFetchState::default();
        start_fetch(&mut state);

        spawn_fetch(&state, &sender, &format!("http://127.0.0.1:{port}/"));

        rx.recv().expect("mark_loading の完了が届く")(&mut state);
        assert_eq!(state.phase, FetchPhase::Loading);

        rx.recv().expect("finish_fetch の完了が届く")(&mut state);
        assert!(matches!(state.phase, FetchPhase::Failed(_)));
    }

    /// `Idle`（`Requested` 以外）では何も送らない（二重起動防止・無関係な起動の抑止）。
    #[test]
    fn spawn_fetch_is_noop_when_not_requested() {
        let (tx, rx) = std::sync::mpsc::channel::<fandhe_runtime::Completion<HttpFetchState>>();
        let sender = CompletionSender::new(tx, Arc::new(NoopWaker));
        let state = HttpFetchState::default();

        spawn_fetch(&state, &sender, "http://127.0.0.1:1/");

        assert!(rx.try_recv().is_err());
    }
}

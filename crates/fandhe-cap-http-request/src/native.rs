//! ネイティブ（macOS・Windows・Linux・iOS・Android）の送信（docs/architecture/http-request.md §5・§8・§9）。
//!
//! 5 OS とも同じ `ureq` + rustls のコードで、OS ごとの分岐を持たない。同期の入口（[`UreqHttpRequest`]）と、
//! 非同期の入口のスレッド（`requests.rs`）が、共有の [`agent`] で [`send`] を呼ぶ。
//! `ureq` のエラーの文字列（`BadUri` は URI を含む）はエラーに入れず、固定の種類へ写す（§6、#1745 と同じ穴を避ける）。
//! この crate は URL・ヘッダ・本文を出力しない。`ureq` 自身は Trace のログで URL のパス・クエリと送受信のバイト列
//! （認証ヘッダ・本文を含む）を出すため、`Cargo.toml` の `log` の `max_level_debug` でその経路をビルドの時点で消す
//! （§6）。この crate を使うアプリのネイティブのビルドでは Trace のログが消え（Debug 以下は残り、`ureq` は Debug では
//! パス・クエリと秘密のヘッダを伏せる）、`log` の他の `max_level_*` と併用できない。

use std::sync::OnceLock;
use std::time::Duration;

use fandhe_device::http::MAX_BODY_BYTES;

use crate::contract::{HttpRequest, Method, Request, Response, validate};
use crate::error::HttpRequestError;

/// 期限（§5。http-get と同じ値）。起点は送信の開始で、応答の本文の読み終わりまでを含む。
/// Web の本（§13 の 3 本目）で `AbortController` の期限にも使うときは `contract.rs` へ移す。
const TIMEOUT: Duration = Duration::from_secs(15);

/// 同期の入口のネイティブの実装。`platform_http_request` が返す。
pub(crate) struct UreqHttpRequest;

impl HttpRequest for UreqHttpRequest {
    fn send(&self, request: &Request) -> Result<Response, HttpRequestError> {
        send(agent(), request)
    }
}

/// プロセスで共有する `Agent`（接続の再利用のため。`ureq::Agent` は複製しても同じ接続の置き場を指す）。
pub(crate) fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| agent_with(TIMEOUT))
}

/// 期限 `timeout` の `Agent` を作る。試験は短い期限で作る。
fn agent_with(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        // 起点は送信の開始で、接続・本文の送信・応答の本文の読み終わりまでを含む（§5）。
        .timeout_global(Some(timeout))
        // 2xx 以外も `Ok(Response)` で返す（§5）。
        .http_status_as_error(false)
        // リダイレクト先は `check_url` を通らず、追うと `Authorization` が別のホストへ渡りうる（§5）。
        // 0 なら追わずに 3xx の応答をそのまま返す（`TooManyRedirects` にもならない）。
        .max_redirects(0)
        // 既定は `HTTP_PROXY` 等の環境変数を読み、検証した宛先ではなくプロキシへ送りうる（http-get と同じ）。
        .proxy(None)
        .build()
        .into()
}

/// `request` を検証（§4）してから送る。2xx 以外も `Ok`、3xx は `Redirected`。
pub(crate) fn send(agent: &ureq::Agent, request: &Request) -> Result<Response, HttpRequestError> {
    validate(request)?;
    let url = request.url.as_str();
    let headers = &request.headers;
    let body: &[u8] = request.body.as_deref().unwrap_or_default();
    let sent = match request.method {
        Method::Get => with_headers(agent.get(url), headers).call(),
        // 本文の無い `DELETE` は本文なしで、ある `DELETE` は `force_send_body` で送る（§9）。
        Method::Delete if request.body.is_none() => with_headers(agent.delete(url), headers).call(),
        Method::Delete => with_headers(agent.delete(url), headers)
            .force_send_body()
            .send(body),
        // 本文の無い `POST` 等は長さ 0 で送る（§4.2）。
        Method::Post => with_headers(agent.post(url), headers).send(body),
        Method::Put => with_headers(agent.put(url), headers).send(body),
        Method::Patch => with_headers(agent.patch(url), headers).send(body),
    };
    let mut response = sent.map_err(map_error)?;
    let status = response.status().as_u16();
    // 3xx は追わずに失敗にする（§5）。
    if (300..400).contains(&status) {
        return Err(HttpRequestError::Redirected);
    }
    let content_type = response
        .headers()
        .get(ureq::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    // `ureq` の `limit(n)` は n バイト読んだ後の読み取りを（終わりでも）失敗にするため、1 足して
    // 「`MAX_BODY_BYTES` ちょうどまで通し、超えたら `TooLarge`」にする。
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES + 1)
        .read_to_vec()
        .map_err(map_error)?;
    Ok(Response {
        status,
        content_type,
        body,
    })
}

/// ヘッダを値を加工せずに載せる（§6。検証済みなので `ureq` の変換は失敗しない）。
fn with_headers<B>(
    mut builder: ureq::RequestBuilder<B>,
    headers: &[(String, String)],
) -> ureq::RequestBuilder<B> {
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder
}

/// `ureq` の失敗を固定の種類へ写す。文字列は捨てる（URI・ヘッダを含みうるため、§6）。
fn map_error(e: ureq::Error) -> HttpRequestError {
    match e {
        ureq::Error::Timeout(_) => HttpRequestError::Timeout,
        ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
            HttpRequestError::Timeout
        }
        ureq::Error::BodyExceedsLimit(_) => HttpRequestError::TooLarge,
        // §4 の検証を通った要求では起きない想定。起きても通信の前に断られている。
        ureq::Error::BadUri(_) | ureq::Error::Http(_) => {
            HttpRequestError::InvalidRequest("rejected by http client")
        }
        _ => HttpRequestError::Network,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::platform_http_request;
    use crate::test_server::{closing, held, reply, serve, stalled_body};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn sends_method_headers_and_body_and_returns_non_2xx() {
        // 受けた要求をそのまま本文で返す。
        let url = serve(|req| {
            reply(
                "404 Not Found",
                "Content-Type: application/problem+json\r\n",
                &req,
            )
        });
        let post = Request::new(Method::Post, format!("{url}/tasks?x=1"))
            .header("Authorization", "Bearer t0k")
            .header("Content-Type", "application/json")
            .body(b"{\"a\":1}".to_vec());
        let res = UreqHttpRequest.send(&post).expect("2xx 以外も Ok");
        assert_eq!(res.status, 404);
        assert_eq!(
            res.content_type.as_deref(),
            Some("application/problem+json")
        );
        let echoed = String::from_utf8_lossy(&res.body).to_ascii_lowercase();
        assert!(
            echoed.starts_with("post /tasks?x=1 http/1.1\r\n"),
            "{echoed}"
        );
        for want in [
            "authorization: bearer t0k",
            "content-type: application/json",
        ] {
            assert!(echoed.contains(want), "{want}: {echoed}");
        }
        assert!(echoed.ends_with("\r\n\r\n{\"a\":1}"), "{echoed}");
        assert!(!echoed.contains("cookie"), "{echoed}");

        let typed = |m| {
            Request::new(m, format!("{url}/t"))
                .header("Content-Type", "text/plain")
                .body(b"b".to_vec())
        };
        for (request, line, body) in [
            // `None` は本文なしで送る（`Content-Length`・`Transfer-Encoding` を付けない）。
            (
                Request::new(Method::Get, format!("{url}/t")),
                "get /t ",
                None,
            ),
            (typed(Method::Put), "put /t ", Some("\r\n\r\nb")),
            (typed(Method::Patch), "patch /t ", Some("\r\n\r\nb")),
            (typed(Method::Delete), "delete /t ", Some("\r\n\r\nb")),
            (
                Request::new(Method::Delete, format!("{url}/t")),
                "delete /t ",
                None,
            ),
            // 本文の無い POST は長さ 0 で送る（§4.2）。
            (
                Request::new(Method::Post, format!("{url}/t")),
                "post /t ",
                Some("content-length: 0"),
            ),
        ] {
            let res = send(agent(), &request).expect("送れる");
            let echoed = String::from_utf8_lossy(&res.body).to_ascii_lowercase();
            assert!(echoed.starts_with(line), "{line}: {echoed}");
            match body {
                Some(want) => assert!(echoed.contains(want), "{line}{want}: {echoed}"),
                None => assert!(
                    !echoed.contains("content-length") && !echoed.contains("transfer-encoding"),
                    "{line}: {echoed}"
                ),
            }
        }
    }

    #[test]
    fn redirects_are_errors_and_not_followed() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let target = serve(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            reply("200 OK", "", b"followed")
        });
        for status in [
            "300 Multiple Choices",
            "301 Moved Permanently",
            "302 Found",
            "303 See Other",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
            "304 Not Modified",
        ] {
            let location = format!("Location: {target}/\r\n");
            let url = serve(move |_| reply(status, &location, b""));
            assert_eq!(
                send(agent(), &Request::new(Method::Get, url)),
                Err(HttpRequestError::Redirected),
                "{status}"
            );
        }
        // `send` は同期なので、戻った時点で追っていれば数えられている。
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn oversized_or_truncated_bodies_fail() {
        let url = serve(|_| reply("200 OK", "", &vec![b'a'; MAX_BODY_BYTES as usize + 1]));
        assert_eq!(
            send(agent(), &Request::new(Method::Get, url)),
            Err(HttpRequestError::TooLarge)
        );
        let at_limit = serve(|_| reply("200 OK", "", &vec![b'a'; MAX_BODY_BYTES as usize]));
        assert_eq!(
            send(agent(), &Request::new(Method::Get, at_limit)).map(|r| r.body.len() as u64),
            Ok(MAX_BODY_BYTES)
        );
        // 長さ 10 と言って 5 バイトで閉じる。
        let url = serve(|_| b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort".to_vec());
        assert_eq!(
            send(agent(), &Request::new(Method::Get, url)),
            Err(HttpRequestError::Network)
        );
        assert_eq!(
            send(agent(), &Request::new(Method::Get, closing())),
            Err(HttpRequestError::Network)
        );
    }

    #[test]
    fn deadline_covers_waiting_and_reading_the_body() {
        let short = agent_with(Duration::from_millis(300));
        let (silent, _release) = held();
        assert_eq!(
            send(&short, &Request::new(Method::Get, silent)),
            Err(HttpRequestError::Timeout)
        );
        // 頭と本文の一部を返して止める。期限は本文の読み終わりまでを含む（§5）。
        let (stalled, _release) = stalled_body();
        assert_eq!(
            send(&short, &Request::new(Method::Get, stalled)),
            Err(HttpRequestError::Timeout)
        );
    }

    #[test]
    fn invalid_requests_never_connect() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let url = serve(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            reply("200 OK", "", b"")
        });
        let bad = Request::new(Method::Get, format!("{url}/")).header("X-A", "a\r\nHost: evil");
        assert_eq!(
            platform_http_request().send(&bad),
            Err(HttpRequestError::InvalidRequest("invalid header value"))
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    /// プロセスに 1 つの logger を Trace で入れ、受けた記録（水準と `target: 本文`）を返す。
    fn captured_logs() -> &'static Mutex<Vec<(log::Level, String)>> {
        struct Capture(Mutex<Vec<(log::Level, String)>>);
        impl log::Log for Capture {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, record: &log::Record) {
                let line = format!("{}: {}", record.target(), record.args());
                if let Ok(mut logs) = self.0.lock() {
                    logs.push((record.level(), line));
                }
            }
            fn flush(&self) {}
        }
        static CAPTURE: Capture = Capture(Mutex::new(Vec::new()));
        // 2 回目以降の `set_logger` は失敗するが、入っているのは同じ logger。
        let _ = log::set_logger(&CAPTURE);
        log::set_max_level(log::LevelFilter::Trace);
        &CAPTURE.0
    }

    #[test]
    fn secrets_never_reach_the_logs_even_at_trace() {
        let logs = captured_logs();
        let url = serve(|_| reply("200 OK", "", b"response-secret"));
        let post = Request::new(Method::Post, format!("{url}/tasks?token=query-secret"))
            .header("Authorization", "Bearer header-secret")
            .header("Content-Type", "text/plain")
            .body(b"request-secret".to_vec());
        let res = UreqHttpRequest.send(&post).expect("送れる");
        assert_eq!(res.body, b"response-secret");
        let logs = logs.lock().expect("logger の表");
        // logger が `ureq` の記録を受けていること（受けていなければ下の確認が素通りになる）。
        assert!(logs.iter().any(|(_, l)| l.starts_with("ureq")), "{logs:?}");
        // `ureq-proto` は送受信のバイト列を 16 バイトずつ Trace で出し、秘密が行をまたぐため、Trace は 1 件も無いことで確かめる。
        assert!(
            logs.iter().all(|(level, _)| *level != log::Level::Trace),
            "{logs:?}"
        );
        for secret in [
            "query-secret",
            "header-secret",
            "request-secret",
            "response-secret",
        ] {
            assert!(
                !logs.iter().any(|(_, l)| l.contains(secret)),
                "{secret}: {logs:?}"
            );
        }
    }

    #[test]
    fn agent_config_matches_the_contract() {
        let config = agent().config();
        assert_eq!(config.timeouts().global, Some(TIMEOUT));
        assert!(!config.http_status_as_error());
        assert_eq!(config.max_redirects(), 0);
        assert!(config.proxy().is_none());
    }
}

//! HTTP の送信の契約と、送る前の検証（docs/architecture/http-request.md §3・§4・§6）。
//!
//! 検証 [`validate`] は全 OS で同じ関数を通し、外れたら通信せずに `InvalidRequest` を返す。ブラウザが黙って書き換える・
//! 捨てる入力は、ネイティブでも断って挙動をそろえる。`Debug` はヘッダの値・本文・URL の userinfo・パス・クエリを出さない。

use std::fmt;
use std::time::Duration;

use fandhe_device::http::{MAX_BODY_BYTES, check_url};

use crate::error::HttpRequestError;

/// 期限（§5。http-get と同じ値）。起点は送信の開始で、応答の本文の読み終わりまでを含む。
/// ネイティブは `ureq` の `timeout_global`、Web は `AbortController` のタイマーに使う。
pub(crate) const TIMEOUT: Duration = Duration::from_secs(15);

/// 起点 `started_ms` から期限までの残り（ms、切り上げ）。過ぎていれば `None`（§5）。時刻は同じ単調時計の ms
/// （Web は `performance.now()`）。Web は begin の時点を起点にし、送る前にこれで確かめて残りでタイマーを張る。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn remaining_ms(started_ms: f64, now_ms: f64) -> Option<i32> {
    let left = TIMEOUT.as_millis() as f64 - (now_ms - started_ms);
    (left > 0.0).then(|| left.ceil() as i32)
}

/// 期限を過ぎて届いた結果を `Timeout` に替える（§5「期限を過ぎて届いた応答は成功にしない」）。Web が結果を
/// 届ける直前に呼ぶ。begin の後に同期の処理が続いてタイマーが遅れて張られても、begin からの期限を守る。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn settle(
    outcome: Result<Response, HttpRequestError>,
    started_ms: f64,
    now_ms: f64,
) -> Result<Response, HttpRequestError> {
    match remaining_ms(started_ms, now_ms) {
        Some(_) => outcome,
        None => Err(HttpRequestError::Timeout),
    }
}

/// 失敗（`Redirected`）にする状態コード（§5）。全 3xx。Web は 301・302・303・307・308 をブラウザが
/// `redirect: "error"` で通信の失敗にするため、ここへ来るのは 304 などの残り（ネイティブとそろえる）。
pub(crate) fn is_redirect(status: u16) -> bool {
    (300..400).contains(&status)
}

/// URL の長さの上限（バイト）。
const MAX_URL_BYTES: usize = 8 * 1024;
/// ヘッダの件数の上限。
const MAX_HEADERS: usize = 32;
/// ヘッダの名前と値の合計の上限（バイト）。
const MAX_HEADER_BYTES: usize = 8 * 1024;

/// ページから設定させない名前（Fetch 仕様の forbidden request-header、
/// <https://fetch.spec.whatwg.org/#forbidden-request-header> から 2026-12-01 に写した）に `User-Agent` を足したもの。
/// `X-HTTP-Method` 等の 3 つは、仕様では値が禁止のメソッドのときだけ禁止だが、名前ごと断る。
/// `Proxy-`・`Sec-` 始まりは [`is_forbidden_header`] が別に断る。
const FORBIDDEN_HEADERS: [&str; 25] = [
    "Accept-Charset",
    "Accept-Encoding",
    "Access-Control-Request-Headers",
    "Access-Control-Request-Method",
    "Connection",
    "Content-Length",
    "Cookie",
    "Cookie2",
    "Date",
    "DNT",
    "Expect",
    "Host",
    "Keep-Alive",
    "Origin",
    "Referer",
    "Set-Cookie",
    "TE",
    "Trailer",
    "Transfer-Encoding",
    "Upgrade",
    "Via",
    "X-HTTP-Method",
    "X-HTTP-Method-Override",
    "X-Method-Override",
    // ブラウザによっては設定しても送らないため（§4.3）。
    "User-Agent",
];

/// メソッド。文字列で受けず、送れるものだけを型で表す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

/// 送る要求。作るときは検証せず、送るときに §4 の検証を通す。
///
/// ヘッダの値・本文・URL のクエリは秘密として扱い、`Debug` はメソッド・スキームとホスト・ヘッダの名前だけを出す。
#[derive(Clone)]
pub struct Request {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    /// `Some` なら本文あり（長さ 0 を含む）。
    pub(crate) body: Option<Vec<u8>>,
}

impl Request {
    /// `method` で `url`（絶対 URL）へ送る要求を作る。
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// ヘッダを足す。値は加工しない（trim しない）。同じ名前を 2 回足すと送るときに断る。
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// 本文を付ける。`Content-Type` ヘッダも要る。`GET` には付けられない（送るときに断る）。
    pub fn body(mut self, bytes: Vec<u8>) -> Self {
        self.body = Some(bytes);
        self
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("origin", &redacted_origin(&self.url))
            .field("headers", &names)
            .finish_non_exhaustive()
    }
}

/// `Debug` 用に URL のスキームとホスト（ポートを含む）だけを返す。`@` を含む URL は userinfo とパスの境目を
/// 決められない（`user:pa/ss@host` 等）ため、まるごと伏せる。検証の前の値も来るので、形の崩れた URL も伏せる。
fn redacted_origin(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme @ ("http" | "https"), rest)) if !url.contains('@') => {
            let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
            format!("{scheme}://{}", &rest[..end])
        }
        _ => "<redacted>".to_string(),
    }
}

/// 受けた応答。2xx 以外もここに入る。成否はアプリが状態コードで判断する。
///
/// 応答のヘッダは `Content-Type` だけ（Web の CORS で常に読める応答ヘッダがこれだけのため、§3）。
/// `Debug` は本文を長さだけにする。
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("content_type", &self.content_type)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// 同期の入口（§8）。呼び出し側のスレッドで送るため、画面からは非同期の入口を使う。
pub trait HttpRequest: Send + Sync {
    /// `request` を送る。2xx 以外の状態コードも `Ok`。検証（§4）に外れたら通信せずに `InvalidRequest`。
    fn send(&self, request: &Request) -> Result<Response, HttpRequestError>;
}

/// 同期の入口の実装を返す。
///
/// ネイティブ（macOS・Windows・Linux・iOS・Android）は `ureq` で送る実装で、期限（15 秒）で必ず戻る。
/// wasm32 は検証の後に `Unsupported` を返す実装（ブラウザの `fetch` は非同期で同期の入口に載らない。成功を偽装しない）。
pub fn platform_http_request() -> Box<dyn HttpRequest> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Box::new(crate::native::UreqHttpRequest)
    }
    #[cfg(target_arch = "wasm32")]
    {
        Box::new(UnsupportedHttpRequest)
    }
}

#[cfg(any(target_arch = "wasm32", test))]
struct UnsupportedHttpRequest;

#[cfg(any(target_arch = "wasm32", test))]
impl HttpRequest for UnsupportedHttpRequest {
    fn send(&self, request: &Request) -> Result<Response, HttpRequestError> {
        validate(request)?;
        Err(HttpRequestError::Unsupported("http_request"))
    }
}

/// 送る前の検証（§4）。全 OS の同期・非同期の入口がネットワークへ出る前に通す。理由の文字列は固定で、入力の値を含めない。
pub(crate) fn validate(request: &Request) -> Result<(), HttpRequestError> {
    use HttpRequestError::InvalidRequest as Invalid;

    let url = &request.url;
    if url.len() > MAX_URL_BYTES || !url.is_ascii() {
        return Err(Invalid("url is too long or not ascii"));
    }
    check_url(url).map_err(|_| Invalid("unsupported url"))?;
    // ブラウザが書き換える・捨てる URL を断る（§4.1）。百分率符号化する文字（`"<>^`{|}` 等）・断片（`#`。送られない）・
    // クエリの `'`（特別スキームで `%27` になる）・パスの `.`・`..` 区間（解決されて別のパスになる）。
    // `check_url` を通った後なので `://` があり、`\` も無い。
    let rest = url.split_once("://").map_or("", |(_, r)| r);
    let (before_query, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = before_query.find('/').map_or("", |i| &before_query[i..]);
    if !url.bytes().all(is_url_byte) || query.contains('\'') {
        return Err(Invalid("url needs percent-encoding"));
    }
    let authority = before_query.strip_suffix(path).unwrap_or(before_query);
    if !has_valid_port(authority) {
        return Err(Invalid("invalid port"));
    }
    if path.split('/').any(is_dot_segment) {
        return Err(Invalid("url has dot segments"));
    }

    let headers = &request.headers;
    if headers.len() > MAX_HEADERS {
        return Err(Invalid("too many headers"));
    }
    let mut total = 0;
    for (i, (name, value)) in headers.iter().enumerate() {
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(Invalid("invalid header name"));
        }
        // CR・LF・NUL を含む値（ヘッダの差し込み、security.md A03）と、ブラウザが落とす前後の空白・タブを断る。
        let printable = value
            .bytes()
            .all(|b| b == b'\t' || (0x20..0x7f).contains(&b));
        if !printable || value.starts_with([' ', '\t']) || value.ends_with([' ', '\t']) {
            return Err(Invalid("invalid header value"));
        }
        if is_forbidden_header(name) {
            return Err(Invalid("forbidden header"));
        }
        // ブラウザは `,` で連結し、ネイティブは別の行で送るため、重複はそろえられない。
        if headers[..i]
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            return Err(Invalid("duplicate header"));
        }
        total += name.len() + value.len();
    }
    if total > MAX_HEADER_BYTES {
        return Err(Invalid("headers are too large"));
    }

    if let Some(body) = &request.body {
        if request.method == Method::Get {
            return Err(Invalid("GET cannot have a body"));
        }
        if body.len() as u64 > MAX_BODY_BYTES {
            return Err(Invalid("body is too large"));
        }
        // 付けないときに OS 側の HTTP クライアントが補う値がそろわないため、アプリに明示させる。
        if !headers
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case("Content-Type"))
        {
            return Err(Invalid("body requires content-type"));
        }
    }
    Ok(())
}

/// URL にそのまま置ける文字（RFC 3986 の unreserved・reserved から `#` を除き、`%` を足したもの）。
fn is_url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~:/?[]@!$&'()*+,;=%".contains(&b)
}

/// `authority`（userinfo は `check_url` が断っている）にポートが無いか、数字だけで `u16` の範囲か（§4.1）。
fn has_valid_port(authority: &str) -> bool {
    // IPv6 は `]` の後ろ、ほかは最初の `:` から後ろがポート。
    let rest = match authority.rsplit_once(']') {
        Some((_, rest)) => rest,
        None => authority.find(':').map_or("", |i| &authority[i..]),
    };
    // `u16` の解釈は先頭の `+` を許すため、数字だけかも見る。
    rest.is_empty()
        || rest
            .strip_prefix(':')
            .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
}

/// パスの `.`・`..` 区間（`%2e` を含む。大文字・小文字を区別しない）。
fn is_dot_segment(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().replace("%2e", ".").as_str(),
        "." | ".."
    )
}

/// RFC 9110 の token の文字。
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn is_forbidden_header(name: &str) -> bool {
    let has_prefix = |p: &str| {
        name.get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p))
    };
    FORBIDDEN_HEADERS
        .iter()
        .any(|f| f.eq_ignore_ascii_case(name))
        || has_prefix("Proxy-")
        || has_prefix("Sec-")
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://api.example.com/tasks";

    fn ok() -> Result<Response, HttpRequestError> {
        Ok(Response {
            status: 200,
            content_type: None,
            body: Vec::new(),
        })
    }

    #[test]
    fn response_after_deadline_from_begin_is_timeout() {
        // begin（1000ms）から 15 秒を過ぎて届いた応答は、タイマーが後から張られていても成功にしない。
        assert_eq!(
            settle(ok(), 1_000.0, 16_000.0),
            Err(HttpRequestError::Timeout)
        );
        assert_eq!(
            settle(ok(), 1_000.0, 20_000.0),
            Err(HttpRequestError::Timeout)
        );
        assert_eq!(settle(ok(), 1_000.0, 15_999.0), ok());
    }

    #[test]
    fn remaining_counts_from_begin() {
        // 送る前に 4 秒の同期処理が挟まれば、タイマーは残りの 11 秒で張る。
        assert_eq!(remaining_ms(1_000.0, 5_000.0), Some(11_000));
        assert_eq!(remaining_ms(1_000.0, 15_999.5), Some(1));
        assert_eq!(remaining_ms(1_000.0, 16_000.0), None);
    }

    fn post() -> Request {
        Request::new(Method::Post, URL)
            .header("Content-Type", "application/json")
            .body(b"{}".to_vec())
    }

    fn reason(request: &Request) -> &'static str {
        match validate(request) {
            Err(HttpRequestError::InvalidRequest(r)) => r,
            other => panic!("InvalidRequest を期待した: {other:?}"),
        }
    }

    #[test]
    fn accepts_typical_requests() {
        for r in [
            Request::new(Method::Get, URL),
            Request::new(Method::Get, "http://127.0.0.1:8787/tasks?done=1"),
            Request::new(Method::Delete, URL).header("Authorization", "Bearer abc"),
            Request::new(Method::Post, URL), // 本文の無い POST は長さ 0 で送る
            post().header("authorization", "Bearer a\tb"),
            Request::new(Method::Patch, URL)
                .header("content-type", "text/plain")
                .body(Vec::new()),
        ] {
            assert_eq!(validate(&r), Ok(()), "{r:?}");
        }
    }

    #[test]
    fn rejects_bad_urls() {
        for url in [
            "http://example.com/",            // 公開ホストへの平文
            "https://user:pass@example.com/", // userinfo
            "http://example.com\\@127.0.0.1/",
            "/tasks", // 相対 URL
        ] {
            assert_eq!(
                reason(&Request::new(Method::Get, url)),
                "unsupported url",
                "{url}"
            );
        }
        let long = format!("{URL}?q={}", "a".repeat(MAX_URL_BYTES));
        for url in [long.as_str(), "https://例え.jp/"] {
            assert_eq!(
                reason(&Request::new(Method::Get, url)),
                "url is too long or not ascii"
            );
        }
        for (url, want) in [
            (r#"https://h/q?f={"a":1}"#, "url needs percent-encoding"),
            ("https://h/a^b", "url needs percent-encoding"),
            ("https://h/a|b", "url needs percent-encoding"),
            ("https://h/a#frag", "url needs percent-encoding"),
            ("https://h/q?name='x'", "url needs percent-encoding"),
            ("https://h/v1/../admin", "url has dot segments"),
            ("https://h/v1/.%2E/admin", "url has dot segments"),
            ("https://h/./a", "url has dot segments"),
            ("https://h:99999/", "invalid port"),
            ("https://h:65536", "invalid port"),
            ("https://h:abc/", "invalid port"),
            ("https://h:+80/", "invalid port"),
            ("https://h:/", "invalid port"),
            ("https://h:80:80/", "invalid port"),
            ("https://[::1]:99999/", "invalid port"),
            ("https://[::1]x/", "invalid port"),
        ] {
            assert_eq!(reason(&Request::new(Method::Get, url)), want, "{url}");
        }
        // 符号化済みの文字・パスの `'`・`..` を含む名前・パスとクエリの `@` は通す。
        for url in [
            "https://h/it's/a..b/.well-known/u@x?q=%22%27&m=a@b",
            "https://[::1]:8443/",
            "https://[::1]/",
            "https://h:65535?q=a:b",
            "https://h/a:b",
        ] {
            assert_eq!(validate(&Request::new(Method::Get, url)), Ok(()), "{url}");
        }
    }

    #[test]
    fn accepts_requests_exactly_at_the_limits() {
        let get = || Request::new(Method::Get, URL);
        let url = format!("{URL}?{}", "a".repeat(MAX_URL_BYTES - URL.len() - 1));
        assert_eq!(url.len(), MAX_URL_BYTES);
        assert_eq!(validate(&Request::new(Method::Get, url.clone())), Ok(()));
        assert_eq!(
            reason(&Request::new(Method::Get, url + "a")),
            "url is too long or not ascii"
        );

        let many = (0..MAX_HEADERS).fold(get(), |r, i| r.header(format!("X-{i}"), "v"));
        assert_eq!(validate(&many), Ok(()));

        let sized = |total: usize| get().header("X-A", "a".repeat(total - "X-A".len()));
        assert_eq!(validate(&sized(MAX_HEADER_BYTES)), Ok(()));
        assert_eq!(
            reason(&sized(MAX_HEADER_BYTES + 1)),
            "headers are too large"
        );

        // 1 バイト超えは `rejects_bad_bodies` が見る。
        let body = Request::new(Method::Put, URL)
            .header("Content-Type", "application/octet-stream")
            .body(vec![0; MAX_BODY_BYTES as usize]);
        assert_eq!(validate(&body), Ok(()));
    }

    #[test]
    fn rejects_every_forbidden_header() {
        for name in FORBIDDEN_HEADERS {
            for name in [name.to_string(), name.to_ascii_lowercase()] {
                let r = Request::new(Method::Get, URL).header(name, "x");
                assert_eq!(reason(&r), "forbidden header", "{r:?}");
            }
        }
    }

    #[test]
    fn rejects_bad_headers() {
        let get = || Request::new(Method::Get, URL);
        let cases = [
            (get().header("", "x"), "invalid header name"),
            (get().header("X Y", "x"), "invalid header name"),
            (
                get().header("X-A", "a\r\nHost: evil"),
                "invalid header value",
            ),
            (get().header("X-A", "a\0"), "invalid header value"),
            (get().header("X-A", " a"), "invalid header value"),
            (get().header("X-A", "a\t"), "invalid header value"),
            (get().header("X-A", "ä"), "invalid header value"),
            (get().header("host", "evil"), "forbidden header"),
            (get().header("Proxy-Authorization", "x"), "forbidden header"),
            (get().header("sec-fetch-mode", "x"), "forbidden header"),
            (get().header("User-Agent", "x"), "forbidden header"),
            (
                get().header("X-A", "1").header("x-a", "2"),
                "duplicate header",
            ),
            (
                get().header("X-A", "a".repeat(MAX_HEADER_BYTES)),
                "headers are too large",
            ),
        ];
        for (r, want) in cases {
            assert_eq!(reason(&r), want, "{r:?}");
        }
        let many = (0..=MAX_HEADERS).fold(get(), |r, i| r.header(format!("X-{i}"), "v"));
        assert_eq!(reason(&many), "too many headers");
    }

    #[test]
    fn rejects_bad_bodies() {
        let get_with_body = Request::new(Method::Get, URL)
            .header("Content-Type", "text/plain")
            .body(Vec::new());
        assert_eq!(reason(&get_with_body), "GET cannot have a body");
        let no_type = Request::new(Method::Post, URL).body(b"x".to_vec());
        assert_eq!(reason(&no_type), "body requires content-type");
        let huge = Request::new(Method::Put, URL)
            .header("Content-Type", "application/octet-stream")
            .body(vec![0; MAX_BODY_BYTES as usize + 1]);
        assert_eq!(reason(&huge), "body is too large");
    }

    #[test]
    fn debug_hides_secrets() {
        let r = Request::new(
            Method::Post,
            "https://api.example.com:8443/p/secret-path?token=q1",
        )
        .header("Authorization", "Bearer s3cr3t")
        .header("Content-Type", "application/json")
        .body(b"{\"password\":\"pw\"}".to_vec());
        let shown = format!("{r:?}");
        assert!(shown.contains("https://api.example.com:8443"), "{shown}");
        assert!(shown.contains("Authorization"), "{shown}");
        for secret in ["secret-path", "q1", "s3cr3t", "application/json", "pw"] {
            assert!(!shown.contains(secret), "{secret} が出た: {shown}");
        }
        for url in [
            "https://user:pa/ss@host/",
            "https://u:p@h/",
            "token-only",
            "ftp://h/x",
        ] {
            let shown = format!("{:?}", Request::new(Method::Get, url));
            assert!(shown.contains("<redacted>"), "{shown}");
        }

        let res = Response {
            status: 401,
            content_type: Some("application/json".into()),
            body: b"{\"error\":\"bad token s3cr3t\"}".to_vec(),
        };
        let shown = format!("{res:?}");
        assert!(
            shown.contains("401") && shown.contains("body_len: 28"),
            "{shown}"
        );
        assert!(!shown.contains("s3cr3t"), "{shown}");
    }

    #[test]
    fn wasm32_sync_entry_validates_then_reports_unsupported() {
        let http = UnsupportedHttpRequest;
        assert_eq!(
            http.send(&Request::new(Method::Get, "http://example.com/")),
            Err(HttpRequestError::InvalidRequest("unsupported url"))
        );
        assert_eq!(
            http.send(&post()),
            Err(HttpRequestError::Unsupported("http_request"))
        );
    }

    #[test]
    fn every_3xx_is_a_redirect() {
        for (status, want) in [
            (299, false),
            (300, true),
            (304, true),
            (399, true),
            (400, false),
        ] {
            assert_eq!(is_redirect(status), want, "{status}");
        }
    }

    #[test]
    fn error_messages_are_fixed() {
        assert_eq!(
            HttpRequestError::InvalidRequest("forbidden header").to_string(),
            "HTTP の要求が不正です: forbidden header"
        );
        assert_eq!(
            HttpRequestError::Network.to_string(),
            "HTTP の通信に失敗しました"
        );
    }
}

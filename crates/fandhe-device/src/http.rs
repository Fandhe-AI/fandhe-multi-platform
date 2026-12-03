//! 取得先 URL の検証と応答本文の上限（`check_url`・`MAX_BODY_BYTES`）。
//!
//! HTTP 取得の契約・共通実装は機能 crate `fandhe-cap-http-get` へ移した（Issue #1186）。ここに残すのは、
//! 未移行の背景ダウンロード・アップロード（`background_download`・`background_upload`）も使う共有部分だけ
//! （`docs/architecture/consumer-app-structure.md` §8。移行が済めば機能 crate 側へ寄せる）。wasm32 でも使える。

/// `check_url` が拒否した（`DeviceError::Http` の後継、#1194）。URL 全体は含めない（A09）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unsupported scheme or host")]
pub struct UrlRejected;

/// 応答本文の上限（メモリ枯渇防止、security.md A05）。`fandhe-web-dom` の Web 実装
/// （Issue #985）と共有するため wasm32 も含めた全ターゲットへ公開する。
pub const MAX_BODY_BYTES: u64 = 8 * 1024 * 1024;

/// 取得先 URL の検証（security.md A02・A03）。許可するのは `https://`（ホストが空でないもの）と、
/// ループバック・RFC 1918 私設 IPv4 宛ての `http://`（実機テストで Mac の LAN IP から取得するため、
/// Issue #660）のみ。ASCII の空白・制御文字を含む URL は拒否する。エラーに URL 全体は含めない（A09）。
/// `\` と userinfo（`user:pass@`）を含む URL も拒否する（docs/architecture/http-request.md §4.1、#1483）。
/// ブラウザは `\` を `/` と同じに扱うため、`http://<公開ホスト>\@127.0.0.1/` がここではループバック宛て、
/// ブラウザでは公開ホスト宛てになる。userinfo は秘密で、認証はヘッダで渡す。
/// 外れたポート（[`has_valid_port`]）も拒否する。
/// http-get・http-request・背景ダウンロード・アップロード（OS 管理の転送、Issue #390）が共有し、wasm32 でも使える。
pub fn check_url(url: &str) -> Result<(), UrlRejected> {
    let ok = !url
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\')
        && has_valid_port(url)
        && match extract_host(url) {
            Some(_) if url.starts_with("https://") => true,
            Some(host) if url.starts_with("http://") => is_local_plain_http_host(host),
            _ => false,
        };
    if ok { Ok(()) } else { Err(UrlRejected) }
}

/// `url` にポートが無いか、数字だけで `u16` の範囲か。`ureq` は外れたポートを無視して既定のポートへ送る。
/// authority を取り出せない URL は `true`（[`check_url`] が別の理由で断る）。
pub fn has_valid_port(url: &str) -> bool {
    let Some(authority) = extract_authority(url) else {
        return true;
    };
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

/// `url` の authority 部分（ポートを含む）。http(s) でない・userinfo（`@`）を含む URL は `None`。
fn extract_authority(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    (!authority.contains('@')).then_some(authority)
}

/// `url` のホスト名（ポートを除く）。authority を取り出せない・ホストが空の URL は `None`。
fn extract_host(url: &str) -> Option<&str> {
    let authority = extract_authority(url)?;
    if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next()
    } else {
        let host = authority.split(':').next().unwrap_or(authority);
        (!host.is_empty()).then_some(host)
    }
}

/// ループバックホスト（ローカル検証専用サーバー）かどうかを判定する。
fn is_loopback_host(host: &str) -> bool {
    host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost")
}

/// ループバック、または RFC 1918 私設 IPv4 リテラル（`10.0.0.0/8` /
/// `172.16.0.0/12` / `192.168.0.0/16`）宛てかどうかを判定する。実機テストで
/// iPhone/Android 実機から Mac の LAN IP へ平文 http で取得しに行くケースを
/// 許可するため（Issue #660）。ホスト名（`.local` 含む）・公開 IP・IPv6 の
/// 私設アドレスは対象外（`Ipv4Addr` の parse に失敗し `false` になる）。
fn is_local_plain_http_host(host: &str) -> bool {
    is_loopback_host(host)
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|addr| addr.is_private())
}

/// `parse_items` は wasm32 の `fandhe-cap-http-get` の Web 実装からも呼ばれるため、
/// desktop 限定の `mod tests`（`UreqHttp` を使う）とは別に全ターゲットで通す
/// （Issue #985）。
#[cfg(test)]
mod check_url_tests {
    use super::*;

    #[test]
    fn allows_https_loopback_and_private_http() {
        for u in [
            "https://example.com/a",
            "http://127.0.0.1:8787/items.json",
            "http://localhost/x",
            "http://192.168.0.5/x",
            // userinfo ではない `@`（パス・クエリ）
            "https://example.com/u/a@b.com",
            "https://example.com?email=a@b",
        ] {
            assert!(check_url(u).is_ok(), "{u}");
        }
    }

    #[test]
    fn rejects_public_http_other_schemes_empty_host_and_whitespace() {
        for u in [
            "http://example.com/",
            "ftp://127.0.0.1/",
            "https:///x",
            "http://127.0.0.1/a b",
            "https://example.com/\n",
            // ブラウザでは公開ホスト宛ての平文になる（http-request.md §4.1）
            "http://example.com\\@127.0.0.1/",
            "https://example.com\\path",
            // userinfo は秘密。認証はヘッダで渡す
            "https://user:pass@example.com/",
            "http://user@127.0.0.1/",
        ] {
            assert!(check_url(u).is_err(), "{u}");
        }
    }

    #[test]
    fn rejects_invalid_ports() {
        for u in [
            "https://h:99999/",
            "https://h:65536",
            "https://h:abc/",
            "https://h:+80/",
            "https://h:/",
            "https://h:80:80/",
            "http://127.0.0.1:99999?q=1",
            "https://[::1]:99999/",
            "https://[::1]x/",
        ] {
            assert!(check_url(u).is_err(), "{u}");
        }
        for u in [
            "https://h:65535?q=a:b",
            "https://h/a:b",
            "https://[::1]:8443/",
            "https://[::1]/",
        ] {
            assert!(check_url(u).is_ok(), "{u}");
        }
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;

    #[test]
    fn loopback_plain_http_is_allowed_by_scheme_check() {
        // ローカル検証用サーバー宛ての平文 http はスキーム/ホスト検証を通過する
        // （実際に接続できることは get_returns_body_from_local_server で確認済み）。
        assert!(is_loopback_host(
            extract_host("http://127.0.0.1:8080/").unwrap()
        ));
        assert!(is_loopback_host(
            extract_host("http://localhost/path").unwrap()
        ));
        assert!(!is_loopback_host(
            extract_host("http://example.com/").unwrap()
        ));
    }

    #[test]
    fn private_ipv4_plain_http_is_allowed() {
        // 実機テストで Mac の LAN IP（RFC 1918）宛てに取得しに行くケースを許可する
        // （Issue #660）。
        assert!(is_local_plain_http_host("192.168.1.2"));
        assert!(is_local_plain_http_host("10.0.0.5"));
        assert!(is_local_plain_http_host("172.16.0.1"));
    }

    #[test]
    fn non_private_hosts_remain_rejected() {
        // 172.16.0.0/12 の範囲外（172.32.0.0 以降）・公開 IP・ホスト名（mDNS の
        // .local 含む）は許可対象に含めない。
        assert!(!is_local_plain_http_host("172.32.0.1"));
        assert!(!is_local_plain_http_host("8.8.8.8"));
        assert!(!is_local_plain_http_host("example.com"));
        assert!(!is_local_plain_http_host("mac.local"));
        // リンクローカル・CGNAT は `Ipv4Addr::is_private()` の範囲外。手書き判定へ
        // 置き換えた際の回帰検知用に明示しておく。
        assert!(!is_local_plain_http_host("169.254.1.1"));
        assert!(!is_local_plain_http_host("100.64.0.1"));
    }
}

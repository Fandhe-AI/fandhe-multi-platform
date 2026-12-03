//! 端末機能「HTTP の送信」（http-request、Issue #1483）のカタログの画面。確認用の送信先へ `GET`・`POST` を送り、
//! 2xx 以外（404）・期限切れ（遅い `GET`）・同時の要求の上限・取り消しを、ボタンで試す 1 画面。
//! `FANDHE_PROXY_APP=http_request`（Web は `?screen=http_request`）で選ばれる（`screens/mod.rs` の `pub mod http_request;` と対）。
//!
//! **端末依存はゼロ**。ボタンは操作を [`HttpRequestState::orders`] へ積むだけで、送信・取り消し・結果の取り出しは
//! `fandhe-cap-http-request` の `driver.rs` が非同期の入口（begin / poll / discard、docs/architecture/http-request.md §7）で行い、
//! [`settle`]・[`finish`] で状態へ返す。ボタンは状態によらず固定（Web の DOM 出力は画面を組み直さないため）。
//!
//! ```text
//! ボタン --> orders に (seq, Order) を積む
//!   --effect: begin / discard--> settle(seq, Sent(id) | Failed | Discarded)  … orders から消す
//!   --effect: poll で結果--> finish(id, 文言)  … in_flight にある id だけ
//! ```

use crate::{Node, Screen, WidgetId};

/// 結果の欄に残す行数（新しい順）。
const LOG_LINES: usize = 8;

/// 画面の操作。送る先と中身は driver が決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// 確認用の送信先へ `GET`（本文なし）。
    Get,
    /// 確認用の送信先へ JSON の本文つきの `POST`（本文がそのまま返る）。
    Post,
    /// 無い道へ `GET`（404 と本文が `Ok` で返る）。
    NotFound,
    /// 応答が期限（15 秒）より遅い `GET`。5 回続けて押すと 5 件目が上限（4 件）で断られる。
    Slow,
    /// この画面が出した送信中の要求をすべて取り消す。
    DiscardAll,
}

impl Order {
    /// 結果の欄の見出し。
    pub fn label(self) -> &'static str {
        match self {
            Order::Get => "GET",
            Order::Post => "POST",
            Order::NotFound => "404",
            Order::Slow => "遅い GET",
            Order::DiscardAll => "取り消し",
        }
    }
}

/// 操作を driver が処理した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// 送信を始めた（要求の id）。
    Sent(u64),
    /// 始められなかった（検証・上限。固定の文言）。
    Failed(String),
    /// 取り消した件数。
    Discarded(usize),
}

/// HTTP の送信の画面の状態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HttpRequestState {
    /// driver がまだ処理していない操作（通し番号は 1 から）。
    pub orders: Vec<(u64, Order)>,
    /// 最後に積んだ操作の通し番号。
    pub last_order: u64,
    /// 送信中の要求の id。
    pub in_flight: Vec<u64>,
    /// 結果の欄（新しい順、最大 [`LOG_LINES`] 行）。
    pub log: Vec<String>,
}

fn push(state: &mut HttpRequestState, order: Order) {
    state.last_order += 1;
    state.orders.push((state.last_order, order));
}

fn log(state: &mut HttpRequestState, line: String) {
    state.log.insert(0, line);
    state.log.truncate(LOG_LINES);
}

/// 「GET」ボタン。
pub fn send_get(state: &mut HttpRequestState) {
    push(state, Order::Get);
}
/// 「POST」ボタン。
pub fn send_post(state: &mut HttpRequestState) {
    push(state, Order::Post);
}
/// 「404」ボタン。
pub fn send_not_found(state: &mut HttpRequestState) {
    push(state, Order::NotFound);
}
/// 「遅い GET」ボタン。
pub fn send_slow(state: &mut HttpRequestState) {
    push(state, Order::Slow);
}
/// 「取り消し」ボタン。
pub fn discard_all(state: &mut HttpRequestState) {
    push(state, Order::DiscardAll);
}

/// driver が操作 `seq` を処理した結果を返す。
pub fn settle(state: &mut HttpRequestState, seq: u64, settled: Settled) {
    let Some(at) = state.orders.iter().position(|(s, _)| *s == seq) else {
        return;
    };
    let (_, order) = state.orders.remove(at);
    match settled {
        Settled::Sent(id) => state.in_flight.push(id),
        Settled::Failed(message) => log(state, format!("{}: {message}", order.label())),
        Settled::Discarded(n) => {
            state.in_flight.clear();
            log(state, format!("取り消し: {n} 件"));
        }
    }
}

/// 要求 `id` の結果を返す。送信中でない（取り消した）id は捨てる。
pub fn finish(state: &mut HttpRequestState, id: u64, line: String) {
    let Some(at) = state.in_flight.iter().position(|i| *i == id) else {
        return;
    };
    state.in_flight.remove(at);
    log(state, line);
}

/// 送信中の件数の案内。
pub fn status_text(state: &HttpRequestState) -> String {
    format!(
        "確認用の送信先（scripts/device/serve-http-echo.mjs）へ送ります。送信中 {} 件（上限 4 件）",
        state.in_flight.len()
    )
}

/// 結果の欄。
pub fn expand_log(state: &HttpRequestState) -> Vec<Node<HttpRequestState>> {
    state.log.iter().cloned().map(Node::Text).collect()
}

/// HTTP の送信の画面。
pub fn current_screen(_state: &HttpRequestState) -> Screen<HttpRequestState> {
    Screen::new("HTTP の送信")
        .dynamic_text(status_text)
        .button(WidgetId::from_raw(1), Order::Get.label(), send_get)
        .button(WidgetId::from_raw(2), Order::Post.label(), send_post)
        .button(
            WidgetId::from_raw(3),
            Order::NotFound.label(),
            send_not_found,
        )
        .button(WidgetId::from_raw(4), Order::Slow.label(), send_slow)
        .button(
            WidgetId::from_raw(5),
            Order::DiscardAll.label(),
            discard_all,
        )
        .list(expand_log)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_are_numbered_and_settled_once() {
        let mut s = HttpRequestState::default();
        send_get(&mut s);
        send_slow(&mut s);
        assert_eq!(s.orders, vec![(1, Order::Get), (2, Order::Slow)]);
        settle(&mut s, 1, Settled::Sent(7));
        settle(&mut s, 2, Settled::Failed("HTTP の要求が多すぎます".into()));
        settle(&mut s, 2, Settled::Sent(8));
        assert!(s.orders.is_empty());
        assert_eq!(s.in_flight, vec![7]);
        assert_eq!(s.log, vec!["遅い GET: HTTP の要求が多すぎます".to_string()]);
    }

    #[test]
    fn discarded_ids_drop_late_results() {
        let mut s = HttpRequestState::default();
        send_get(&mut s);
        settle(&mut s, 1, Settled::Sent(3));
        discard_all(&mut s);
        settle(&mut s, 2, Settled::Discarded(1));
        finish(&mut s, 3, "GET: 200".into());
        assert!(s.in_flight.is_empty());
        assert_eq!(s.log, vec!["取り消し: 1 件".to_string()]);
    }

    #[test]
    fn log_keeps_newest_lines() {
        let mut s = HttpRequestState::default();
        for id in 0..10 {
            s.in_flight.push(id);
            finish(&mut s, id, format!("{id}"));
        }
        assert_eq!(s.log.len(), LOG_LINES);
        assert_eq!(s.log[0], "9");
    }
}

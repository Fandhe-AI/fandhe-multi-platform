//! `fandhe_core::screens::http_request`（カタログの画面）の effect ドライバ（Issue #1483、http-request.md §13 の 4 本目）。
//! 画面が積んだ操作を、利用者のアプリと同じ公開の非同期の入口（begin / poll / discard、§7）で送り・取り消し、結果を
//! 画面へ返す。ネイティブは `fandhe-gallery` の `screens/registry.rs` から毎フレーム、Web は `fandhe-web-dom` の
//! `mount_http_request_screen` から描画ごとに呼ばれる。画面の状態型を参照してよいのは本モジュールだけ。
//!
//! 送信先は確認用のサーバー（`scripts/device/serve-http-echo.mjs`）。既定は `http://127.0.0.1:8788` で、実機から Mac の
//! LAN の IP へ送るときはビルド時の `FANDHE_HTTP_REQUEST_URL` で差し替える（http-get の `FANDHE_ITEMS_URL` と同じ方式）。
//!
//! 画面を離れたとき（`on_screen_drop`・Web のマウントの破棄）は、この画面が出した id だけを discard し、処理済みの操作の
//! 通し番号を 0 へ戻す（§7.4。公開の入口から利用者が出した要求は消さない）。

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::contract::{Method, Request, Response};
use crate::error::HttpRequestError;
use crate::requests::{
    begin_http_request, discard_http_request, poll_http_request, register_teardown,
};
use fandhe_core::screens::http_request::{HttpRequestState, Order, Settled, finish, settle};

/// 確認用の送信先（末尾の `/` なし）。
const BASE_URL: &str = match option_env!("FANDHE_HTTP_REQUEST_URL") {
    Some(url) => url,
    None => "http://127.0.0.1:8788",
};
/// 「POST」で送る本文。確認用のサーバーはそのまま返す。
const TASK: &[u8] = "{\"title\":\"牛乳を買う\"}".as_bytes();

type Update = Box<dyn FnOnce(&mut HttpRequestState) + Send>;

/// この画面が出した要求。
struct Tracking {
    /// 処理済みの操作の通し番号。
    handled: u64,
    /// 送信中の (id, 見出し)。
    sent: Vec<(u64, &'static str)>,
}

static TRACKING: Mutex<Tracking> = Mutex::new(Tracking {
    handled: 0,
    sent: Vec::new(),
});

fn tracking() -> MutexGuard<'static, Tracking> {
    TRACKING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request(order: Order, base: &str) -> Request {
    match order {
        Order::Post => Request::new(Method::Post, format!("{base}/echo"))
            .header("Content-Type", "application/json")
            .body(TASK.to_vec()),
        Order::NotFound => Request::new(Method::Get, format!("{base}/missing")),
        Order::Slow => Request::new(Method::Get, format!("{base}/echo?delay=20")),
        // `DiscardAll` は `take_orders` が先に分ける。
        Order::Get | Order::DiscardAll => Request::new(Method::Get, format!("{base}/echo")),
    }
}

/// 結果の 1 行。失敗は固定の文言だけ（URL・本文を出さない、§6）。本文は確認用のサーバーが返したものの先頭だけ。
fn describe(label: &str, outcome: Result<Response, HttpRequestError>) -> String {
    match outcome {
        Ok(r) => {
            let head: String = String::from_utf8_lossy(&r.body).chars().take(60).collect();
            let ct = r.content_type.as_deref().unwrap_or("-");
            format!(
                "{label}: {} {ct}（{} バイト）{head}",
                r.status,
                r.body.len()
            )
        }
        Err(e) => format!("{label}: {e}"),
    }
}

/// 未処理の操作を送る・取り消す。返した更新は、ロックを放してから画面へ渡す。
fn take_orders(state: &HttpRequestState, base: &str) -> Vec<Update> {
    let mut t = tracking();
    let mut updates: Vec<Update> = Vec::new();
    let handled = t.handled;
    for &(seq, order) in state.orders.iter().filter(|(s, _)| *s > handled) {
        t.handled = seq;
        let settled = match order {
            Order::DiscardAll => {
                let n = t.sent.len();
                for (id, _) in t.sent.drain(..) {
                    discard_http_request(id);
                }
                Settled::Discarded(n)
            }
            _ => match begin_http_request(request(order, base)) {
                Ok(id) => {
                    t.sent.push((id, order.label()));
                    Settled::Sent(id)
                }
                Err(e) => Settled::Failed(e.to_string()),
            },
        };
        updates.push(Box::new(move |s| settle(s, seq, settled)));
    }
    updates
}

/// 届いた結果を取り出す。返した更新は、ロックを放してから画面へ渡す。
fn collect() -> Vec<Update> {
    let mut updates: Vec<Update> = Vec::new();
    tracking()
        .sent
        .retain(|&(id, label)| match poll_http_request(id) {
            Some(outcome) => {
                let line = describe(label, outcome);
                updates.push(Box::new(move |s| finish(s, id, line)));
                false
            }
            None => true,
        });
    updates
}

/// 画面を離れたとき（`on_screen_drop`・Web のマウントの破棄）。この画面が出した要求だけを discard する。
pub(crate) fn release_screen_requests() {
    let mut t = tracking();
    t.handled = 0;
    for (id, _) in t.sent.drain(..) {
        discard_http_request(id);
    }
}

/// `registry.rs` の `effect` 区画から `http_request` 画面用に配線される effect ドライバ。
/// 結果が届くと公開の入口が次のフレームを起こすので、毎フレームの poll で拾う。
#[cfg(not(target_arch = "wasm32"))]
pub fn http_request_effect(
    state: &HttpRequestState,
    sender: &fandhe_runtime::CompletionSender<HttpRequestState>,
) {
    register_teardown();
    for update in take_orders(state, BASE_URL).into_iter().chain(collect()) {
        // 受信側が落ちた（アプリの終了中）なら捨ててよい。
        let _ = sender.send(update);
    }
}

/// 送信中の要求を poll するループが動いているか（Web）。
#[cfg(target_arch = "wasm32")]
static POLLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// DOM 出力の画面の effect（wasm32 版）。DOM 出力には次のフレームを起こす口が無いため、送信中の要求があるあいだ
/// 50 ms ごとに poll し、結果が届いたときだけ画面へ返す（poll のたびに組み直すとボタンの click が成立しないため）。
#[cfg(target_arch = "wasm32")]
pub fn http_request_effect(
    state: &HttpRequestState,
    applier: &fandhe_platform_web::Applier<HttpRequestState>,
) {
    register_teardown();
    use std::sync::atomic::Ordering::Relaxed;
    // ponytail: 追跡はページで 1 つ。同じ画面を 2 つマウントする構成は扱わない（capability-crate-contract.md §3.5）。
    fandhe_platform_web::on_mount_release("http-request", |_| release_screen_requests());
    for update in take_orders(state, BASE_URL) {
        applier.apply(update);
    }
    if tracking().sent.is_empty() || POLLING.swap(true, Relaxed) {
        return;
    }
    let applier = applier.clone();
    wasm_bindgen_futures::spawn_local(async move {
        loop {
            sleep_ms(50).await;
            let updates = collect();
            // 画面へ返す前に止める。返した後の effect が新しい要求でループを起こし直せるように。
            let idle = tracking().sent.is_empty();
            if idle {
                POLLING.store(false, Relaxed);
            }
            for update in updates {
                applier.apply(update);
            }
            if idle {
                return;
            }
        }
    });
}

#[cfg(target_arch = "wasm32")]
async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::test_server::{held, reply, serve};
    use fandhe_core::screens::http_request::{
        discard_all, send_get, send_not_found, send_post, send_slow,
    };
    use std::time::{Duration, Instant};

    /// 追跡と公開の入口の表はプロセスで 1 つなので、この試験どうしは順に回す。
    static SERIAL: Mutex<()> = Mutex::new(());

    fn apply(state: &mut HttpRequestState, updates: Vec<Update>) {
        for update in updates {
            update(state);
        }
    }

    fn take(state: &mut HttpRequestState, base: &str) {
        let updates = take_orders(state, base);
        apply(state, updates);
    }

    /// 本文をそのまま返し、`/missing` には 404 を返すサーバー（確認用のサーバーと同じ振る舞い）。
    fn echo() -> String {
        serve(|req| {
            let at = req
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map_or(req.len(), |i| i + 4);
            if req.starts_with(b"GET /missing") {
                reply(
                    "404 Not Found",
                    "Content-Type: text/plain\r\n",
                    b"not found",
                )
            } else {
                reply("200 OK", "Content-Type: application/json\r\n", &req[at..])
            }
        })
    }

    #[test]
    fn sends_orders_and_returns_results_including_non_2xx() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        release_screen_requests();
        let base = echo();
        let mut s = HttpRequestState::default();
        send_post(&mut s);
        send_not_found(&mut s);
        take(&mut s, &base);
        assert!(s.orders.is_empty());
        assert_eq!(s.in_flight.len(), 2);

        let deadline = Instant::now() + Duration::from_secs(10);
        while s.log.len() < 2 {
            assert!(Instant::now() < deadline, "10 秒待っても結果が届かなかった");
            apply(&mut s, collect());
            std::thread::sleep(Duration::from_millis(5));
        }
        let post = format!(
            "POST: 200 application/json（{} バイト）{}",
            TASK.len(),
            String::from_utf8_lossy(TASK)
        );
        assert!(s.log.contains(&post), "{:?}", s.log);
        assert!(
            s.log
                .contains(&"404: 404 text/plain（9 バイト）not found".to_string())
        );
        assert!(s.in_flight.is_empty());
    }

    #[test]
    fn discard_all_and_screen_drop_forget_only_own_requests() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        release_screen_requests();
        let (base, release) = held();
        let mut s = HttpRequestState::default();
        send_slow(&mut s);
        take(&mut s, &base);
        assert_eq!(s.in_flight.len(), 1);
        discard_all(&mut s);
        take(&mut s, &base);
        assert!(s.in_flight.is_empty());
        assert_eq!(s.log, vec!["取り消し: 1 件".to_string()]);
        assert!(tracking().sent.is_empty());
        drop(release);

        // 画面を開き直すと通し番号は 1 から。処理済みの番号が残っていると最初の操作が捨てられる。
        release_screen_requests();
        let mut again = HttpRequestState::default();
        send_get(&mut again);
        take(&mut again, &echo());
        assert_eq!(again.in_flight.len(), 1);
        release_screen_requests();

        // discard した送信が終わって枠が空くまで待つ（次の試験が上限に当たらないように）。
        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::requests::in_use_for_test() > 1 {
            assert!(Instant::now() < deadline, "10 秒待っても枠が空かなかった");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

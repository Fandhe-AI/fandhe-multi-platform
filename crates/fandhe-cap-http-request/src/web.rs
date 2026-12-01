//! Web（wasm32）の送信（docs/architecture/http-request.md §5・§7・§9）。
//!
//! ブラウザの `fetch` で送り、非同期の入口（`requests.rs`）の表へ結果を渡す。同期の入口は持たない（§8）。
//! 要求ごとに `AbortController` を 1 つ持ち、期限（`TIMEOUT`）・discard・終了処理で `abort` する。期限の起点は begin の
//! 時点（`spawn` の呼び出し、`performance.now()`）で、`spawn_local` が走るまでの遅れも数える。送る前と結果を届ける前に
//! 確かめ、過ぎていれば `Timeout`（`settle`）。`abort` の後の失敗は `Timeout` にする（discard・終了処理の分は表が
//! 捨てるため、届くのは期限の分だけ）。
//! `redirect: "error"`（301・302・303・307・308 はブラウザが通信の失敗にするため `Network`）・`credentials: "omit"`・
//! `cache: "no-store"`（ネイティブと同じくキャッシュを使わず、認証つきの応答をブラウザのキャッシュに残さない）で送る。
//! 本文は `fandhe_platform_web::read_body_limited`（http-get と共有）で上限つきで読む。
//! ブラウザの例外の文字列はエラーに入れず（§6、#1745 と同じ穴を避ける）、URL・ヘッダ・本文をログへ出さない。

use std::cell::RefCell;

use fandhe_device::http::MAX_BODY_BYTES;
use fandhe_platform_web::{BodyError, read_body_limited};
use js_sys::Uint8Array;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, Headers, RequestCache, RequestCredentials, RequestInit, RequestRedirect,
    Window,
};

use crate::contract::{Method, Request, Response, is_redirect, remaining_ms, settle};
use crate::error::HttpRequestError;

type Outcome = Result<Response, HttpRequestError>;

thread_local! {
    /// 送信中の要求の (id, AbortController)。Web はメインスレッドだけで触る（§7.3）。
    static CONTROLLERS: RefCell<Vec<(u64, AbortController)>> = const { RefCell::new(Vec::new()) };
}

/// 検証済みの `request` の送信を始め、終わったら `deliver` に結果を 1 回渡す。
pub(crate) fn spawn(id: u64, request: Request, deliver: impl FnOnce(Outcome) + 'static) {
    // 期限の起点（§5）。begin と同じ JavaScript のタスクで取る。
    let (Some(started), Ok(controller)) = (now_ms(), AbortController::new()) else {
        deliver(Err(HttpRequestError::Network));
        return;
    };
    CONTROLLERS.with_borrow_mut(|c| c.push((id, controller.clone())));
    wasm_bindgen_futures::spawn_local(async move {
        let outcome = send(&request, &controller, started).await;
        CONTROLLERS.with_borrow_mut(|c| c.retain(|(i, _)| *i != id));
        deliver(outcome);
    });
}

/// 送信中の `id` を取り消す（discard、§7.1）。終わった・知らない id なら何もしない。
pub(crate) fn abort(id: u64) {
    let found = CONTROLLERS.with_borrow_mut(|c| {
        let at = c.iter().position(|(i, _)| *i == id)?;
        Some(c.swap_remove(at).1)
    });
    if let Some(controller) = found {
        controller.abort();
    }
}

/// 送信中の要求をすべて取り消す（終了処理、§7.4）。
pub(crate) fn abort_all() {
    for (_, controller) in CONTROLLERS.with_borrow_mut(std::mem::take) {
        controller.abort();
    }
}

/// `performance.now()`（単調時計の ms）。期限を測る。
fn now_ms() -> Option<f64> {
    web_sys::window()?.performance().map(|p| p.now())
}

/// 期限の残りでタイマーを張って送る。タイマーは終わったら外し、`Closure` を drop する（`forget` しない。http-get と同じ）。
async fn send(request: &Request, controller: &AbortController, started: f64) -> Outcome {
    let window = web_sys::window().ok_or(HttpRequestError::Network)?;
    // begin の後の同期の処理で期限を過ぎていれば送らない。
    let left = remaining_ms(started, now_ms().ok_or(HttpRequestError::Network)?)
        .ok_or(HttpRequestError::Timeout)?;
    let timer = {
        let controller = controller.clone();
        Closure::<dyn FnMut()>::new(move || controller.abort())
    };
    // 張れなければ期限が効かないため、送らずに失敗にする。
    let handle = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(timer.as_ref().unchecked_ref(), left)
        .map_err(|_| HttpRequestError::Network)?;
    let outcome = fetch(&window, request, controller).await;
    window.clear_timeout_with_handle(handle);
    drop(timer);
    // タイマーが鳴る前に届いても、begin からの期限を過ぎていれば成功にしない。時計が読めなければ期限を確かめられないため失敗。
    settle(outcome, started, now_ms().unwrap_or(f64::INFINITY))
}

async fn fetch(window: &Window, request: &Request, controller: &AbortController) -> Outcome {
    let signal = controller.signal();
    let failed = || {
        if signal.aborted() {
            HttpRequestError::Timeout
        } else {
            HttpRequestError::Network
        }
    };

    // 値は加工しない（§6）。検証済みなのでブラウザは断らない想定。断ったら通信の前に止める。
    let headers = Headers::new().map_err(|_| HttpRequestError::Network)?;
    for (name, value) in &request.headers {
        headers
            .append(name, value)
            .map_err(|_| HttpRequestError::InvalidRequest("rejected by browser"))?;
    }
    let init = RequestInit::new();
    init.set_method(method_name(request.method));
    init.set_headers(&headers);
    if let Some(body) = &request.body {
        // wasm のメモリを指さないよう、JS 側へ写す。
        init.set_body(&Uint8Array::from(body.as_slice()));
    }
    init.set_redirect(RequestRedirect::Error);
    init.set_credentials(RequestCredentials::Omit);
    init.set_cache(RequestCache::NoStore);
    init.set_signal(Some(&signal));

    let response: web_sys::Response =
        JsFuture::from(window.fetch_with_str_and_init(&request.url, &init))
            .await
            .map_err(|_| failed())?
            .unchecked_into();
    let status = response.status();
    if is_redirect(status) {
        // 本文は読まずに転送を止める。
        controller.abort();
        return Err(HttpRequestError::Redirected);
    }
    let content_type = response.headers().get("content-type").ok().flatten();
    let body = read_body_limited(&response, MAX_BODY_BYTES, controller)
        .await
        .map_err(|e| match e {
            BodyError::TooLarge => HttpRequestError::TooLarge,
            BodyError::Failed => failed(),
        })?;
    Ok(Response {
        status,
        content_type,
        body,
    })
}

/// `fetch` のメソッド名。`PATCH` はブラウザが大文字に直さないため大文字で渡す。
fn method_name(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Patch => "PATCH",
        Method::Delete => "DELETE",
    }
}

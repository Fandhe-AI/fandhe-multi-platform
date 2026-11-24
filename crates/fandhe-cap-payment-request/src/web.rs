//! payment-request の Web 経路（Payment Request API + Google Pay、TEST 環境。旧 #542、#1510 で `fandhe-web-dom` から移した）。
//! **実決済はしない**。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ要求（`browser::start`）を使う。
//! - 公開入口: `driver::start_payment_check` / `driver::start_payment` の wasm32 分岐が [`begin_request`] で呼び、
//!   結果を `driver::bridge::deliver_settled` で slot へ置く（再描画の起床込み）。`driver::discard_payment` は
//!   [`abort_public`] で決済シートの取り消しも依頼する
//! - 画面 effect: `driver` の wasm32 版 `payment_request_effect`（DOM 出力の画面）が [`mark_dispatched`] と
//!   [`start_screen`] を呼び、結果を画面へ返す
//!
//! 契約（写像・busy・discard・`pagehide`・課金を起こさない設計）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # 課金を起こさない設計
//!
//! - methodData / details は const（`METHOD_DATA_JSON`・`DETAILS_JSON`）を `JSON.parse` して渡すだけで、他の経路から組み立てない
//! - `response.details`（トークン）・`toJSON()`・`methodName` は読まない。`complete("success")` だけを呼ぶ。
//!   `complete()` が失敗したら `Failed`（`TestAuthorized` にしない）
//! - 例外は `name` だけを見る。`message`・トークンは画面にも `console` にも storage にもネットワークにも出さない
//!
//! # ライフサイクル
//!
//! `show()` / `canMakePayment()` はクリックから続く同期区間で呼ぶ（呼ぶ前に `await` を挟まない。transient activation のため）。
//! 画面のマウント破棄（画面の要求だけ）・`pagehide`（bfcache 退避を含む。画面と公開入口の両方）・公開入口の discard で
//! `abort()` する。取り消した要求も `AbortError`（`Cancelled`）で通常どおり確定させ、slot は確定まで残す（次の開始は busy）。
//! アプリ側の期限は置かない。画面の effect はマイクロタスクへ退避されて同じ世代を再観測するため、マウントごとの発送済み世代で
//! 二重に発送しない。

use crate::contract::PaymentOutcome;
use crate::error::PaymentRequestError;

/// 確定した結果。確認（`canMakePayment()`）と決済シート（`show()`）で写す先の型が違う。
/// 画面用への写像は `driver` の `check_outcome` / `pay_outcome` が行う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settled {
    /// 確認の結果。`Ok(true)` / `Ok(false)` は `canMakePayment()` の解決値。
    Check(Result<bool, PaymentRequestError>),
    /// 決済シートの結果。
    Pay(Result<PaymentOutcome, PaymentRequestError>),
}

impl Settled {
    /// 開始前の失敗（`window` が無い・secure context でない・`PaymentRequest` が無い・const の parse 失敗）。
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn before(pay: bool, e: PaymentRequestError) -> Self {
        if pay {
            Self::Pay(Err(e))
        } else {
            Self::Check(Err(e))
        }
    }

    /// 例外名（構築・呼び出しの同期例外と reject）からの写像。決済は `outcome_from_dom_error` のまま、
    /// 確認は `NotSupportedError`・`SecurityError` → `Unsupported`、それ以外（`AbortError` を含む）→ 失敗
    /// （調べ損ねを成功にも取り消しにも畳まない）。
    fn from_error_name(pay: bool, name: &str) -> Self {
        let mapped = crate::contract::outcome_from_dom_error(name);
        if pay {
            return Self::Pay(mapped);
        }
        Self::Check(match mapped {
            Ok(_) => Err(PaymentRequestError::Internal("payment_request failed")),
            Err(e) => Err(e),
        })
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::Settled;
    use crate::contract::{DETAILS_JSON, METHOD_DATA_JSON, PaymentOutcome};
    use crate::driver::bridge;
    use crate::error::PaymentRequestError;

    /// マウント破棄の解放を登録する key（`fandhe_platform_web::on_mount_release`）。
    const FEATURE: &str = "payment-request";

    const INTERNAL: PaymentRequestError = PaymentRequestError::Internal("payment_request failed");

    /// 画面のマウントごとの発送済みの（世代, 取り消し用 `PaymentRequest`）。同じ世代を二重に発送しない。
    type Entry = (u64, Option<JsValue>);

    /// `pagehide` 購読クロージャの型。
    type PagehideClosure = Closure<dyn FnMut(web_sys::Event)>;

    thread_local! {
        static DISPATCHED: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
        /// 公開入口の進行中の決済シート（要求 id と取り消し用の `PaymentRequest`）。確認（`canMakePayment()`）は取り消さないので置かない。
        static PUBLIC: RefCell<Option<(u64, JsValue)>> = const { RefCell::new(None) };
        /// `pagehide` 購読（初回の要求で 1 度だけ登録し、ページの寿命まで持つ）。
        static PAGEHIDE: RefCell<Option<PagehideClosure>> = const { RefCell::new(None) };
    }

    fn key(name: &str) -> JsValue {
        JsValue::from_str(name)
    }

    /// `target[name]()` を引数なしで呼ぶ（web-sys に `PaymentRequest` 型が無いため Reflect で呼ぶ）。
    fn call0(target: &JsValue, name: &str) -> Result<JsValue, JsValue> {
        let f: Function = Reflect::get(target, &key(name))?.dyn_into()?;
        f.call0(target)
    }

    /// 進行中の要求を `abort()` する。拒否（`InvalidStateError` 等）は黙って捨てる（ログを残さない）。
    /// 取り消した要求は `show()` の reject（`AbortError` → `Cancelled`）で通常どおり確定する。
    fn abort_req(req: &JsValue) {
        if let Ok(p) = call0(req, "abort") {
            wasm_bindgen_futures::spawn_local(async move {
                let _ = JsFuture::from(js_sys::Promise::resolve(&p)).await;
            });
        }
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）に画面の進行中の要求を取り消し、記録を解放する。
    /// slot と印は確定（`driver` の完了クロージャ）が空ける。
    fn release_mount(mount_id: u64) {
        if let Some((_, Some(req))) = DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id)) {
            abort_req(&req);
        }
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(FEATURE, release_mount);
    }

    /// 画面と公開入口の進行中の要求を全て取り消す（`pagehide`）。画面の発送済み世代は残す（復帰後の二重発送防止）。
    fn abort_all() {
        let mut reqs: Vec<JsValue> = DISPATCHED.with(|d| {
            d.borrow_mut()
                .values_mut()
                .filter_map(|e| e.1.take())
                .collect()
        });
        reqs.extend(PUBLIC.with(|p| p.borrow_mut().take().map(|(_, r)| r)));
        for r in reqs {
            abort_req(&r);
        }
    }

    fn register_pagehide_once(w: &web_sys::Window) {
        PAGEHIDE.with(|cell| {
            if cell.borrow().is_some() {
                return;
            }
            let closure =
                Closure::<dyn FnMut(web_sys::Event)>::new(|_e: web_sys::Event| abort_all());
            if w.add_event_listener_with_callback("pagehide", closure.as_ref().unchecked_ref())
                .is_ok()
            {
                *cell.borrow_mut() = Some(closure);
            }
        });
    }

    /// 例外の `name` だけを結果へ写す（`message` は読まない）。無ければ失敗になる。
    fn settled_of_error(pay: bool, err: &JsValue) -> Settled {
        let name = Reflect::get(err, &key("name"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        Settled::from_error_name(pay, &name)
    }

    /// 承認後の応答を閉じる。`details` には触れず `complete("success")` だけを呼ぶ。
    /// どこで失敗しても `Failed`（成功にしない）。
    async fn complete_response(response: JsValue) -> PaymentOutcome {
        let called = Reflect::get(&response, &key("complete"))
            .and_then(|f| f.dyn_into::<Function>())
            .and_then(|f| f.call1(&response, &key("success")));
        let Ok(p) = called else {
            return PaymentOutcome::Failed;
        };
        match JsFuture::from(js_sys::Promise::resolve(&p)).await {
            Ok(_) => PaymentOutcome::TestAuthorized,
            Err(_) => PaymentOutcome::Failed,
        }
    }

    /// `PaymentRequest` を const だけから作り、`show()`（`pay`）か `canMakePayment()` を同期で呼んで、取り消し用の
    /// `PaymentRequest` を返す。確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。`Err` は開始の失敗で、
    /// そのときは `on_done` を呼ばない。呼び出し側は戻ったらすぐ（確定より前に）要求を記録する。
    fn start(pay: bool, on_done: impl FnOnce(Settled) + 'static) -> Result<JsValue, Settled> {
        let unsupported = || Settled::before(pay, PaymentRequestError::Unsupported);
        let window = web_sys::window().ok_or_else(unsupported)?;
        let win_value: JsValue = window.clone().into();
        let ctor = Reflect::get(&win_value, &key("PaymentRequest"))
            .ok()
            .and_then(|v| v.dyn_into::<Function>().ok())
            .filter(|_| window.is_secure_context())
            .ok_or_else(unsupported)?;

        // 支払い方法と金額は const の parse 結果だけを渡す。
        let (Ok(method), Ok(details)) = (
            js_sys::JSON::parse(METHOD_DATA_JSON),
            js_sys::JSON::parse(DETAILS_JSON),
        ) else {
            return Err(Settled::before(pay, INTERNAL));
        };
        let req = Reflect::construct(&ctor, &Array::of2(&method, &details))
            .map_err(|err| settled_of_error(pay, &err))?;
        register_pagehide_once(&window);

        // transient activation を保つため、ここまでに await を挟まない。
        let promise = call0(&req, if pay { "show" } else { "canMakePayment" })
            .map_err(|err| settled_of_error(pay, &err))?;
        wasm_bindgen_futures::spawn_local(async move {
            let settled = match JsFuture::from(js_sys::Promise::resolve(&promise)).await {
                Ok(response) if pay => Settled::Pay(Ok(complete_response(response).await)),
                Ok(v) => Settled::Check(v.as_bool().ok_or(INTERNAL)),
                Err(err) => settled_of_error(pay, &err),
            };
            on_done(settled);
        });
        Ok(req)
    }

    /// 画面の `(mount_id, generation)` を発送済みにする。既に同じ世代を発送していれば `false`（何もしない）。
    pub(crate) fn mark_dispatched(mount_id: u64, generation: u64) -> bool {
        DISPATCHED.with(|d| {
            let mut d = d.borrow_mut();
            if d.get(&mount_id).map(|e| e.0) == Some(generation) {
                return false;
            }
            d.insert(mount_id, (generation, None));
            true
        })
    }

    /// 画面の要求を 1 件出す。確定したら要求を外してから `on_done` を呼ぶ（世代が違えば新しい要求のものなので触らない）。
    pub(crate) fn start_screen(
        mount_id: u64,
        generation: u64,
        pay: bool,
        on_done: impl FnOnce(Settled) + 'static,
    ) -> Result<(), Settled> {
        let req = start(pay, move |settled| {
            DISPATCHED.with(|d| {
                if let Some(e) = d.borrow_mut().get_mut(&mount_id)
                    && e.0 == generation
                {
                    e.1 = None;
                }
            });
            on_done(settled);
        })?;
        DISPATCHED.with(|d| {
            if let Some(e) = d.borrow_mut().get_mut(&mount_id)
                && e.0 == generation
            {
                e.1 = Some(req);
            }
        });
        Ok(())
    }

    /// 公開入口の要求（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    /// 決済シートのときだけ取り消し用に要求を覚える。
    pub(crate) fn begin_request(request_id: u64, pay: bool) -> Result<(), Settled> {
        let req = start(pay, move |settled| {
            PUBLIC.with(|p| {
                let mut cell = p.borrow_mut();
                if cell.as_ref().is_some_and(|(id, _)| *id == request_id) {
                    *cell = None;
                }
            });
            // discard 済みでも slot は届いた結果で確定し（持ち主はいない）、次の開始が置き換えて捨てる。
            bridge::deliver_settled(request_id, settled);
        })?;
        if pay {
            PUBLIC.with(|p| *p.borrow_mut() = Some((request_id, req)));
        }
        Ok(())
    }

    /// 公開入口の進行中の決済シートを取り消す（`driver::discard_payment` から）。`AbortError` が `Cancelled` として確定する。
    pub(crate) fn abort_public(request_id: u64) {
        let req = PUBLIC.with(|p| {
            let mut cell = p.borrow_mut();
            if cell.as_ref().is_some_and(|(id, _)| *id == request_id) {
                cell.take().map(|(_, r)| r)
            } else {
                None
            }
        });
        if let Some(r) = req {
            abort_req(&r);
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    abort_public, begin_request, mark_dispatched, register_release, start_screen,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_error_name_is_success() {
        for name in [
            "AbortError",
            "NotSupportedError",
            "SecurityError",
            "NotAllowedError",
            "InvalidStateError",
            "TypeError",
            "",
            "Whatever",
        ] {
            assert_ne!(
                Settled::from_error_name(true, name),
                Settled::Pay(Ok(PaymentOutcome::TestAuthorized))
            );
            assert!(matches!(
                Settled::from_error_name(false, name),
                Settled::Check(Err(_))
            ));
        }
    }

    #[test]
    fn check_reject_is_unsupported_or_failure_not_cancel() {
        for name in ["NotSupportedError", "SecurityError"] {
            assert_eq!(
                Settled::from_error_name(false, name),
                Settled::Check(Err(PaymentRequestError::Unsupported))
            );
        }
        for name in ["AbortError", "NotAllowedError", ""] {
            assert_eq!(
                Settled::from_error_name(false, name),
                Settled::Check(Err(PaymentRequestError::Internal("payment_request failed")))
            );
        }
        assert_eq!(
            Settled::from_error_name(true, "AbortError"),
            Settled::Pay(Ok(PaymentOutcome::Cancelled))
        );
        assert_eq!(
            Settled::before(true, PaymentRequestError::Unsupported),
            Settled::Pay(Err(PaymentRequestError::Unsupported))
        );
    }
}

//! digital-credentials の Web 経路（`navigator.credentials.get({ digital })`。旧 #959、#1510 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ要求（`browser::start`）を使う。
//! - 公開入口: `driver::begin_digital_credentials` が [`begin_request`] で呼び、結果を `driver::bridge::SLOT` へ置く。
//!   `driver::discard_digital_credentials` は [`abort_public`] で取り消しも依頼する
//! - 画面 effect: `driver` の wasm32 版 `digital_credentials_effect`（DOM 出力の画面）が [`mark_dispatched`] と
//!   [`start_screen`] を呼び、結果を画面へ返す
//!
//! 契約（事前判定・写像・busy・discard・`pagehide`）は `contract.rs` の「Web（wasm32）」節が正。
//! **本人確認・年齢確認の根拠にしてはならない**（応答の署名・発行者・nonce は検証しない）。
//!
//! # ライフサイクル
//!
//! `get()` はクリックから続く同期区間で呼ぶ（呼ぶ前に `await` を挟まない。transient activation のため）。
//! 要求ごとに `AbortController` を持ち、画面のマウント破棄（画面の要求だけ）・`pagehide`（bfcache 退避を含む。画面と公開入口の両方）・
//! 公開入口の discard で `abort()` する。取り消した要求も `AbortError`（`Cancelled`）で通常どおり確定させ、
//! slot と印は確定まで残す（次の開始は busy）。アプリ側の期限は置かない（利用者が OS の画面を閉じるまで待つ）。
//! 画面の effect はマイクロタスクへ退避されて同じ世代を再観測するため、マウントごとの発送済み世代で二重に発送しない。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 契約は `contract.rs` の doc を参照。応答の中身（`data`）・例外の `message`・nonce は画面にも `console` にも storage にも出さない。
//! 読むのは例外の `name`、応答の `protocol` と `data` の有無だけ。

use crate::contract::CredentialOutcome;
use crate::error::DigitalCredentialsError;

/// 確定した結果（`driver::bridge::Outcome` と同じ）。
type Outcome = Result<CredentialOutcome, DigitalCredentialsError>;

/// 開始の失敗。結果は届かない。`get()` を呼ぶ前の失敗と、`get()` の同期例外を分ける
/// （公開入口は同期例外を `Internal` に、画面は移す前と同じく reject と同じ表で写す。`contract.rs` の「Web（wasm32）」）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug)]
pub(crate) enum StartError {
    /// 事前判定・乱数・`AbortController`・options の組み立ての失敗。
    Before(DigitalCredentialsError),
    /// `get()` の同期例外を例外名で写した値。
    Threw(Outcome),
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl StartError {
    /// 公開入口の `begin` が返す失敗。同期例外は例外名によらず `Internal`（`Ok` を返さない）。
    pub(crate) fn for_public(self) -> DigitalCredentialsError {
        match self {
            Self::Before(e) => e,
            Self::Threw(_) => DigitalCredentialsError::Internal("digital_credentials failed"),
        }
    }

    /// 画面へ返す結果（移す前の `fandhe-web-dom` と同じ）。
    pub(crate) fn for_screen(self) -> Outcome {
        match self {
            Self::Before(e) => Err(e),
            Self::Threw(o) => o,
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Function, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{AbortController, CredentialRequestOptions};

    use super::{Outcome, StartError};
    use crate::contract::{
        FEATURE, NONCE_LEN, PROTOCOL, outcome_from_dom_error, outcome_from_response, request_json,
    };
    use crate::driver::bridge;
    use crate::error::DigitalCredentialsError;

    /// 画面のマウントごとの発送済みの（世代, 取り消し用コントローラ）。同じ世代を二重に発送しない。
    type Entry = (u64, Option<AbortController>);

    /// `pagehide` 購読クロージャの型。
    type PagehideClosure = Closure<dyn FnMut(web_sys::Event)>;

    thread_local! {
        static DISPATCHED: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
        /// 公開入口の進行中の要求（要求 id と取り消し用のコントローラ）。
        static PUBLIC: RefCell<Option<(u64, AbortController)>> = const { RefCell::new(None) };
        /// `pagehide` 購読（初回の要求で 1 度だけ登録し、ページの寿命まで持つ）。
        static PAGEHIDE: RefCell<Option<PagehideClosure>> = const { RefCell::new(None) };
    }

    const INTERNAL: DigitalCredentialsError =
        DigitalCredentialsError::Internal("digital_credentials failed");

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）に画面の進行中の要求を取り消し、記録を解放する。
    /// slot と印は `AbortError` の確定（`driver` の完了クロージャ）が空ける。
    fn release_mount(mount_id: u64) {
        if let Some((_, Some(ctrl))) = DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id)) {
            ctrl.abort();
        }
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(FEATURE, release_mount);
    }

    /// 画面と公開入口の進行中の要求を全て取り消す（`pagehide`）。画面の発送済み世代は残す（復帰後の二重発送防止）。
    fn abort_all() {
        let mut ctrls: Vec<AbortController> = DISPATCHED.with(|d| {
            d.borrow_mut()
                .values_mut()
                .filter_map(|e| e.1.take())
                .collect()
        });
        ctrls.extend(PUBLIC.with(|p| p.borrow_mut().take().map(|(_, c)| c)));
        for c in ctrls {
            c.abort();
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

    fn get(target: &JsValue, name: &str) -> Option<JsValue> {
        Reflect::get(target, &JsValue::from_str(name))
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
    }

    /// 例外の `name` だけを結果へ写す（`message` は読まない）。無ければ `Internal` になる。
    fn outcome_of_error(err: &JsValue) -> Outcome {
        let name = get(err, "name")
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        outcome_from_dom_error(&name)
    }

    /// 事前判定。使える環境でなければ `Unsupported`、判定自体が例外なら `Internal`。
    fn precheck(window: &web_sys::Window) -> Result<(), DigitalCredentialsError> {
        let unsupported = DigitalCredentialsError::Unsupported(FEATURE);
        let nav: JsValue = window.navigator().into();
        let win: JsValue = window.clone().into();
        if !window.is_secure_context() || get(&nav, "credentials").is_none() {
            return Err(unsupported);
        }
        let Some(dc) = get(&win, "DigitalCredential").filter(|v| v.is_function()) else {
            return Err(unsupported);
        };
        let Some(allows) =
            get(&dc, "userAgentAllowsProtocol").and_then(|v| v.dyn_into::<Function>().ok())
        else {
            return Err(unsupported);
        };
        match allows.call1(&dc, &JsValue::from_str(PROTOCOL)) {
            Ok(v) if v.as_bool() == Some(true) => Ok(()),
            Ok(_) => Err(unsupported),
            Err(_) => Err(INTERNAL),
        }
    }

    /// 解決値から (protocol, data の有無) を取り出す。`DigitalCredential` 以外は (None, false)。
    /// `data` の中身は読まない。
    fn inspect(value: &JsValue) -> (Option<String>, bool) {
        let Some(win) = web_sys::window() else {
            return (None, false);
        };
        let win: JsValue = win.into();
        let is_dc = get(&win, "DigitalCredential")
            .and_then(|dc| get(&dc, "prototype"))
            .and_then(|p| p.dyn_into::<js_sys::Object>().ok())
            .zip(value.dyn_ref::<js_sys::Object>())
            .is_some_and(|(proto, obj)| proto.is_prototype_of(obj));
        if !is_dc {
            return (None, false);
        }
        let protocol = get(value, "protocol").and_then(|v| v.as_string());
        (protocol, get(value, "data").is_some())
    }

    /// 事前判定を通してから `get({ digital, signal })` を同期で呼び、取り消し用のコントローラを返す。
    /// 確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。`Err` のときは `on_done` を呼ばない。
    /// 呼び出し側は戻ったらすぐ（確定より前に）コントローラを記録する。
    fn start(on_done: impl FnOnce(Outcome) + 'static) -> Result<AbortController, StartError> {
        let window = web_sys::window().ok_or(StartError::Before(
            DigitalCredentialsError::Unsupported(FEATURE),
        ))?;
        precheck(&window).map_err(StartError::Before)?;

        let mut nonce = [0u8; NONCE_LEN];
        let random_ok = window
            .crypto()
            .ok()
            .is_some_and(|c| c.get_random_values_with_u8_array(&mut nonce).is_ok());
        if !random_ok {
            return Err(StartError::Before(INTERNAL));
        }
        let parsed =
            js_sys::JSON::parse(&request_json(&nonce)).map_err(|_| StartError::Before(INTERNAL))?;
        let ctrl = AbortController::new().map_err(|_| StartError::Before(INTERNAL))?;
        let options = CredentialRequestOptions::new();
        Reflect::set(&options, &JsValue::from_str("digital"), &parsed)
            .map_err(|_| StartError::Before(INTERNAL))?;
        options.set_signal(&ctrl.signal());
        register_pagehide_once(&window);

        // transient activation を保つため、ここまでに await を挟まない。
        let promise = window
            .navigator()
            .credentials()
            .get_with_options(&options)
            .map_err(|err| StartError::Threw(outcome_of_error(&err)))?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match JsFuture::from(promise).await {
                Ok(v) => {
                    let (protocol, has_data) = inspect(&v);
                    outcome_from_response(protocol.as_deref(), has_data)
                }
                Err(err) => outcome_of_error(&err),
            };
            on_done(result);
        });
        Ok(ctrl)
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

    /// 画面の要求を 1 件出す。確定したらコントローラを外してから `on_done` を呼ぶ（世代が違えば新しい要求のものなので触らない）。
    pub(crate) fn start_screen(
        mount_id: u64,
        generation: u64,
        on_done: impl FnOnce(Outcome) + 'static,
    ) -> Result<(), StartError> {
        let ctrl = start(move |result| {
            DISPATCHED.with(|d| {
                if let Some(e) = d.borrow_mut().get_mut(&mount_id)
                    && e.0 == generation
                {
                    e.1 = None;
                }
            });
            on_done(result);
        })?;
        DISPATCHED.with(|d| {
            if let Some(e) = d.borrow_mut().get_mut(&mount_id)
                && e.0 == generation
            {
                e.1 = Some(ctrl);
            }
        });
        Ok(())
    }

    /// 公開入口の要求（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_request(request_id: u64) -> Result<(), DigitalCredentialsError> {
        let ctrl = start(move |result| {
            PUBLIC.with(|p| {
                let mut cell = p.borrow_mut();
                if cell.as_ref().is_some_and(|(id, _)| *id == request_id) {
                    *cell = None;
                }
            });
            // discard 済みでも slot は届いた結果で確定し（持ち主はいない）、次の開始が置き換えて捨てる。
            bridge::SLOT.deliver(request_id, result);
            fandhe_runtime::request_repaint();
        })
        .map_err(StartError::for_public)?;
        PUBLIC.with(|p| *p.borrow_mut() = Some((request_id, ctrl)));
        Ok(())
    }

    /// 公開入口の進行中の要求を取り消す（`driver::discard_digital_credentials` から）。`AbortError` が `Cancelled` として確定する。
    pub(crate) fn abort_public(request_id: u64) {
        let ctrl = PUBLIC.with(|p| {
            let mut cell = p.borrow_mut();
            if cell.as_ref().is_some_and(|(id, _)| *id == request_id) {
                cell.take().map(|(_, c)| c)
            } else {
                None
            }
        });
        if let Some(c) = ctrl {
            c.abort();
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
    fn public_never_turns_a_sync_exception_into_success() {
        for threw in [
            Ok(CredentialOutcome::Responded),
            Ok(CredentialOutcome::NotShared),
            Ok(CredentialOutcome::Cancelled),
            Err(DigitalCredentialsError::Internal("x")),
        ] {
            assert_eq!(
                StartError::Threw(threw).for_public(),
                DigitalCredentialsError::Internal("digital_credentials failed")
            );
        }
        let unsupported = DigitalCredentialsError::Unsupported(crate::contract::FEATURE);
        assert_eq!(StartError::Before(unsupported).for_public(), unsupported);
    }

    #[test]
    fn screen_maps_sync_exception_like_a_reject() {
        assert_eq!(
            StartError::Threw(Ok(CredentialOutcome::NotShared)).for_screen(),
            Ok(CredentialOutcome::NotShared)
        );
        let internal = DigitalCredentialsError::Internal("digital_credentials failed");
        assert_eq!(StartError::Before(internal).for_screen(), Err(internal));
    }
}

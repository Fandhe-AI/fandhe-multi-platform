//! passkey-signin の Web 経路（WebAuthn の `navigator.credentials.create()` / `get()`。旧 #344、#1510 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ要求（`browser::start`）を使う。
//! - 公開入口: `driver::begin_passkey_signin` が [`begin_request`] で呼び、結果を `driver::bridge::SLOT` へ置く。
//!   `driver::discard_passkey_signin` は [`abort_public`] で取り消しも依頼する
//! - 画面 effect: `driver` の wasm32 版 `passkey_signin_effect`（DOM 出力の画面）が [`mark_dispatched`] と
//!   [`start_screen`] を呼び、結果を画面へ返す
//!
//! 契約（事前判定・要求・写像・busy・discard・`pagehide`）は `contract.rs` の「Web（wasm32）」節が正。
//! サーバー検証なしのデモで、`AssertionReturned` は**サインインの成立ではない**（署名・rpIdHash は検証しない）。
//!
//! # RP ID と origin
//!
//! `rp.id` / `rpId` は指定せず、ブラウザがオリジンのドメインから決める。応答の整合確認に渡す RP ID は
//! `location.hostname` で、利用者の入力や応答の値は使わない。`clientDataJSON` の `origin` と `crossOrigin` は照合しない
//! （照合するのは `type` と `challenge` だけ。origin と RP ID の関係の強制はブラウザ自身が行う。既知の天井）。
//!
//! # ライフサイクル
//!
//! `create` / `get` はクリックから続く同期区間で呼ぶ（呼ぶ前に `await` を挟まない。transient activation のため）。
//! 要求ごとに `AbortController` を持ち、画面のマウント破棄（画面の要求だけ）・`pagehide`（bfcache 退避を含む。画面と公開入口の両方）・
//! 公開入口の discard で `abort()` する。取り消した要求も `AbortError`（`NotAllowed`）で通常どおり確定させ、
//! slot は確定まで残す（画面の要求は印も。次の開始は busy）。アプリ側の期限は置かない（OS 側の期限に従う）。
//! 画面の effect はマイクロタスクへ退避されて同じ世代を再観測するため、マウントごとの発送済み世代で二重に発送しない。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 契約は `contract.rs` の doc を参照。例外は `name` だけを見る。`message`・challenge・user.id・資格情報 ID・署名・
//! `clientDataJSON` は画面にも `console` にも storage にも出さない（security.md A09）。

use crate::contract::PasskeyOutcome;
use crate::error::PasskeySigninError;

/// 確定した結果（`driver::bridge::Outcome` と同じ）。
type Outcome = Result<PasskeyOutcome, PasskeySigninError>;

/// 開始の失敗。結果は届かない。`create` / `get` を呼ぶ前の失敗と、その同期例外を分ける
/// （公開入口は同期例外を `Unsupported` か `Internal` に、画面は移す前と同じく reject と同じ表で写す。`contract.rs` の「Web（wasm32）」）。
#[derive(Debug)]
pub(crate) enum StartError {
    /// 事前判定・RP ID・乱数・`AbortController` の失敗。
    Before(PasskeySigninError),
    /// `create` / `get` の同期例外を例外名で写した値。
    Threw(Outcome),
}

impl StartError {
    /// 公開入口の `begin` が返す失敗。同期例外は `Unsupported` に写る名前だけ `Unsupported`、ほかは `Internal`（`Ok` を返さない）。
    pub(crate) fn for_public(self) -> PasskeySigninError {
        match self {
            Self::Before(e) => e,
            Self::Threw(Err(PasskeySigninError::Unsupported)) => PasskeySigninError::Unsupported,
            Self::Threw(_) => PasskeySigninError::Internal,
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

    use js_sys::{Array, Reflect, Uint8Array};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        AbortController, AuthenticatorAssertionResponse, AuthenticatorAttestationResponse,
        AuthenticatorResponse, AuthenticatorSelectionCriteria, CredentialCreationOptions,
        CredentialRequestOptions, PublicKeyCredential, PublicKeyCredentialCreationOptions,
        PublicKeyCredentialParameters, PublicKeyCredentialRequestOptions,
        PublicKeyCredentialRpEntity, PublicKeyCredentialType, PublicKeyCredentialUserEntity,
        UserVerificationRequirement,
    };

    use super::{Outcome, StartError};
    use crate::contract::{
        CHALLENGE_LEN, Challenge, DEMO_USER_NAME, PasskeyOp, PasskeyOutcome, RP_NAME, USER_ID_LEN,
        outcome_from_dom_error, verify_response,
    };
    use crate::driver::bridge;
    use crate::error::PasskeySigninError;

    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "passkey-signin";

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

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）に画面の進行中の要求を取り消し、記録を解放する。
    /// slot と印は `AbortError` の確定（`driver` の完了クロージャ）が空ける。
    fn release_mount(mount_id: u64) {
        if let Some((_, Some(ctrl))) = DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id)) {
            ctrl.abort();
        }
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(RELEASE_KEY, release_mount);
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

    fn has_property(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name))
            .map(|v| !v.is_undefined() && !v.is_null())
            .unwrap_or(false)
    }

    /// 例外の `name` だけを結果へ写す（`message` は読まない）。無ければ `Internal` になる。
    fn outcome_of_error(err: &JsValue) -> Outcome {
        let name = Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        outcome_from_dom_error(&name)
    }

    fn random(w: &web_sys::Window, buf: &mut [u8]) -> bool {
        w.crypto()
            .ok()
            .is_some_and(|c| c.get_random_values_with_u8_array(buf).is_ok())
    }

    /// 応答を取り出して整合確認を通す。通ったときだけ成功を返す。
    fn check(
        op: PasskeyOp,
        challenge: &Challenge,
        rp_id: &str,
        cred: &PublicKeyCredential,
    ) -> Outcome {
        const BAD: PasskeySigninError = PasskeySigninError::InvalidInput;
        let response: AuthenticatorResponse = cred.response();
        let client_data = Uint8Array::new(&response.client_data_json()).to_vec();
        let raw_id = Uint8Array::new(&cred.raw_id()).to_vec();
        let (auth_data, signature) = match op {
            PasskeyOp::Register => {
                let r: &AuthenticatorAttestationResponse = response.unchecked_ref();
                // 取れない古いブラウザは失敗にする（成功にしない）。
                let buf = r.get_authenticator_data().map_err(|_| BAD)?;
                (Uint8Array::new(&buf).to_vec(), None)
            }
            PasskeyOp::SignIn => {
                let r: &AuthenticatorAssertionResponse = response.unchecked_ref();
                (
                    Uint8Array::new(&r.authenticator_data()).to_vec(),
                    Some(Uint8Array::new(&r.signature()).to_vec()),
                )
            }
        };
        let summary = verify_response(
            op,
            challenge,
            rp_id,
            raw_id,
            &client_data,
            &auth_data,
            signature.as_deref(),
        )?;
        Ok(match op {
            PasskeyOp::Register => PasskeyOutcome::Registered(summary),
            PasskeyOp::SignIn => PasskeyOutcome::AssertionReturned(summary),
        })
    }

    /// 事前判定を通してから `create` / `get` を同期で呼び、取り消し用のコントローラを返す。
    /// 確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。`Err` のときは `on_done` を呼ばない。
    /// 呼び出し側は戻ったらすぐ（確定より前に）コントローラを記録する。
    fn start(
        op: PasskeyOp,
        on_done: impl FnOnce(Outcome) + 'static,
    ) -> Result<AbortController, StartError> {
        let before = StartError::Before;
        let window = web_sys::window().ok_or(before(PasskeySigninError::Unsupported))?;
        let nav_value: JsValue = window.navigator().into();
        let win_value: JsValue = window.clone().into();
        if !window.is_secure_context()
            || !has_property(&nav_value, "credentials")
            || !has_property(&win_value, "PublicKeyCredential")
        {
            return Err(before(PasskeySigninError::Unsupported));
        }
        // RP ID はページの origin から決める。取れなければ成功にしない。
        let rp_id = window
            .location()
            .hostname()
            .ok()
            .filter(|h| !h.is_empty())
            .ok_or(before(PasskeySigninError::Internal))?;

        // バッファは create / get の呼び出しが返るまで生かす（wasm メモリのビューを渡すため）。
        let mut challenge = [0u8; CHALLENGE_LEN];
        let mut user_id = [0u8; USER_ID_LEN];
        if !random(&window, &mut challenge) || !random(&window, &mut user_id) {
            return Err(before(PasskeySigninError::Internal));
        }
        let expected = Challenge::from_bytes(challenge);
        let ctrl = AbortController::new().map_err(|_| before(PasskeySigninError::Internal))?;
        register_pagehide_once(&window);

        // transient activation を保つため、ここまでに await を挟まない。
        let credentials = window.navigator().credentials();
        let promise = match op {
            PasskeyOp::Register => {
                let rp = PublicKeyCredentialRpEntity::new(RP_NAME);
                let user = PublicKeyCredentialUserEntity::new_with_u8_slice(
                    DEMO_USER_NAME,
                    DEMO_USER_NAME,
                    &mut user_id,
                );
                let params = Array::new();
                params.push(&PublicKeyCredentialParameters::new(
                    -7,
                    PublicKeyCredentialType::PublicKey,
                ));
                params.push(&PublicKeyCredentialParameters::new(
                    -257,
                    PublicKeyCredentialType::PublicKey,
                ));
                let selection = AuthenticatorSelectionCriteria::new();
                selection.set_user_verification(UserVerificationRequirement::Required);
                selection.set_resident_key("required");
                selection.set_require_resident_key(true);
                let options = PublicKeyCredentialCreationOptions::new_with_u8_slice(
                    &mut challenge,
                    &params.into(),
                    &rp,
                    &user,
                );
                options.set_authenticator_selection(&selection);
                let req = CredentialCreationOptions::new();
                req.set_public_key(&options);
                req.set_signal(&ctrl.signal());
                credentials.create_with_options(&req)
            }
            PasskeyOp::SignIn => {
                let options = PublicKeyCredentialRequestOptions::new_with_u8_slice(&mut challenge);
                options.set_user_verification(UserVerificationRequirement::Required);
                let req = CredentialRequestOptions::new();
                req.set_public_key(&options);
                req.set_signal(&ctrl.signal());
                credentials.get_with_options(&req)
            }
        }
        .map_err(|err| StartError::Threw(outcome_of_error(&err)))?;

        wasm_bindgen_futures::spawn_local(async move {
            let result = match JsFuture::from(promise).await {
                Ok(v) => match v.dyn_into::<PublicKeyCredential>() {
                    Ok(cred) => check(op, &expected, &rp_id, &cred),
                    Err(_) => Err(PasskeySigninError::Internal),
                },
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
        op: PasskeyOp,
        on_done: impl FnOnce(Outcome) + 'static,
    ) -> Result<(), StartError> {
        let ctrl = start(op, move |result| {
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
    pub(crate) fn begin_request(request_id: u64, op: PasskeyOp) -> Result<(), PasskeySigninError> {
        let ctrl = start(op, move |result| {
            PUBLIC.with(|p| {
                let mut cell = p.borrow_mut();
                if cell.as_ref().is_some_and(|(id, _)| *id == request_id) {
                    *cell = None;
                }
            });
            // discard 済みでも slot は届いた結果で確定し（持ち主はいない）、次の開始が置き換えて捨てる。
            bridge::deliver(request_id, result);
            fandhe_runtime::request_repaint();
        })
        .map_err(StartError::for_public)?;
        PUBLIC.with(|p| *p.borrow_mut() = Some((request_id, ctrl)));
        Ok(())
    }

    /// 公開入口の進行中の要求を取り消す（`driver::discard_passkey_signin` から）。`AbortError` が `NotAllowed` として確定する。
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
    use crate::contract::{CredentialId, PasskeySummary};

    fn summary() -> PasskeySummary {
        PasskeySummary {
            rp_id: "localhost".into(),
            credential_id: CredentialId::from_bytes(vec![1]),
            user_present: true,
            user_verified: true,
            signature_len: Some(64),
        }
    }

    #[test]
    fn public_never_turns_a_sync_exception_into_success() {
        for threw in [
            Ok(PasskeyOutcome::Registered(summary())),
            Ok(PasskeyOutcome::AssertionReturned(summary())),
            Ok(PasskeyOutcome::NotAllowed),
            Err(PasskeySigninError::Internal),
            Err(PasskeySigninError::InvalidInput),
        ] {
            assert_eq!(
                StartError::Threw(threw).for_public(),
                PasskeySigninError::Internal
            );
        }
        assert_eq!(
            StartError::Threw(Err(PasskeySigninError::Unsupported)).for_public(),
            PasskeySigninError::Unsupported
        );
        assert_eq!(
            StartError::Before(PasskeySigninError::Unsupported).for_public(),
            PasskeySigninError::Unsupported
        );
    }

    #[test]
    fn screen_maps_sync_exception_like_a_reject() {
        assert_eq!(
            StartError::Threw(Ok(PasskeyOutcome::NotAllowed)).for_screen(),
            Ok(PasskeyOutcome::NotAllowed)
        );
        assert_eq!(
            StartError::Before(PasskeySigninError::Internal).for_screen(),
            Err(PasskeySigninError::Internal)
        );
    }
}

//! biometric-auth の Web 経路（WebAuthn の `navigator.credentials.create()` / `get()`。旧 #909、#1510 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1。画面用の文言への写像 [`screen_outcome`] は
//! `driver` の画面用の写像を使う）。2 つの入口が同じ要求（`browser::start`）を使う。
//! - 公開入口: `driver::begin_biometric_auth` が [`begin_request`] で呼び、結果を `driver::bridge::SLOT` へ置く。
//!   `driver::discard_biometric_auth` は [`abort_public`] で取り消しも依頼する
//! - 画面 effect: `driver` の wasm32 版 `biometric_check_effect`（DOM 出力の画面）が [`mark_dispatched`] と
//!   [`start_screen`] を呼び、結果を画面へ返す
//!
//! 契約（入口・開始の失敗・結果の写像・busy・discard）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # サーバー無し・端末ローカル確認に限る
//!
//! 本実装にはサーバー側の資格情報検証が無い。「認証した」は `create` / `get` が成功し、`authenticatorAttachment` が
//! `"platform"` で、返ってきた `authenticatorData` の user verification（UV）フラグ（0x04）が立っていることだけで判定する
//! （platform authenticator が本人確認を行った、という端末ローカルの事実の確認に限る）。challenge への署名・attestation は
//! 検証しない（そのためのサーバーを持たない）。公開鍵・署名・attestationObject・userHandle は保持しない。
//! 保持するのは登録時の credential ID のみ（`localStorage`）。
//!
//! # UV フラグは生体認証を意味しない（既知の天井）
//!
//! WebAuthn の user verification は仕様上 PIN・パスワード等も含み（<https://www.w3.org/TR/webauthn-3/#user-verification>）、
//! Windows Hello を PIN のみで設定した端末では PIN 入力でも UV フラグが立つ。ブラウザ側 API には「生体で確認したか」を
//! 区別する標準的な手段が無いため、UV フラグが立てば `Authenticated` を返す（Web の「認証した」は「生体認証した」ではなく
//! 「OS が本人確認に成功したと判定した」。対応表 `docs/device/capabilities/biometric-auth.json` の web 欄も同じ区別を書く）。
//! ponytail: ブラウザ側で生体方式を区別する標準 API が無い以上これが技術的な天井。UA が方式を返すようになれば区別を足す。
//!
//! # 再認証は端末内の platform authenticator に限定する
//!
//! 登録（`create`）は `authenticatorAttachment: "platform"` で端末内の authenticator に絞るが、`get` の `allowCredentials` は
//! `transports` を指定しないと `hybrid`（QR コード経由で別端末を使う）を含む全 transport を許す。同じ passkey が別端末に
//! 同期されている環境では、別端末で本人確認しても成功しうる
//! （<https://www.w3.org/TR/webauthn-3/#dom-publickeycredential-authenticatorattachment>）。そのため
//! `allowCredentials[].transports` を `["internal"]` に絞り、さらに成功時の `authenticatorAttachment` が `"platform"` で
//! あることを UV フラグ判定より前に確かめる（[`attachment_is_platform`]）。`"platform"` でない・未定義は成功にしない。
//!
//! # ライフサイクル
//!
//! `create` / `get` はクリックから続く同期区間で呼ぶ（呼ぶ前に `await` を挟まない。transient activation のため）。
//! 公開入口の要求だけ `AbortController` を持ち、discard で `abort()` する。画面のマウント破棄・`pagehide` では取り消さない
//! （移す前と同じ。reject の表に `AbortError` の行が無く、取り消すと公開側に `Ok(Failed)` が届くため）。
//! アプリ側の期限は置かない（`timeout` も設定しない）。画面の effect はマイクロタスクへ退避されて同じ世代を再観測するため、
//! マウントごとの発送済み世代で二重に発送しない。`NotAllowedError` は authenticator 側で credential が消えたときと
//! キャンセルを区別できない（プライバシー仕様。ponytail: 復旧は `localStorage` のキー削除。自動再登録はしない）。
//!
//! 例外は `name` だけを見る。`message`・challenge・公開鍵・署名・`clientDataJSON` は画面にも `console` にも
//! storage にも出さない（security.md A09）。

use crate::contract::AuthOutcome;
use crate::driver::bridge::BUSY;
use crate::error::BiometricAuthError;
use fandhe_core::screens::biometric_check::AuthOutcome as CoreAuthOutcome;

/// 確定した結果（wasm32 の `driver::bridge::Outcome` と同じ）。
type Outcome = Result<AuthOutcome, BiometricAuthError>;

/// `localStorage` を読めない・保存できない（`contract` の「Web（wasm32）」）。
pub(crate) const STORAGE_FAILED: BiometricAuthError =
    BiometricAuthError::Internal("biometric storage");
/// `authenticatorAttachment` が `"platform"` でない・未定義。
pub(crate) const NOT_PLATFORM_FAILED: BiometricAuthError =
    BiometricAuthError::Internal("biometric attachment");
/// `authenticatorData` を取れない。
pub(crate) const AUTH_DATA_FAILED: BiometricAuthError =
    BiometricAuthError::Internal("biometric auth data");
/// 公開入口で、`create` / `get` の同期例外（`SecurityError` 以外）・`AbortController` を作れない。
pub(crate) const START_FAILED: BiometricAuthError = BiometricAuthError::Internal("biometric start");

/// 非対応ブラウザ・secure context 外・`navigator.credentials` が無い・乱数を取れないときの画面の案内（移す前と同じ）。
const UNAVAILABLE_TEXT: &str =
    "このブラウザ・接続では生体認証を使えません（https か localhost が必要）";
/// `localStorage` が使えない（登録済み credential ID を保持できない）ときの画面の案内（移す前と同じ）。
const STORAGE_TEXT: &str = "このブラウザでは認証情報を保持できません";
/// `authenticatorData` を取得できなかった（古い Safari 等）ときの画面の案内（移す前と同じ）。
const AUTH_DATA_TEXT: &str = "認証データを確認できませんでした";
/// `authenticatorAttachment` が `"platform"` ではなかったときの画面の案内（移す前と同じ）。
const NOT_PLATFORM_TEXT: &str =
    "この端末の生体認証・PIN で確認できませんでした（別の端末で確認された可能性があります）";
/// 公開入口・別の画面の要求が処理中のときの画面の案内。
const BUSY_TEXT: &str = "他の生体認証が処理中です。完了後にもう一度お試しください";

/// 確定した結果を画面の表示へ写す。Web 固有の失敗は移す前の `fandhe-web-dom` と同じ文言にし、
/// それ以外は `driver` の画面用の写像（ネイティブと共通）に任せる。
pub(crate) fn screen_outcome(result: Outcome) -> Result<CoreAuthOutcome, String> {
    let text = match result {
        Err(BiometricAuthError::Unsupported) => UNAVAILABLE_TEXT,
        Err(e) if e == STORAGE_FAILED => STORAGE_TEXT,
        Err(e) if e == AUTH_DATA_FAILED => AUTH_DATA_TEXT,
        Err(e) if e == NOT_PLATFORM_FAILED => NOT_PLATFORM_TEXT,
        Err(e) if e == BUSY => BUSY_TEXT,
        other => return crate::driver::to_outcome(other),
    };
    Err(text.to_string())
}

/// `authenticatorData` の flags バイト（0-indexed で 32）の UV ビット（0x04）を確かめる。
/// rpIdHash（32）+ flags（1）+ signCount（4）の最小 37 バイトに満たなければ `false`（外部入力を検証せず解釈しない、security.md A03）。
pub(crate) fn uv_flag_set(authenticator_data: &[u8]) -> bool {
    authenticator_data.len() >= 37 && authenticator_data[32] & 0x04 != 0
}

/// `authenticatorAttachment` が端末内の platform authenticator か。未定義（古いブラウザ）は安全側（非 platform）に倒す。
pub(crate) fn attachment_is_platform(attachment: Option<&str>) -> bool {
    attachment == Some("platform")
}

/// reject の例外の `name` と `isUserVerifyingPlatformAuthenticatorAvailable()` の結果（取れなければ `None`）を結果へ写す
/// （`contract` の「Web（wasm32）」の表）。`NotAllowedError` はキャンセルと「使えない」の両方の原因になりうるため可否で分ける。
/// どの行も `Authenticated` を返さない。
pub(crate) fn outcome_from_error_name(
    name: Option<&str>,
    platform_available: Option<bool>,
) -> Outcome {
    match name {
        Some("NotAllowedError") if platform_available == Some(false) => {
            Ok(AuthOutcome::Unavailable)
        }
        Some("NotAllowedError") => Ok(AuthOutcome::Cancelled),
        Some("NotSupportedError") => Ok(AuthOutcome::Unavailable),
        _ if platform_available == Some(false) => Ok(AuthOutcome::Unavailable),
        Some("SecurityError") => Err(BiometricAuthError::Unsupported),
        _ => Ok(AuthOutcome::Failed),
    }
}

/// バイト列を小文字 hex へ符号化する（credential ID を `localStorage` の文字列値にするだけの最小実装。base64 の依存を足さない）。
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 1 桁の hex 文字を 4 ビット値へ写す（バイト単位で判定し、非 ASCII でも文字境界を跨がない）。
fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// [`encode_hex`] の逆変換。奇数長・非 hex 文字・非 ASCII は `None`（`localStorage` は他スクリプトも書ける外部入力のため検証する、
/// security.md A03）。
pub(crate) fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| Some((hex_digit(chunk[0])? << 4) | hex_digit(chunk[1])?))
        .collect()
}

/// 開始の失敗。結果は届かない。`create` / `get` を呼ぶ前の失敗と、その同期例外を分ける
/// （公開入口は同期例外を `Unsupported` か `Internal("biometric start")` に、画面は移す前と同じく reject と同じ表で写す）。
#[derive(Debug)]
pub(crate) enum StartError {
    /// 事前判定・`localStorage`・乱数・`AbortController` の失敗。
    Before(BiometricAuthError),
    /// `create` / `get` の同期例外を例外名で写した値（可否は取れないので `None` として写す）。
    Threw(Outcome),
}

impl StartError {
    /// 公開入口の `begin` が返す失敗。同期例外は `SecurityError`（`Unsupported` に写る）だけ `Unsupported`、ほかは
    /// `Internal("biometric start")`（`Ok` を返さない）。
    pub(crate) fn for_public(self) -> BiometricAuthError {
        match self {
            Self::Before(e) => e,
            Self::Threw(Err(BiometricAuthError::Unsupported)) => BiometricAuthError::Unsupported,
            Self::Threw(_) => START_FAILED,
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

    use js_sys::{Array, Object, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        AbortController, AuthenticatorAssertionResponse, AuthenticatorAttachment,
        AuthenticatorAttestationResponse, AuthenticatorSelectionCriteria,
        CredentialCreationOptions, CredentialRequestOptions, PublicKeyCredential,
        PublicKeyCredentialCreationOptions, PublicKeyCredentialDescriptor,
        PublicKeyCredentialParameters, PublicKeyCredentialRequestOptions,
        PublicKeyCredentialRpEntity, PublicKeyCredentialType, PublicKeyCredentialUserEntity,
        UserVerificationRequirement,
    };

    use super::{
        AUTH_DATA_FAILED, NOT_PLATFORM_FAILED, Outcome, START_FAILED, STORAGE_FAILED, StartError,
        attachment_is_platform, decode_hex, encode_hex, outcome_from_error_name, uv_flag_set,
    };
    use crate::contract::AuthOutcome;
    use crate::driver::bridge;
    use crate::error::BiometricAuthError;

    /// `localStorage` に登録済み credential ID を保持するキー（移す前と同じ。既存の登録を引き継ぐ）。
    const STORAGE_KEY: &str = "fandhe.biometric_auth.credential_id";
    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "biometric-auth";

    thread_local! {
        /// 画面のマウントごとの発送済みの世代。同じ世代を二重に発送しない。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
        /// 公開入口の進行中の要求（要求 id と取り消し用のコントローラ）。
        static PUBLIC: RefCell<Option<(u64, AbortController)>> = const { RefCell::new(None) };
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）に発送済みの記録だけを解放する。
    /// 進行中の要求は取り消さない（モジュール doc「ライフサイクル」）。slot と印は確定時に `driver` の完了クロージャが空ける。
    fn release_mount(mount_id: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(RELEASE_KEY, release_mount);
    }

    /// 画面の `(mount_id, generation)` を発送済みにする。既に同じ世代を発送していれば `false`（何もしない）。
    pub(crate) fn mark_dispatched(mount_id: u64, generation: u64) -> bool {
        DISPATCHED.with(|d| {
            let mut d = d.borrow_mut();
            if d.get(&mount_id) == Some(&generation) {
                return false;
            }
            d.insert(mount_id, generation);
            true
        })
    }

    /// `target[name]` が `undefined` / `null` でない値として実在するか（型に現れない JS 側の実態を境界で確かめる、security.md A03）。
    fn has_property(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name))
            .map(|value| !value.is_undefined() && !value.is_null())
            .unwrap_or(false)
    }

    /// `window.PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable` が関数として実在するか。
    /// 未定義のまま静的メソッドを呼ぶと同期例外になるため、呼ぶ前に確かめる。
    fn has_platform_authenticator_check(window: &web_sys::Window) -> bool {
        let window_value: JsValue = window.clone().into();
        match Reflect::get(&window_value, &JsValue::from_str("PublicKeyCredential")) {
            Ok(ctor) if !ctor.is_undefined() && !ctor.is_null() => Reflect::get(
                &ctor,
                &JsValue::from_str("isUserVerifyingPlatformAuthenticatorAvailable"),
            )
            .map(|f| f.is_function())
            .unwrap_or(false),
            _ => false,
        }
    }

    /// 例外の `name` だけを読む（`message` は読まない）。
    fn error_name(err: &JsValue) -> Option<String> {
        Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    /// `authenticatorData` を UV フラグへ写す（登録・認証で取り出し方だけが違う）。
    fn extract_uv(response: &JsValue, is_create: bool) -> Result<bool, BiometricAuthError> {
        let buffer = if is_create {
            let resp: &AuthenticatorAttestationResponse = response.unchecked_ref();
            resp.get_authenticator_data()
                .map_err(|_| AUTH_DATA_FAILED)?
        } else {
            let resp: &AuthenticatorAssertionResponse = response.unchecked_ref();
            resp.authenticator_data()
        };
        Ok(uv_flag_set(&Uint8Array::new(&buffer).to_vec()))
    }

    /// 解決値を結果へ写す。`authenticatorAttachment` を UV フラグより前に確かめ、`"platform"` でない・未定義・
    /// `PublicKeyCredential` でない値は成功にしない。登録（`create`）は credential ID の保存まで済んだときだけ成功にする
    /// （保存に失敗すると次も `create` が走り登録を繰り返すため）。
    fn check(value: JsValue, is_create: bool, storage: &web_sys::Storage) -> Outcome {
        let Ok(cred) = value.dyn_into::<PublicKeyCredential>() else {
            return Err(NOT_PLATFORM_FAILED);
        };
        let cred_value: JsValue = cred.clone().into();
        // `web_sys_unstable_apis` を広げないよう、型付き getter ではなく `Reflect` で読む。
        let attachment = Reflect::get(&cred_value, &JsValue::from_str("authenticatorAttachment"))
            .ok()
            .and_then(|v| v.as_string());
        if !attachment_is_platform(attachment.as_deref()) {
            return Err(NOT_PLATFORM_FAILED);
        }
        let response: JsValue = cred.response().into();
        if !extract_uv(&response, is_create)? {
            return Ok(AuthOutcome::Failed);
        }
        if is_create {
            let raw_id = Uint8Array::new(&Object::from(cred.raw_id())).to_vec();
            storage
                .set_item(STORAGE_KEY, &encode_hex(&raw_id))
                .map_err(|_| STORAGE_FAILED)?;
        }
        Ok(AuthOutcome::Authenticated)
    }

    /// 事前判定を通してから `create`（初回）か `get` を同期で呼ぶ。`abortable` なら `AbortController` を作って signal を渡し、
    /// それを返す（公開入口だけ。画面は取り消さない）。確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。
    /// `Err` のときは `on_done` を呼ばない。
    fn start(
        abortable: bool,
        on_done: impl FnOnce(Outcome) + 'static,
    ) -> Result<Option<AbortController>, StartError> {
        let before = StartError::Before;
        let window = web_sys::window().ok_or(before(BiometricAuthError::Unsupported))?;
        let navigator = window.navigator();
        let navigator_value: JsValue = navigator.clone().into();
        if !window.is_secure_context() || !has_property(&navigator_value, "credentials") {
            return Err(before(BiometricAuthError::Unsupported));
        }
        let storage = match window.local_storage() {
            Ok(Some(storage)) => storage,
            _ => return Err(before(STORAGE_FAILED)),
        };
        // challenge は要求ごとに新しく作る（固定値・`Math.random` を使わない、security.md A02）。
        let mut challenge = [0u8; 32];
        let random_ok = window
            .crypto()
            .is_ok_and(|c| c.get_random_values_with_u8_array(&mut challenge).is_ok());
        if !random_ok {
            return Err(before(BiometricAuthError::Unsupported));
        }
        // 読めない（アクセス拒否等）は「未登録」と区別して打ち切る（`create` が走り登録を繰り返さないため）。
        // 未登録・壊れた値は `create` へ倒す。
        let existing_id = storage
            .get_item(STORAGE_KEY)
            .map_err(|_| before(STORAGE_FAILED))?
            .and_then(|hex| decode_hex(&hex));
        let ctrl = if abortable {
            Some(AbortController::new().map_err(|_| before(START_FAILED))?)
        } else {
            None
        };

        let credentials = navigator.credentials();
        let is_create = existing_id.is_none();
        // バッファは `create` / `get` の呼び出しが返るまで生かす（wasm メモリのビューをそのまま渡すため）。
        let mut user_id = [1u8];
        // transient activation を保つため、ここまでに await を挟まない。
        let promise = if let Some(mut credential_id) = existing_id {
            let descriptor = PublicKeyCredentialDescriptor::new_with_u8_slice(
                &mut credential_id,
                PublicKeyCredentialType::PublicKey,
            );
            // `hybrid`（別端末）を候補から外す。ブラウザへの要求で防御線ではないため、成功後の attachment 確認と二重にする。
            let transports = Array::new();
            transports.push(&JsValue::from_str("internal"));
            descriptor.set_transports(&transports.into());
            let allow_credentials = Array::new();
            allow_credentials.push(&descriptor);
            let options = PublicKeyCredentialRequestOptions::new_with_u8_slice(&mut challenge);
            options.set_allow_credentials(&allow_credentials.into());
            options.set_user_verification(UserVerificationRequirement::Required);
            let request = CredentialRequestOptions::new();
            request.set_public_key(&options);
            if let Some(c) = &ctrl {
                request.set_signal(&c.signal());
            }
            credentials.get_with_options(&request)
        } else {
            let rp = PublicKeyCredentialRpEntity::new("fandhe 型サンプル");
            // ユーザー識別子は型サンプル用の固定値（サーバーが無く実利用者を区別しない）。
            let user = PublicKeyCredentialUserEntity::new_with_u8_slice(
                "fandhe-sample",
                "fandhe 型サンプル",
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
            selection.set_authenticator_attachment(AuthenticatorAttachment::Platform);
            selection.set_user_verification(UserVerificationRequirement::Required);
            selection.set_resident_key("preferred");
            let options = PublicKeyCredentialCreationOptions::new_with_u8_slice(
                &mut challenge,
                &params.into(),
                &rp,
                &user,
            );
            options.set_authenticator_selection(&selection);
            let request = CredentialCreationOptions::new();
            request.set_public_key(&options);
            if let Some(c) = &ctrl {
                request.set_signal(&c.signal());
            }
            credentials.create_with_options(&request)
        }
        .map_err(|err| {
            StartError::Threw(outcome_from_error_name(error_name(&err).as_deref(), None))
        })?;

        // 可否判定は認証の Promise を出した後でよい。呼べない環境では「判定不能」（`None`）として扱う。
        let availability = has_platform_authenticator_check(&window)
            .then(PublicKeyCredential::is_user_verifying_platform_authenticator_available);

        wasm_bindgen_futures::spawn_local(async move {
            let result = match JsFuture::from(promise).await {
                Ok(value) => check(value, is_create, &storage),
                Err(err) => {
                    let name = error_name(&err);
                    let platform_available = match availability {
                        Some(p) => JsFuture::from(p).await.ok().and_then(|v| v.as_bool()),
                        None => None,
                    };
                    outcome_from_error_name(name.as_deref(), platform_available)
                }
            };
            on_done(result);
        });
        Ok(ctrl)
    }

    /// 画面の要求を 1 件出す（取り消し用のコントローラは持たない）。
    pub(crate) fn start_screen(on_done: impl FnOnce(Outcome) + 'static) -> Result<(), StartError> {
        start(false, on_done).map(|_| ())
    }

    /// 公開入口の要求（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_request(request_id: u64) -> Result<(), BiometricAuthError> {
        let ctrl = start(true, move |result| {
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
        if let Some(ctrl) = ctrl {
            PUBLIC.with(|p| *p.borrow_mut() = Some((request_id, ctrl)));
        }
        Ok(())
    }

    /// 公開入口の進行中の要求を取り消す（`driver::discard_biometric_auth` から）。`AbortError` は表の「その他」として確定し、
    /// id の照合で捨てられる。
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

    const ALL: [Outcome; 7] = [
        Ok(AuthOutcome::Authenticated),
        Ok(AuthOutcome::Cancelled),
        Ok(AuthOutcome::Unavailable),
        Ok(AuthOutcome::Failed),
        Err(BiometricAuthError::Unsupported),
        Err(BiometricAuthError::InvalidInput("biometric reason")),
        Err(BUSY),
    ];

    #[test]
    fn uv_flag_detects_bit() {
        let mut data = vec![0u8; 37];
        data[32] = 0x04;
        assert!(uv_flag_set(&data));
        data[32] = 0x01;
        assert!(!uv_flag_set(&data));
        assert!(!uv_flag_set(&[0x04; 36]));
    }

    #[test]
    fn error_table_matches_contract() {
        use AuthOutcome::*;
        for (name, avail, expected) in [
            (Some("NotAllowedError"), Some(false), Ok(Unavailable)),
            (Some("NotAllowedError"), Some(true), Ok(Cancelled)),
            (Some("NotAllowedError"), None, Ok(Cancelled)),
            (Some("NotSupportedError"), None, Ok(Unavailable)),
            (Some("SecurityError"), Some(false), Ok(Unavailable)),
            (
                Some("SecurityError"),
                None,
                Err(BiometricAuthError::Unsupported),
            ),
            (Some("AbortError"), None, Ok(Failed)),
            (Some("InvalidStateError"), Some(true), Ok(Failed)),
            (None, None, Ok(Failed)),
        ] {
            assert_eq!(
                outcome_from_error_name(name, avail),
                expected,
                "{name:?} {avail:?}"
            );
        }
    }

    #[test]
    fn no_error_name_produces_authenticated() {
        for name in [
            None,
            Some("NotAllowedError"),
            Some("NotSupportedError"),
            Some("SecurityError"),
            Some("AbortError"),
            Some("UnknownError"),
        ] {
            for avail in [None, Some(true), Some(false)] {
                assert_ne!(
                    outcome_from_error_name(name, avail),
                    Ok(AuthOutcome::Authenticated)
                );
            }
        }
    }

    #[test]
    fn attachment_must_be_platform() {
        assert!(attachment_is_platform(Some("platform")));
        assert!(!attachment_is_platform(Some("cross-platform")));
        assert!(!attachment_is_platform(None));
    }

    #[test]
    fn hex_round_trips_and_rejects_bad_input() {
        let bytes = vec![0u8, 1, 255, 16, 128];
        assert_eq!(decode_hex(&encode_hex(&bytes)), Some(bytes));
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);
        // 4 バイトの絵文字は偶数長を通るが、バイト単位で判定するため分断せず `None`。
        assert_eq!(decode_hex("😀"), None);
    }

    #[test]
    fn public_never_turns_a_sync_exception_into_success() {
        for threw in ALL {
            let expected = if threw == Err(BiometricAuthError::Unsupported) {
                BiometricAuthError::Unsupported
            } else {
                START_FAILED
            };
            assert_eq!(StartError::Threw(threw).for_public(), expected);
        }
        assert_eq!(
            StartError::Before(STORAGE_FAILED).for_public(),
            STORAGE_FAILED
        );
    }

    #[test]
    fn screen_maps_sync_exception_like_a_reject() {
        assert_eq!(
            StartError::Threw(Ok(AuthOutcome::Cancelled)).for_screen(),
            Ok(AuthOutcome::Cancelled)
        );
        assert_eq!(
            StartError::Before(BiometricAuthError::Unsupported).for_screen(),
            Err(BiometricAuthError::Unsupported)
        );
    }

    /// 画面の文言は移す前の `fandhe-web-dom` と同じ。失敗は `Authenticated` にならない。
    #[test]
    fn screen_text_is_kept_from_before_the_move() {
        for (result, expected) in [
            (Err(BiometricAuthError::Unsupported), UNAVAILABLE_TEXT),
            (Err(STORAGE_FAILED), STORAGE_TEXT),
            (Err(AUTH_DATA_FAILED), AUTH_DATA_TEXT),
            (Err(NOT_PLATFORM_FAILED), NOT_PLATFORM_TEXT),
            (Err(BUSY), BUSY_TEXT),
        ] {
            assert_eq!(screen_outcome(result), Err(expected.to_string()));
        }
        assert_eq!(
            screen_outcome(Ok(AuthOutcome::Authenticated)),
            Ok(CoreAuthOutcome::Authenticated)
        );
        assert_eq!(
            screen_outcome(Ok(AuthOutcome::Failed)),
            Ok(CoreAuthOutcome::Failed)
        );
        for result in ALL.into_iter().skip(1) {
            assert_ne!(screen_outcome(result), Ok(CoreAuthOutcome::Authenticated));
        }
    }
}

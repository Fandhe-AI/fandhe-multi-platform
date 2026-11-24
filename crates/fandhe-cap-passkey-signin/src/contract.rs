//! パスキー（WebAuthn）の登録・サインイン要求の抽象（Phase 11 の拡充ループ、親 #92、Issue #342）。
//!
//! 範囲は「OS がパスキーの登録・サインイン UI を出し、署名付きの応答が返る」まで。
//! **サーバー検証なしのデモ**で、署名と rpIdHash は検証しない（検証には暗号の新規依存が要る。既知の天井）。
//! そのため結果名に「サインイン成立」を意味する語は使わない。応答が今回の要求のものかは、
//! `clientDataJSON` の `type`・`challenge` と authenticatorData のフラグで確かめる
//! （[`check_client_data`]・[`verify_response`]）。画面（`fandhe_core::screens::passkey_signin`、
//! 端末依存ゼロ）へは本クレートの effect ドライバ（`src/driver.rs`）が写像する。
//! Windows（#343）が [`Passkey`] を実装し、Web（#344。本 crate の `web.rs`、下の「Web（wasm32）」）と
//! 写像の純関数（[`outcome_from_dom_error`]・base64url・検証）を共有する。Android（#1280）は Credential Manager がコールバック型のため、画面の effect は
//! 同じ写像・検証を使って bridge へ直接届け、`platform_passkey_signin()` は OS の完了まで `run` を block する（打ち切れる入口は `begin_passkey_signin` / `poll_passkey_signin` / `discard_passkey_signin`）。iOS・macOS は対応表で保留（`deferred`）のため配線しない。
//!
//! # 結果の種類（[`PasskeyOutcome`]）
//!
//! - `Registered`: 登録の応答が返り、整合確認を通った
//! - `AssertionReturned`: サインインの署名付き応答が返り、整合確認を通った（**サインインの成立ではない**）
//! - `NotAllowed`: キャンセル・該当パスキーなし・期限切れ・同意拒否。OS はこれらを区別して返さない。
//!   成功にも失敗にも見せない
//!
//! | 状況 | 返す値 |
//! |---|---|
//! | 認証器なし・secure context 外・OS が古い・Android で RP ID 未設定／不正・資格情報プロバイダなし | `Unsupported("passkey")` |
//! | challenge 不一致・`type` 違い・JSON 不正・サイズ超過 | `InvalidInput("passkey client data")` |
//! | UP / UV / AT の欠落・authenticatorData が短い・登録で attestedCredentialData が欠ける、または credentialIdLength と長さが合わない | `InvalidInput("passkey flags")` |
//! | 資格情報 ID が空 | `InvalidInput("passkey credential")` |
//! | サインイン応答の署名が欠落・空 | `InvalidInput("passkey signature")` |
//! | 未知のエラー・`InvalidStateError` | `Internal("passkey failed")` |
//!
//! # 三値の報告先（契約表 10）
//!
//! 利用者の取り消し等（`NotAllowedError`・`AbortError`）は `NotAllowed` で報告し、失敗にしない。
//! 未知のエラー名は成功へ畳まず失敗に倒す。
//!
//! # 期限・ライフサイクル（契約表 1・3）
//!
//! Rust 側で独自の期限は掛けない（利用者操作の UI で、OS 側の期限に従う）。Web は `AbortController` で
//! 取り消し、取り消し後に届いた応答は世代の照合で捨てる。Android は `onDestroy` で `CancellationSignal` を取り消す。Windows はアプリ側から取り消す契機を持たない
//! （画面を離れる経路がなく、アプリ終了との重なりは守らない範囲）。OS の UI での取り消しは `NotAllowed` で届く。
//!
//! # clientDataJSON の照合の限界
//!
//! Windows の OS は clientDataJSON を返さず、アプリが組み立てて渡したものをそのまま使う。
//! そのため [`check_client_data`] は Windows では循環照合になり、要求の取り違えの検出にならない。
//! 取り違えは世代照合（`RequestSlot`）で防ぐ。Web・Android は OS（プロバイダ）が返した値を照合するため検出として働く。
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 画面・1 プロセス内で同時に 1 要求、古い世代の完了を捨てること、嘘の成功の禁止
//! （失敗・非対応・不整合を成功に畳まない）、Windows のネイティブ資源の解放。
//!
//! 守らない: 複数タブ・複数プロセスからの同時登録、OS やパスワードマネージャーの一覧に反映される
//! までの時間差、アプリ終了と OS 呼び出しの重なり、署名・rpIdHash の検証。
//! challenge・user.id・資格情報 ID・署名・`clientDataJSON` はログ・`Debug` に出さず、永続化しない（契約表 8）。
//!
//! # Web（wasm32）
//!
//! 実装は本 crate の `web.rs`（旧 #344。#1510 で `fandhe-web-dom` から移した）。
//! WebAuthn は Promise を返すため [`Passkey`] は実装せず、`platform_passkey_signin()` は wasm32 でも `Unsupported`。
//!
//! - 入口: `begin_passkey_signin` / `poll_passkey_signin` / `discard_passkey_signin` の wasm32 分岐（Android と同じ関数）。
//!   begin は `navigator.credentials.create()` / `get()` を同期で呼んでから戻る（transient activation の前に `await` を挟まない）。
//!   secure context でない・`navigator.credentials` か `PublicKeyCredential` が無い → `Err(Unsupported)`、`location.hostname` が空・
//!   乱数か `AbortController` を作れない → `Err(Internal)`、同期例外は [`outcome_from_dom_error`] が `Unsupported` にする名前なら
//!   `Err(Unsupported)`、それ以外は `Err(Internal)`。結果は届かない（画面 effect は移す前と同じく、同期例外も reject と同じ表で写す）
//! - 要求: RP ID は指定せずブラウザがオリジンから決め、整合確認に渡す RP ID は `location.hostname`。challenge と登録の user.id は
//!   要求ごとに `crypto.getRandomValues` で作る。登録は discoverable credential（`residentKey: "required"`）・UV 必須
//! - 結果: 応答が [`verify_response`] を通れば `Ok(Registered)` / `Ok(AssertionReturned)`（サインインの成立ではない）。
//!   `PublicKeyCredential` でない解決値 → `Err(Internal)`、reject は [`outcome_from_dom_error`]（`NotAllowedError`・`AbortError` →
//!   `Ok(NotAllowed)`）。`clientDataJSON` の `origin`・`crossOrigin` は照合しない（ブラウザが強制する。既知の天井）
//! - 画面 effect（DOM 出力の `passkey_signin`）と同じ `RequestSlot`（driver の `bridge`）を使う。どちらかが進行中・公開側の結果が未取得の間の begin は
//!   `Err(Internal)`。画面どうしも同じ slot を使うため、同じページの 2 つ目の画面の要求は busy で「処理中」の失敗の文言になる。期限は張らない
//! - discard は記録を捨てたうえで要求の `AbortController` で `abort()` する（取り消せる操作のため。`consumer-app-structure.md`
//!   8.2 節。Android は OS の UI を閉じない）。Promise が確定するまで次の begin は busy で、確定した結果は id で照合して捨てる。
//!   abort が間に合わず登録が済むと資格情報は作られうる（未確定）
//! - `pagehide`（bfcache 退避を含む）は画面・公開入口とも進行中の要求を `abort()` し、公開側の poll は `Ok(NotAllowed)` を返す。
//!   画面のマウント破棄は画面の要求だけを取り消す（移す前と同じ）

use crate::error::PasskeySigninError;

/// challenge の長さ（バイト）。OS 層が CSPRNG で要求ごとに作る。
pub const CHALLENGE_LEN: usize = 32;
/// デモ用 user.id の長さ（バイト）。
pub const USER_ID_LEN: usize = 16;
/// デモ用のユーザー名（個人情報は使わない）。
pub const DEMO_USER_NAME: &str = "fandhe-demo";
/// Relying Party の表示名。
pub const RP_NAME: &str = "fandhe demo";
/// Windows の RP ID。他者の実在ドメインを名乗らない（Web はオリジンのドメインを使う）。
pub const NATIVE_RP_ID: &str = "localhost";
/// `clientDataJSON` のサイズ上限。超えたら解析せず拒否する。
pub const CLIENT_DATA_MAX_BYTES: usize = 4096;

const FLAGS_OFFSET: usize = 32;
const AUTH_DATA_MIN: usize = 37;
/// 登録の authenticatorData の最小長。rpIdHash 32 + flags 1 + signCount 4 + aaguid 16 + credentialIdLength 2。
const ATTESTED_MIN: usize = 55;
/// credentialIdLength（big endian u16）の位置。
const CRED_ID_LEN_OFFSET: usize = 53;
const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

/// 要求の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasskeyOp {
    /// パスキーの登録（`create`）。
    Register,
    /// サインイン要求（`get`）。
    SignIn,
}

impl PasskeyOp {
    fn client_data_type(self) -> &'static str {
        match self {
            Self::Register => "webauthn.create",
            Self::SignIn => "webauthn.get",
        }
    }
}

/// 要求ごとの challenge。`Debug` は値を伏せる。
#[derive(Clone, PartialEq, Eq)]
pub struct Challenge([u8; CHALLENGE_LEN]);

impl Challenge {
    /// OS 層が CSPRNG で作った値から作る（本クレートは乱数を作らない）。
    pub fn from_bytes(bytes: [u8; CHALLENGE_LEN]) -> Self {
        Self(bytes)
    }

    /// OS へ渡す生のバイト。
    pub fn as_bytes(&self) -> &[u8; CHALLENGE_LEN] {
        &self.0
    }
}

impl std::fmt::Debug for Challenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Challenge(<redacted>)")
    }
}

/// 資格情報 ID。`Debug` は値を伏せる。
#[derive(Clone, PartialEq, Eq)]
pub struct CredentialId(Vec<u8>);

impl CredentialId {
    /// OS が返したバイト列から作る。
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// 生のバイト（画面側の比較用）。
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for CredentialId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CredentialId(<redacted>)")
    }
}

/// 整合確認を通った応答の要約。署名そのものは持たず、長さだけ持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeySummary {
    /// 要求した RP ID（authenticatorData の rpIdHash とは照合していない）。
    pub rp_id: String,
    /// 資格情報 ID。
    pub credential_id: CredentialId,
    /// ユーザーの存在（UP）。
    pub user_present: bool,
    /// ユーザーの検証（UV）。
    pub user_verified: bool,
    /// 署名のバイト数（登録では `None`）。
    pub signature_len: Option<usize>,
}

/// パスキー要求の結果。`AssertionReturned` はサインインの成立を意味しない（モジュール doc）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasskeyOutcome {
    /// 登録の応答が返り、整合確認を通った。
    Registered(PasskeySummary),
    /// サインインの署名付き応答が返り、整合確認を通った。署名と、登録済みの資格情報 ID との照合は
    /// していないため、**認証の根拠にしてはならない**。
    AssertionReturned(PasskeySummary),
    /// キャンセル・該当なし・期限切れ・同意拒否（区別できない）。
    NotAllowed,
}

/// DOM 例外名（Web の `DOMException.name`、Windows は `WebAuthNGetW3CExceptionDOMError` の結果）を
/// 結果へ写す SSOT。どの名前も成功にならない。
pub fn outcome_from_dom_error(name: &str) -> Result<PasskeyOutcome, PasskeySigninError> {
    match name {
        "NotAllowedError" | "AbortError" => Ok(PasskeyOutcome::NotAllowed),
        "NotSupportedError" | "SecurityError" | "ConstraintError" => {
            Err(PasskeySigninError::Unsupported)
        }
        _ => Err(PasskeySigninError::Internal),
    }
}

pub use fandhe_device::passkey::{base64url_decode, base64url_encode};

/// Windows が自分で渡す `clientDataJSON` を作る（`json!` で組み立て、文字列連結はしない）。
pub fn client_data_json(op: PasskeyOp, challenge: &Challenge, origin: &str) -> String {
    serde_json::json!({
        "type": op.client_data_type(),
        "challenge": base64url_encode(challenge.as_bytes()),
        "origin": origin,
        "crossOrigin": false,
    })
    .to_string()
}

/// `clientDataJSON` が今回の要求のものか確かめる。サイズ上限 → UTF-8 → JSON の順に検査し、
/// `type` と `challenge`（復号値）の一致を見る。
pub fn check_client_data(
    json: &[u8],
    op: PasskeyOp,
    challenge: &Challenge,
) -> Result<(), PasskeySigninError> {
    const BAD: PasskeySigninError = PasskeySigninError::InvalidInput;
    if json.len() > CLIENT_DATA_MAX_BYTES {
        return Err(BAD);
    }
    let text = std::str::from_utf8(json).map_err(|_| BAD)?;
    let v: serde_json::Value = serde_json::from_str(text).map_err(|_| BAD)?;
    let ty = v.get("type").and_then(|x| x.as_str()).ok_or(BAD)?;
    let ch = v.get("challenge").and_then(|x| x.as_str()).ok_or(BAD)?;
    let decoded = base64url_decode(ch).ok_or(BAD)?;
    if ty == op.client_data_type() && decoded.as_slice() == challenge.as_bytes() {
        Ok(())
    } else {
        Err(BAD)
    }
}

/// authenticatorData のフラグ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    /// ユーザーの存在。
    pub up: bool,
    /// ユーザーの検証。
    pub uv: bool,
    /// 証明済み資格情報データを含む。
    pub at: bool,
}

/// authenticatorData の flags（byte 32）を読む。37 バイト未満は拒否する。
pub fn parse_flags(authenticator_data: &[u8]) -> Result<Flags, PasskeySigninError> {
    if authenticator_data.len() < AUTH_DATA_MIN {
        return Err(PasskeySigninError::InvalidInput);
    }
    let f = authenticator_data[FLAGS_OFFSET];
    Ok(Flags {
        up: f & FLAG_UP != 0,
        uv: f & FLAG_UV != 0,
        at: f & FLAG_AT != 0,
    })
}

/// 応答の整合確認。登録は UP・UV・AT、サインインは UP・UV を要求する。通れば要約を返す。
/// rpIdHash と署名は検証しない（モジュール doc）。
pub fn verify_response(
    op: PasskeyOp,
    challenge: &Challenge,
    rp_id: &str,
    credential_id: Vec<u8>,
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: Option<&[u8]>,
) -> Result<PasskeySummary, PasskeySigninError> {
    check_client_data(client_data_json, op, challenge)?;
    let flags = parse_flags(authenticator_data)?;
    let flags_ok = flags.up && flags.uv && (op == PasskeyOp::SignIn || flags.at);
    if !flags_ok {
        return Err(PasskeySigninError::InvalidInput);
    }
    // 登録は attestedCredentialData が実在し、credentialIdLength が長さと整合することを求める。
    if op == PasskeyOp::Register {
        let ad = authenticator_data;
        let ok = ad.len() >= ATTESTED_MIN && {
            let l =
                u16::from_be_bytes([ad[CRED_ID_LEN_OFFSET], ad[CRED_ID_LEN_OFFSET + 1]]) as usize;
            l > 0 && ad.len() >= ATTESTED_MIN + l
        };
        if !ok {
            return Err(PasskeySigninError::InvalidInput);
        }
    }
    if credential_id.is_empty() {
        return Err(PasskeySigninError::InvalidInput);
    }
    // サインインは署名が本体。欠落・空を成功にしない（暗号学的検証は行わない）。
    if op == PasskeyOp::SignIn && signature.is_none_or(<[u8]>::is_empty) {
        return Err(PasskeySigninError::InvalidInput);
    }
    Ok(PasskeySummary {
        rp_id: rp_id.to_string(),
        credential_id: CredentialId::from_bytes(credential_id),
        user_present: flags.up,
        user_verified: flags.uv,
        signature_len: signature.map(<[u8]>::len),
    })
}

/// パスキーの登録・サインイン UI を出す。Android では画面の effect と画面の外の入口が 1 つの要求の受け口を共有し、
/// 併用時は先行が終わるまで後続を拒否する（画面側には「処理中」の失敗を表示する）。先行の結果は後続に落とされない。
/// OS ごとの実装は本クレート（Windows は `src/windows.rs`、Android は `src/android.rs`、Web は `src/web.rs`）が持つ
/// （Web は本トレイトを通らない。モジュール doc の「Web（wasm32）」）。
pub trait Passkey: Send + Sync {
    /// ブロッキングで OS の UI を出し、結果を返す。ワーカースレッドから呼ぶ前提。
    ///
    /// コールバック型の Android では、[`platform_passkey_signin`](crate::platform_passkey_signin) が返す実装は
    /// Credential Manager の完了まで呼び出しスレッドを塞ぐ。待ちの終わり方は、OS の結果が届く・同時に 1 件のため先行があれば
    /// `Internal` で即座に戻る・RP ID 未設定／不正なら OS を呼ばずに `Unsupported` で戻る・Activity 再生成か、別スレッドが同じ id を
    /// 打ち切ったときに `Internal` で戻る、のいずれか。OS のコールバックが失われると戻らない。待ちを打ち切りたいときは
    /// [`begin_passkey_signin`](crate::begin_passkey_signin) / [`poll_passkey_signin`](crate::poll_passkey_signin) /
    /// [`discard_passkey_signin`](crate::discard_passkey_signin) を使う。discard した要求は「未確定」で、失敗ではない。
    /// OS 側で後から完了しうる（登録なら資格情報が作られうる。結果は届かず、id で照合して捨てる）。
    /// OS が進行中の間は次の要求を busy（`Internal`）で断る（OS の UI を重ねないため）。
    ///
    /// 守らない範囲: OS の結果が届かないまま失われると、プロセス終了か Activity 再生成の reset まで busy が続く。
    /// OS の UI を重ねないための上限。
    fn run(&self, op: PasskeyOp) -> Result<PasskeyOutcome, PasskeySigninError>;
}

/// 非対応 OS 用。常に `Unsupported` を返し、成功を作らない。
pub struct UnsupportedPasskey;

impl Passkey for UnsupportedPasskey {
    fn run(&self, _op: PasskeyOp) -> Result<PasskeyOutcome, PasskeySigninError> {
        Err(PasskeySigninError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(b: u8) -> Challenge {
        Challenge::from_bytes([b; CHALLENGE_LEN])
    }

    fn auth(flags: u8) -> Vec<u8> {
        auth_attested(flags, 1, 1)
    }

    /// 登録用: attestedCredentialData を持つ authenticatorData（credentialIdLength = `l`）。
    fn auth_attested(flags: u8, l: u16, body: usize) -> Vec<u8> {
        let mut v = vec![0u8; 55 + body];
        v[32] = flags;
        v[53..55].copy_from_slice(&l.to_be_bytes());
        v
    }

    #[test]
    fn register_requires_consistent_attested_data() {
        let c = ch(1);
        let cd = client_data_json(PasskeyOp::Register, &c, "o");
        let run = |ad: &[u8]| {
            verify_response(
                PasskeyOp::Register,
                &c,
                "l",
                vec![1],
                cd.as_bytes(),
                ad,
                None,
            )
        };
        assert!(run(&auth_attested(0x45, 4, 4)).is_ok());
        assert!(run(&[0x45; 37]).is_err());
        assert!(run(&[0x45; 54]).is_err());
        assert!(run(&auth_attested(0x45, 5, 4)).is_err()); // L が残りより大きい
        assert!(run(&auth_attested(0x45, 0, 4)).is_err()); // L = 0
    }

    #[test]
    fn no_dom_error_name_is_success() {
        for n in [
            "NotAllowedError",
            "AbortError",
            "NotSupportedError",
            "SecurityError",
            "ConstraintError",
            "InvalidStateError",
            "Whatever",
            "",
        ] {
            assert!(!matches!(
                outcome_from_dom_error(n),
                Ok(PasskeyOutcome::Registered(_) | PasskeyOutcome::AssertionReturned(_))
            ));
        }
        assert!(matches!(
            outcome_from_dom_error("NotAllowedError"),
            Ok(PasskeyOutcome::NotAllowed)
        ));
        assert!(matches!(
            outcome_from_dom_error("AbortError"),
            Ok(PasskeyOutcome::NotAllowed)
        ));
        assert!(matches!(
            outcome_from_dom_error("SecurityError"),
            Err(PasskeySigninError::Unsupported)
        ));
        assert!(matches!(
            outcome_from_dom_error("InvalidStateError"),
            Err(PasskeySigninError::Internal)
        ));
        assert!(matches!(
            outcome_from_dom_error("x"),
            Err(PasskeySigninError::Internal)
        ));
    }

    #[test]
    fn built_client_data_passes_and_mismatches_fail() {
        let c = ch(7);
        let ok = client_data_json(PasskeyOp::Register, &c, "https://localhost");
        assert!(check_client_data(ok.as_bytes(), PasskeyOp::Register, &c).is_ok());
        // create と get の取り違え、前回の要求の challenge
        assert!(check_client_data(ok.as_bytes(), PasskeyOp::SignIn, &c).is_err());
        assert!(check_client_data(ok.as_bytes(), PasskeyOp::Register, &ch(8)).is_err());
    }

    #[test]
    fn malformed_client_data_is_rejected() {
        let c = ch(7);
        let padded = format!(
            r#"{{"type":"webauthn.get","challenge":"{}="}}"#,
            base64url_encode(c.as_bytes())
        );
        let big = vec![b' '; CLIENT_DATA_MAX_BYTES + 1];
        let cases: Vec<&[u8]> = vec![
            b"not json",
            b"{}",
            br#"{"type":"webauthn.get"}"#,
            br#"{"challenge":"x"}"#,
            &[0xff, 0xfe],
            padded.as_bytes(),
            &big,
        ];
        for j in cases {
            assert!(matches!(
                check_client_data(j, PasskeyOp::SignIn, &c),
                Err(PasskeySigninError::InvalidInput)
            ));
        }
    }

    #[test]
    fn flags_are_enforced() {
        assert!(parse_flags(&[0; 36]).is_err());
        let c = ch(1);
        let run = |op, flags| {
            let cd = client_data_json(op, &c, "o");
            verify_response(
                op,
                &c,
                "localhost",
                vec![1],
                cd.as_bytes(),
                &auth(flags),
                Some(&[0; 64]),
            )
        };
        assert!(run(PasskeyOp::Register, 0x45).is_ok());
        assert!(run(PasskeyOp::Register, 0x05).is_err()); // AT 欠落
        assert!(run(PasskeyOp::Register, 0x41).is_err()); // UV 欠落
        assert!(run(PasskeyOp::Register, 0x44).is_err()); // UP 欠落
        assert!(run(PasskeyOp::SignIn, 0x05).is_ok());
        assert!(run(PasskeyOp::SignIn, 0x01).is_err());
        let cd = client_data_json(PasskeyOp::SignIn, &c, "o");
        for sig in [None, Some(&[][..])] {
            let r = verify_response(
                PasskeyOp::SignIn,
                &c,
                "l",
                vec![1],
                cd.as_bytes(),
                &auth(0x05),
                sig,
            );
            assert!(matches!(r, Err(PasskeySigninError::InvalidInput)));
        }
        let cd = client_data_json(PasskeyOp::Register, &c, "o");
        let empty = verify_response(
            PasskeyOp::Register,
            &c,
            "l",
            vec![],
            cd.as_bytes(),
            &auth(0x45),
            None,
        );
        assert!(matches!(empty, Err(PasskeySigninError::InvalidInput)));
        assert_eq!(
            run(PasskeyOp::SignIn, 0x05).unwrap().signature_len,
            Some(64)
        );
    }

    #[test]
    fn stale_challenge_response_is_rejected() {
        let old = ch(1);
        let cd = client_data_json(PasskeyOp::SignIn, &old, "o");
        let r = verify_response(
            PasskeyOp::SignIn,
            &ch(2),
            "l",
            vec![1],
            cd.as_bytes(),
            &auth(0x05),
            None,
        );
        assert!(matches!(r, Err(PasskeySigninError::InvalidInput)));
    }

    #[test]
    fn unsupported_is_never_success() {
        for op in [PasskeyOp::Register, PasskeyOp::SignIn] {
            assert!(matches!(
                UnsupportedPasskey.run(op),
                Err(PasskeySigninError::Unsupported)
            ));
        }
    }

    #[test]
    fn debug_hides_secret_bytes() {
        let c = format!("{:?}", Challenge::from_bytes([0xAB; CHALLENGE_LEN]));
        let i = format!("{:?}", CredentialId::from_bytes(vec![0xCD; 8]));
        for s in [c, i] {
            assert!(s.contains("redacted"));
            assert!(!s.contains("171") && !s.contains("205"));
        }
    }
}

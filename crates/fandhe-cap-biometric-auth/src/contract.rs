//! 生体認証の抽象（Phase 11 の拡充ループ、親 #905、Issue #906）。
//!
//! `Share`/`FilePicker` と同じ request/response の一発呼び出し型。結果は 4 値:
//! 認証した / キャンセル / 使えない（未登録・非搭載・パスコード未設定） / 失敗
//! （不一致・ロックアウト）を区別し、キャンセル・失敗・使えないが「認証した」へ
//! 化けない契約をテストで固定する。
//!
//! 画面の経路（macOS・iOS・Windows・Android）は OS のコールバック型の完了を
//! `fandhe_core::screens::biometric_check`（端末依存ゼロの状態機械）へ直接書き戻し、本トレイトを通らない。
//! 画面を介さない公開入口 `platform_biometric_auth()` は、対応 OS では同じ橋渡しの上で本トレイトを実装する。
//! 対応不可プラットフォーム（Linux 等）は `Err(BiometricAuthError::Unsupported)`。
//!
//! 認証結果以外の情報（生体データ・テンプレート・端末識別子）は保持・ログ出力しない
//! （security.md A09）。本トレイト・実装は端末ローカルの可否確認であり、サーバー側の
//! 本人認証基盤の代替ではない。
//!
//! # Web（wasm32）
//!
//! 実装は本 crate の `web.rs`（旧 #909。#1510 で `fandhe-web-dom` から移した）。
//! WebAuthn は Promise を返すため `platform_biometric_auth()` は wasm32 でも [`UnsupportedBiometricAuth`]。
//!
//! - 入口: `begin_biometric_auth(reason)` が要求 id を返し、`poll_biometric_auth(id)` が
//!   `Option<Result<AuthOutcome, BiometricAuthError>>` を 1 度だけ返す。使わない要求は `discard_biometric_auth(id)` で捨てる。
//!   wasm32 以外の 3 関数は `Unsupported` / `None` / `false`（同期の [`BiometricAuth`] を使う）
//! - begin は `reason` を [`validate_reason`] で検証してから（`InvalidInput("biometric reason")`）、
//!   `navigator.credentials.create()`（初回。`localStorage` に credential ID が無いとき）か `get()` を同期で呼んでから戻る
//!   （transient activation の前に `await` を挟まない）。WebAuthn に理由の文言を出す欄は無く、`reason` は表示されない。
//!   secure context でない・`navigator.credentials` が無い・乱数を取れない → `Err(Unsupported)`、`localStorage` を読めない →
//!   `Err(Internal("biometric storage"))`、`AbortController` を作れない・同期例外が `SecurityError` 以外 →
//!   `Err(Internal("biometric start"))`、同期例外が `SecurityError` → `Err(Unsupported)`。結果は届かない
//!   （画面 effect は移す前と同じく、同期例外も下の reject の表で写す）
//! - 結果: `authenticatorAttachment` が `"platform"` で UV フラグが立てば `Ok(Authenticated)`（初回は credential ID の保存まで済んだとき。
//!   保存の失敗は `Err(Internal("biometric storage"))`）。UV は PIN を含みうるため、Web の `Authenticated` は「生体で確かめた」ではなく
//!   「OS が本人確認に成功したと判定した」。署名・attestation はサーバーが無いため検証しない。UV が立たない → `Ok(Failed)`、
//!   `"platform"` でない・未定義 → `Err(Internal("biometric attachment"))`、`authenticatorData` が取れない →
//!   `Err(Internal("biometric auth data"))`
//! - reject は例外の `name` と `isUserVerifyingPlatformAuthenticatorAvailable()` で写す（画面と同じ表）。`NotAllowedError` は
//!   可否が `false` なら `Ok(Unavailable)`、それ以外は `Ok(Cancelled)`（authenticator 側で credential が消えたときと区別できない）。
//!   `NotSupportedError`・可否が `false` → `Ok(Unavailable)`、`SecurityError` → `Err(Unsupported)`、その他 → `Ok(Failed)`
//! - 画面 effect（DOM 出力の `biometric_check`）と同じ `RequestSlot` を使う。どちらかが進行中・公開側の結果が未取得の間の begin は
//!   `Err(Internal("biometric busy"))`。画面どうしも同じ slot を使うため、同じページの 2 つ目の画面の要求は busy で
//!   「処理中」の失敗の文言になる。期限は張らない
//! - discard は記録を捨てたうえで、要求ごとの `AbortController` で `abort()` する（取り消せる操作のため。
//!   `consumer-app-structure.md` 8.2 節）。Promise が確定するまで次の begin は busy で、確定した結果は id で照合して捨てる。
//!   abort が間に合わず登録が済むと credential ID は保存される（未確定。次の begin は `get()` になる）。
//!   画面のマウント破棄・`pagehide` では取り消さない（移す前と同じ。reject の表に `AbortError` の行が無く、取り消すと
//!   公開側に `Ok(Failed)` が届くため）。破棄した画面の要求も、利用者が OS の画面を閉じるまで公開入口の begin は busy（既知の天井）
//! - 生体データは受け取らない。保存するのは credential ID（`localStorage`）だけで、応答のほかの値（公開鍵・署名・
//!   `clientDataJSON`）と例外の `message` は保持・出力しない

use crate::error::BiometricAuthError;

/// 生体認証の結果。キャンセル・使えない・失敗は「認証した」ではない（モジュール doc の契約）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthOutcome {
    /// OS の成功コールバック（または同期成功）が届いた。
    Authenticated,
    /// 利用者が認証 UI をキャンセルした（フォールバックへの遷移要求も含めて畳む）。
    Cancelled,
    /// 生体認証が未登録・非搭載・パスコード未設定などで利用できない。
    Unavailable,
    /// 生体が一致しない、またはロックアウトされた。
    Failed,
}

/// 認証理由（OS ダイアログに表示する文言）を検証する。trim 後に空、または内部に
/// NUL を含む場合は `InvalidInput("biometric reason")`（`CString` 化する呼び出し元
/// での失敗を事前に防ぐ、`share::ShareRequest::new` と同じ SSOT 方針）。
pub fn validate_reason(reason: &str) -> Result<&str, BiometricAuthError> {
    let trimmed = reason.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(BiometricAuthError::InvalidInput("biometric reason"));
    }
    Ok(trimmed)
}

/// 生体認証の契約。
pub trait BiometricAuth: Send + Sync {
    /// この端末で生体認証を使えるか（未登録・非搭載を区別しない可否判定のみ）。
    fn available(&self) -> Result<bool, BiometricAuthError>;
    /// OS の認証 UI を 1 回出す。固定タイムアウトを掛けない。
    ///
    /// `Cancelled` は利用者の操作（キャンセル・否定ボタン）だけ。認証 UI が利用者の操作なしに閉じられたとき
    /// （OS 起因の取り消し、Android で再生成を伴わず Activity が破棄された、再生成・後続の要求で待ち手が置き換えられた）は
    /// `Err(Internal)` で返る。各要求の結果は 1 度だけ確定し、先行する認証 UI の結果が後続の要求の結果になることはない
    /// （Android は先行する認証 UI が終わるまで後続を `Err(Internal)` で断る。再生成をまたいで生き残った認証 UI を含め、
    /// OS が結果を一度も返さない間は断られ続けるが、固定タイムアウトは掛けない）。
    fn authenticate(&self, reason: &str) -> Result<AuthOutcome, BiometricAuthError>;
}

/// 対応不可プラットフォーム用（Linux 等）。常に
/// `Unsupported("biometric_auth")` を返す。
pub struct UnsupportedBiometricAuth;

impl BiometricAuth for UnsupportedBiometricAuth {
    fn available(&self) -> Result<bool, BiometricAuthError> {
        Err(BiometricAuthError::Unsupported)
    }

    fn authenticate(&self, _reason: &str) -> Result<AuthOutcome, BiometricAuthError> {
        Err(BiometricAuthError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_reason_rejects_empty() {
        let err = validate_reason("").unwrap_err();
        assert!(matches!(
            err,
            BiometricAuthError::InvalidInput("biometric reason")
        ));
    }

    #[test]
    fn validate_reason_rejects_blank_only() {
        let err = validate_reason("   ").unwrap_err();
        assert!(matches!(
            err,
            BiometricAuthError::InvalidInput("biometric reason")
        ));
    }

    #[test]
    fn validate_reason_rejects_embedded_nul() {
        let err = validate_reason("a\0b").unwrap_err();
        assert!(matches!(
            err,
            BiometricAuthError::InvalidInput("biometric reason")
        ));
    }

    #[test]
    fn validate_reason_trims() {
        assert_eq!(validate_reason("  hello  ").unwrap(), "hello");
    }

    #[test]
    fn unsupported_biometric_auth_returns_unsupported_error() {
        let err = UnsupportedBiometricAuth.available().unwrap_err();
        assert!(matches!(err, BiometricAuthError::Unsupported));
        let err = UnsupportedBiometricAuth.authenticate("test").unwrap_err();
        assert!(matches!(err, BiometricAuthError::Unsupported));
    }

    /// モック実装（`Cancelled` 固定）が `Authenticated` へ化けないことを固定する
    /// （契約の 4 値を取り違えない、`fandhe-cap-share-sheet` の `contract.rs::AlwaysCancelledShare` と同じ目的）。
    struct AlwaysCancelledAuth;

    impl BiometricAuth for AlwaysCancelledAuth {
        fn available(&self) -> Result<bool, BiometricAuthError> {
            Ok(true)
        }
        fn authenticate(&self, _reason: &str) -> Result<AuthOutcome, BiometricAuthError> {
            Ok(AuthOutcome::Cancelled)
        }
    }

    #[test]
    fn mock_cancelled_auth_does_not_become_authenticated() {
        let outcome = AlwaysCancelledAuth.authenticate("test").unwrap();
        assert_eq!(outcome, AuthOutcome::Cancelled);
        assert_ne!(outcome, AuthOutcome::Authenticated);
    }

    /// モック実装（`Unavailable` 固定）が `Authenticated` へ化けないことを固定する。
    struct AlwaysUnavailableAuth;

    impl BiometricAuth for AlwaysUnavailableAuth {
        fn available(&self) -> Result<bool, BiometricAuthError> {
            Ok(false)
        }
        fn authenticate(&self, _reason: &str) -> Result<AuthOutcome, BiometricAuthError> {
            Ok(AuthOutcome::Unavailable)
        }
    }

    #[test]
    fn mock_unavailable_auth_does_not_become_authenticated() {
        let outcome = AlwaysUnavailableAuth.authenticate("test").unwrap();
        assert_eq!(outcome, AuthOutcome::Unavailable);
        assert_ne!(outcome, AuthOutcome::Authenticated);
    }

    /// モック実装（`Failed` 固定）が `Authenticated` へ化けないことを固定する。
    struct AlwaysFailedAuth;

    impl BiometricAuth for AlwaysFailedAuth {
        fn available(&self) -> Result<bool, BiometricAuthError> {
            Ok(true)
        }
        fn authenticate(&self, _reason: &str) -> Result<AuthOutcome, BiometricAuthError> {
            Ok(AuthOutcome::Failed)
        }
    }

    #[test]
    fn mock_failed_auth_does_not_become_authenticated() {
        let outcome = AlwaysFailedAuth.authenticate("test").unwrap();
        assert_eq!(outcome, AuthOutcome::Failed);
        assert_ne!(outcome, AuthOutcome::Authenticated);
    }
}

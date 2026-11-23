//! ローカル通知の抽象（Phase 11、親 #1003、Issue #1004）。
//!
//! `Share`/`Tts` と同じ request/response の一発呼び出し型（1 回の `notify()` = OS へ
//! 通知の表示を 1 回依頼する）。継続 push の共有状態は持たない。プッシュ通知
//! （APNs/FCM）は扱わない（対応表 `docs/device/capabilities/notification.json` の
//! トップレベル `note` 参照。本 Issue はローカル通知のみ）。
//!
//! # 契約（各実装・呼び出し元が守る不変条件）
//!
//! - 結果は 3 値: OS から表示されたことを確かめられた `Ok(Shown)`（本 Issue の
//!   macOS/Windows 実装では返さない。iOS の `willPresent`・Web の `onshow` 等、
//!   確認手段を持つ実装が後続 Issue で使う）/ OS へ渡したが表示されたかは確かめ
//!   られない `Ok(Submitted)`（macOS `osascript`・Windows Toast はこちら）/
//!   権限ダイアログを閉じただけで未決定の `Ok(Cancelled)`（失敗ではない。
//!   `device-bridge-contracts.md` の「10. キャンセル・正常終了・失敗の三値」参照。
//!   本 Issue の macOS/Windows 実装では発生しない）
//! - 失敗は `Err(NotificationError)`。写像は次のとおり
//!   - タイトル・本文の検証違反 → `InvalidInput`（[`NotificationRequest::new`]）
//!   - 利用者が通知を拒否 → `PermissionDenied("notification")`
//!   - OS 全体・グループポリシーで通知が無効 → `Disabled("notification")`
//!   - API・コマンドが無い（Linux、`osascript` 不在等） → `Unsupported("notification")`
//!   - 子プロセス異常終了・期限超過・OS 呼び出し失敗 → `Internal("notification ...")`
//!   - Android で権限ダイアログの回答前に Activity が破棄された → `Internal("notification interrupted")`
//!     （利用者のキャンセルではない。公開側の poll や同期の待ちを止めたままにしないため破棄時に 1 回だけ確定する）
//!   - iOS・Android で先行の要求が進行中・未取得 → `Internal("notification busy")`（先行は置き換えない）
//!   - Android の Activity 再生成で要求が失われた → `Internal("notification reset")`
//! - タイトル・本文はログにも、エラーの文言にも出さない（security.md A09）
//! - 初期化に失敗した実装は `Unsupported` を返し、ダミーの成功実装へは倒さない
//!   （`device-bridge-contracts.md` の「6. 嘘の成功」参照。[`UnsupportedNotifier`] を使う）
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1509）の契約。移すまで wasm32 は `Unsupported`。
//! 権限の要求が Promise を返すため `platform_notification()` は wasm32 でも [`UnsupportedNotifier`]。
//!
//! - 入口: `begin_notification` / `poll_notification` / `discard_notification` の wasm32 分岐（iOS・Android と同じ関数）。
//!   begin は押下に続く同期区間で呼ぶ（`requestPermission()` の前に `await` を挟まない）
//! - 呼び出し時点の `Notification.permission` で分ける: secure context でない・`Notification` が無い → begin が
//!   `Err(Unsupported("notification"))`。`granted` → その場で `new Notification` を作り結果を置く。`denied` → ダイアログを出さず
//!   `Err(PermissionDenied("notification"))` を置く。`default` → `requestPermission()` の解決を待ち、`granted` なら作る、
//!   `denied` なら `PermissionDenied`、`default`（閉じただけ）なら `Ok(Cancelled)`
//! - 作った結果は `Ok(Submitted)`（`Shown` は返さない。`show` イベントは OS の抑止を確かめられない）。`new Notification` の
//!   `TypeError` → `Unsupported("notification")`、その他の例外 → `Internal("notification show")`、`requestPermission()` の
//!   失敗・Promise を返さない実装 → `Internal("notification permission")` / `Unsupported("notification")`
//! - 画面 effect（DOM 出力の `notification_send`）と同じ要求の追跡を使う。どちらかが進行中・未取得の間の begin は
//!   `Err(Internal("notification busy"))`。権限ダイアログに期限は張らず、確定まで次の begin は断る。discard してもダイアログは閉じず、
//!   後から許可されても通知は作らない（捨てた要求の続きは id の照合で止める）

use crate::error::NotificationError;

/// タイトルの最大長（バイト）。macOS 実装は `osascript` へ標準入力経由で
/// AppleScript ソースを渡す（`macos.rs` の `osascript_script` 参照。argv には出さない、
/// codex 指摘 P1、PR #1008）が、通知の実用上十分な長さとして OS 標準的な
/// 通知のタイトル欄の目安を採用し、際限なく長い入力は事前に弾く。
const TITLE_MAX_LEN: usize = 256;

/// 本文の最大長（バイト）。[`TITLE_MAX_LEN`] と同じ理由。通知本文は複数行を
/// 想定するため、タイトルより広く確保する。
const BODY_MAX_LEN: usize = 4096;

/// 通知の結果。[`Notifier::notify`] の契約（モジュール doc）を参照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyOutcome {
    /// OS から実際に表示されたことを確かめられた（本 Issue の実装では返さない）。
    Shown,
    /// OS へ渡したが、表示されたかどうかは確かめられない。
    Submitted,
    /// 利用者が権限ダイアログを閉じるだけで未決定のまま終わった（失敗ではない）。
    Cancelled,
}

/// 検証済みの通知内容。[`NotificationRequest::new`] 以外で作れない（検証の SSOT、
/// `fandhe_device::share::ShareRequest::new` と同じ方針）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationRequest {
    title: String,
    body: String,
}

impl NotificationRequest {
    /// `title`・`body` を検証して構築する。
    ///
    /// - `title`: trim 後に空なら `InvalidInput("notification title")`。NUL 混入・
    ///   [`TITLE_MAX_LEN`] 超過も同様
    /// - `body`: 空でもよい（trim 後の空判定はしない）。NUL 混入・[`BODY_MAX_LEN`]
    ///   超過は `InvalidInput("notification body")`
    /// - 値は trim せずそのまま保持する（`device-bridge-contracts.md` の「8. 秘密値」の
    ///   「入力どおりに保存する」方針を通知文にも適用する）
    /// - 長さ上限は際限のない入力による子プロセスへの負荷・スクリプト生成コストを
    ///   避けるための事前検証（codex 指摘、PR #1008）
    pub fn new(title: &str, body: &str) -> Result<Self, NotificationError> {
        if title.trim().is_empty() {
            return Err(NotificationError::InvalidInput("notification title"));
        }
        if title.contains('\0') {
            return Err(NotificationError::InvalidInput("notification title"));
        }
        if title.len() > TITLE_MAX_LEN {
            return Err(NotificationError::InvalidInput("notification title"));
        }
        if body.contains('\0') {
            return Err(NotificationError::InvalidInput("notification body"));
        }
        if body.len() > BODY_MAX_LEN {
            return Err(NotificationError::InvalidInput("notification body"));
        }
        Ok(Self {
            title: title.to_string(),
            body: body.to_string(),
        })
    }

    /// 通知のタイトル（trim 前・NUL 無しを保証）。
    pub fn title(&self) -> &str {
        &self.title
    }

    /// 通知の本文（空文字列を許容、NUL 無しを保証）。
    pub fn body(&self) -> &str {
        &self.body
    }
}

/// ローカル通知の契約（モジュール doc の「契約」節を参照）。
pub trait Notifier: Send + Sync {
    /// OS へ通知の表示を 1 回依頼する。
    ///
    /// コールバック型の OS（iOS・Android）では、[`platform_notification`](crate::platform_notification) が返す実装
    /// （`NativeNotifier`）は OS の完了（権限ダイアログの応答を含む）まで呼び出しスレッドを塞ぐ。待ちの終わり方は、OS の結果が
    /// 届く・同時に 1 件のため先行（画面経由を含む）があれば `Internal("notification busy")` で即座に戻る・Android の Activity
    /// 再生成か、別スレッドが同じ id を打ち切ったときに `Internal("notification reset")` で戻る、のいずれか。Android で権限
    /// ダイアログの回答前に Activity が破棄されたときは、旧 Activity の破棄が届けた `Internal("notification interrupted")` で戻る
    /// （再生成の reset は公開側の届いた結果を残す）。それが届く前に reset が走ったときだけ `Internal("notification reset")`。
    /// OS のコールバックが失われると戻らない。待ちを打ち切りたいときは [`begin_notification`](crate::begin_notification) /
    /// [`poll_notification`](crate::poll_notification) / [`discard_notification`](crate::discard_notification) を使う。
    /// discard した要求は「未確定」で、失敗ではない。OS 側で後から通知が出されうる（結果は届かず、id で照合して捨てる）。
    /// OS が進行中の間は次の要求を busy で断る（先行を置き換えると、キャンセルと返した通知が後から出るため）。
    ///
    /// 守らない範囲: OS の結果が届かないまま失われると、プロセス終了（Android は再生成の reset）まで busy が続く。
    /// 先行を置き換えないための上限。
    fn notify(&self, request: &NotificationRequest) -> Result<NotifyOutcome, NotificationError>;
}

/// 対応不可プラットフォーム用（Linux、初期化失敗時のフォールバック）。常に
/// `Unsupported("notification")` を返す（ダミーの成功実装へは倒さない契約）。
pub struct UnsupportedNotifier;

impl Notifier for UnsupportedNotifier {
    fn notify(&self, _request: &NotificationRequest) -> Result<NotifyOutcome, NotificationError> {
        Err(NotificationError::Unsupported("notification"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_rejects_empty_title() {
        let err = NotificationRequest::new("", "body").unwrap_err();
        assert!(matches!(
            err,
            NotificationError::InvalidInput("notification title")
        ));
    }

    #[test]
    fn new_rejects_blank_only_title() {
        let err = NotificationRequest::new("   ", "body").unwrap_err();
        assert!(matches!(
            err,
            NotificationError::InvalidInput("notification title")
        ));
    }

    #[test]
    fn new_rejects_title_with_embedded_nul() {
        let err = NotificationRequest::new("a\0b", "body").unwrap_err();
        assert!(matches!(
            err,
            NotificationError::InvalidInput("notification title")
        ));
    }

    #[test]
    fn new_rejects_body_with_embedded_nul() {
        let err = NotificationRequest::new("title", "a\0b").unwrap_err();
        assert!(matches!(
            err,
            NotificationError::InvalidInput("notification body")
        ));
    }

    #[test]
    fn new_rejects_title_over_max_len() {
        let title = "a".repeat(TITLE_MAX_LEN + 1);
        let err = NotificationRequest::new(&title, "body").unwrap_err();
        assert!(matches!(
            err,
            NotificationError::InvalidInput("notification title")
        ));
    }

    #[test]
    fn new_accepts_title_at_max_len() {
        let title = "a".repeat(TITLE_MAX_LEN);
        assert!(NotificationRequest::new(&title, "body").is_ok());
    }

    #[test]
    fn new_rejects_body_over_max_len() {
        let body = "a".repeat(BODY_MAX_LEN + 1);
        let err = NotificationRequest::new("title", &body).unwrap_err();
        assert!(matches!(
            err,
            NotificationError::InvalidInput("notification body")
        ));
    }

    #[test]
    fn new_accepts_body_at_max_len() {
        let body = "a".repeat(BODY_MAX_LEN);
        assert!(NotificationRequest::new("title", &body).is_ok());
    }

    #[test]
    fn new_accepts_empty_body() {
        let request = NotificationRequest::new("title", "").unwrap();
        assert_eq!(request.title(), "title");
        assert_eq!(request.body(), "");
    }

    #[test]
    fn new_does_not_trim_title_or_body() {
        let request = NotificationRequest::new("  title  ", "  body  ").unwrap();
        assert_eq!(request.title(), "  title  ");
        assert_eq!(request.body(), "  body  ");
    }

    #[test]
    fn unsupported_notifier_returns_unsupported_error() {
        let request = NotificationRequest::new("title", "body").unwrap();
        let err = UnsupportedNotifier.notify(&request).unwrap_err();
        assert!(matches!(
            err,
            NotificationError::Unsupported("notification")
        ));
    }

    /// モック `Notifier`（`PermissionDenied` 固定）が成功へ化けないことを固定する
    /// （`fandhe-cap-share-sheet` の `contract.rs::AlwaysCancelledShare` と同じ「契約側の経路を固定する」目的）。
    struct AlwaysDeniedNotifier;

    impl Notifier for AlwaysDeniedNotifier {
        fn notify(
            &self,
            _request: &NotificationRequest,
        ) -> Result<NotifyOutcome, NotificationError> {
            Err(NotificationError::PermissionDenied("notification"))
        }
    }

    #[test]
    fn mock_permission_denied_does_not_become_success() {
        let request = NotificationRequest::new("title", "body").unwrap();
        let err = AlwaysDeniedNotifier.notify(&request).unwrap_err();
        assert!(matches!(
            err,
            NotificationError::PermissionDenied("notification")
        ));
    }
}

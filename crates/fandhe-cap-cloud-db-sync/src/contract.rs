//! iCloud データベース同期（プライベートデータベースの 1 レコードに文字列を保存・取得する）の抽象
//! （対応表 `docs/device/capabilities/cloud-db-sync.json`）。
//!
//! 扱う範囲は 1 つのレコード型の 1 件だけで、`driver` がワーカースレッドで呼ぶ（ブロッキングの契約）。
//! 正はいつもサーバー（OS）で、Rust 側に写し・送信待ち・アカウント状態の記憶を持たない。
//!
//! # 契約
//!
//! - アカウント: 操作のたびに OS へ iCloud アカウントの状態を問い合わせ、使えない 4 値は
//!   [`CloudDbError::Account`] にそのまま写す。使えないまま保存・取得へ進まない
//! - 取得: 毎回サーバーから読む。レコードがまだ無いときは `Ok(None)`（失敗にしない）
//! - 保存: サーバーの今の版を読んでから上書きする。その間に別の端末が変えたら [`CloudDbError::Conflict`]
//!   を返し、サーバーの値を正として残す（自動で再試行・統合しない）
//! - 変更の検知は利用者の再取得だけで行い、push・タイマーを使わない
//! - 期限: 実装は引数の `timeout` 以内に必ず戻る。値は [`OP_TIMEOUT`] だけ
//! - 保存する文字列と OS のエラー値をログ・エラーに出さない
//!
//! 守らない: 複数レコード・共有データベース・ファイル（`CKAsset`）・オフラインの送信待ち・スキーマの用意
//! （CloudKit Console での利用者の作業）。

use std::time::Duration;

/// 保存できる文字列の上限（UTF-8 のバイト数）。
pub const MAX_TEXT_BYTES: usize = 1000;

/// 保存・取得 1 回の期限（アカウントの問い合わせを含む）。
pub const OP_TIMEOUT: Duration = Duration::from_secs(30);

/// iCloud アカウントが使えない理由（OS の `CKAccountStatus` の available 以外の 4 値）。
/// 文言は固定で、OS の文言・エラー値を含まない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AccountIssue {
    /// iCloud にサインインしていない。
    #[error("iCloud にサインインしていません")]
    NoAccount,
    /// ペアレンタルコントロール・管理設定で制限されている。
    #[error("iCloud の利用が制限されています")]
    Restricted,
    /// 状態を確かめられなかった。
    #[error("iCloud アカウントの状態を確かめられません")]
    CouldNotDetermine,
    /// 一時的に使えない（サインイン済みだが確認待ちなど）。
    #[error("iCloud アカウントが一時的に使えません")]
    TemporarilyUnavailable,
}

/// 保存・取得の失敗の種類。文言は固定で、保存する文字列・OS のエラー値を含まない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CloudDbError {
    /// 対象外の OS・実装前。
    #[error("このプラットフォームでは未対応です: cloud-db-sync")]
    Unsupported,
    /// iCloud アカウントが使えない。
    #[error("{0}: cloud-db-sync")]
    Account(AccountIssue),
    /// 保存する文字列が空・上限超え（[`validate_text`]）。
    #[error("保存する文字列が空か長すぎます: cloud-db-sync")]
    InvalidInput,
    /// 保存の間にサーバーの版が変わった。サーバーの値が正。
    #[error("ほかの端末の変更と競合しました: cloud-db-sync")]
    Conflict,
    /// 期限内に結果が確定しない。
    #[error("期限内に終わりませんでした: cloud-db-sync")]
    Timeout,
    /// 上記以外の OS 呼び出しの失敗（ネットワーク・容量・スキーマ未用意を含む）。
    #[error("内部エラーが発生しました: cloud-db-sync")]
    Failed,
}

/// iCloud データベース同期の契約（モジュール doc の「契約」節）。
pub trait CloudDb: Send + Sync {
    /// 文字列をサーバーのレコードへ保存する。`text` は [`validate_text`] 済みで渡す。
    fn save_text(&self, text: &str, timeout: Duration) -> Result<(), CloudDbError>;
    /// サーバーのレコードの文字列を読む。レコードが無ければ `Ok(None)`。
    fn fetch_text(&self, timeout: Duration) -> Result<Option<String>, CloudDbError>;
}

/// 対象外 OS・実装前のフォールバック。ダミーの成功実装へは倒さない。
pub struct UnsupportedCloudDb;

impl CloudDb for UnsupportedCloudDb {
    fn save_text(&self, _text: &str, _timeout: Duration) -> Result<(), CloudDbError> {
        Err(CloudDbError::Unsupported)
    }
    fn fetch_text(&self, _timeout: Duration) -> Result<Option<String>, CloudDbError> {
        Err(CloudDbError::Unsupported)
    }
}

/// 保存する文字列を検査する。前後の空白を除いて空、または [`MAX_TEXT_BYTES`] を超えると
/// [`CloudDbError::InvalidInput`]。戻り値は前後の空白を除いた文字列。
pub fn validate_text(text: &str) -> Result<&str, CloudDbError> {
    let t = text.trim();
    if t.is_empty() || t.len() > MAX_TEXT_BYTES {
        return Err(CloudDbError::InvalidInput);
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_never_succeeds() {
        assert_eq!(
            UnsupportedCloudDb.save_text("a", OP_TIMEOUT),
            Err(CloudDbError::Unsupported)
        );
        assert_eq!(
            UnsupportedCloudDb.fetch_text(OP_TIMEOUT),
            Err(CloudDbError::Unsupported)
        );
    }

    #[test]
    fn errors_have_fixed_messages() {
        assert_eq!(
            CloudDbError::Account(AccountIssue::NoAccount).to_string(),
            "iCloud にサインインしていません: cloud-db-sync"
        );
        let e: &dyn std::error::Error = &CloudDbError::Conflict;
        assert!(e.to_string().ends_with(": cloud-db-sync"));
    }

    #[test]
    fn validate_text_trims_and_bounds() {
        assert_eq!(validate_text("  メモ \n"), Ok("メモ"));
        assert_eq!(validate_text(" \t"), Err(CloudDbError::InvalidInput));
        let max = "a".repeat(MAX_TEXT_BYTES);
        assert_eq!(validate_text(&max), Ok(max.as_str()));
        assert_eq!(
            validate_text(&format!("{max}a")),
            Err(CloudDbError::InvalidInput)
        );
        // 文字数ではなくバイト数で数える（「あ」は 3 バイト）。
        let wide = "あ".repeat(MAX_TEXT_BYTES / 3 + 1);
        assert_eq!(validate_text(&wide), Err(CloudDbError::InvalidInput));
    }
}

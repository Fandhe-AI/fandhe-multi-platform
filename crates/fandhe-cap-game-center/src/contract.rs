//! ゲーム基盤（iOS の Game Center 等）へのサインインの契約。対応表 `docs/device/capabilities/game-center.json`。
//!
//! 本 crate の `driver` がワーカースレッドで [`GameCenter::sign_in`] を呼ぶ（ブロッキング）。
//! OS がサインイン画面を出すことがあり、利用者の操作を [`SIGN_IN_TIMEOUT`] まで待つ。
//!
//! # 契約
//!
//! - 成功は「OS がこの利用者をサインイン済みと返した」ことだけ。利用者の名前・ID は返さない
//! - 失敗は [`GameCenterError`] の固定の種類。閉じた・期限切れは `NotSignedIn`、アプリの未登録は
//!   `NotConfigured` で、どれも成功へ畳まない
//! - 実装は `timeout` 以内に必ず戻る。期限後に OS の画面が残ることはある（閉じる API が無い）
//! - 範囲はサインインまで。ランキング・実績・マルチプレイは持たない

use std::time::Duration;

use crate::error::GameCenterError;

/// サインインの期限。サインイン画面でパスワードを打つ時間を見込む。各 OS 実装は別の期限を持たない。
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(120);

/// サインインの契約（モジュール doc の「契約」節）。
pub trait GameCenter: Send + Sync {
    /// サインインを 1 回試す。ワーカースレッドから呼ぶブロッキング呼び出しで、`timeout` 以内に戻る。
    fn sign_in(&self, timeout: Duration) -> Result<(), GameCenterError>;
}

/// 非対応の OS 用。常に `Unsupported`。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedGameCenter;

impl GameCenter for UnsupportedGameCenter {
    fn sign_in(&self, _timeout: Duration) -> Result<(), GameCenterError> {
        Err(GameCenterError::Unsupported)
    }
}

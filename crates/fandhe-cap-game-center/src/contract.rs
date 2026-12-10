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
//! - 同時の呼び出しは 1 プロセス内で進行中の 1 回にまとめ、後の呼び出しは同じ結果を自分の `timeout` まで待つ
//!   （OS のサインインの受け口がプロセスに 1 つのため）。拒否はしない。複数プロセスは守備範囲外
//! - 期限切れで失敗を返した要求は、その後に OS のサインインを始めない
//! - 範囲はサインインまで。ランキング・実績・マルチプレイは持たない
//!
//! # 同時の呼び出しと状態（OS のサインインの受け口がプロセスに 1 つの OS。iOS）
//!
//! - まとめる: 進行中の要求があれば新しく始めず、同じ結果を自分の `timeout` まで待つ。拒否はしない
//! - 状態: 要求は「待ち → 開始済み → 完了」と移る。待つ呼び出しが全員期限切れになると、
//!   「待ち」か「開始済み」から「期限切れ」へ移る
//! - 判定と開始は 1 つの遷移: OS の開始・サインイン画面の表示は、同じロックの中で「待ち → 開始済み」
//!   （表示は「開始済み」のままか）を確かめたときだけ行う。期限切れの確定も同じロックで行う
//! - 開始の後に期限が切れた要求の結果は捨てる。期限切れの呼び出しは `NotSignedIn` で、後から成功に変わらない
//! - OS が受け付けないスレッド（iOS の main thread）からの呼び出しは、要求に加わる前に `Internal` で弾き、
//!   ほかの呼び出しの結果に混ぜない
//!
//! 守らない: 複数プロセス間のまとめ、期限後に残った OS の画面（閉じる API が無い）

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

//! ゲーム基盤（iOS の Game Center 等）へのサインインの契約。対応表 `docs/device/capabilities/game-center.json`。
//!
//! 本 crate の `driver` がワーカースレッドで [`GameCenter::sign_in`] を呼ぶ（ブロッキング）。
//! OS がサインイン画面を出す実装では、利用者の操作を [`SIGN_IN_TIMEOUT`] まで待つ。
//! iOS は未サインインのとき、GameKit が渡すサインイン画面を main queue で出す（handler は main 以外からも来る）。
//!
//! # 契約
//!
//! - 成功は「OS がこの利用者をサインイン済みと返した」ことだけ。利用者の名前・ID は返さない
//! - 失敗は [`GameCenterError`] の固定の種類。閉じた・期限切れは `NotSignedIn`、アプリの未登録は
//!   `NotConfigured` で、どれも成功へ畳まない
//! - 実装は `timeout` 以内に戻る。例外は画面の表示中（main queue での表示 1 回の間）に期限が来たときで、
//!   表示が終わってから `NotSignedIn` で戻る（遅れは表示 1 回分）。期限後に OS の画面が残ることはある（閉じる API が無い）
//! - 範囲はサインインまで。ランキング・実績・マルチプレイは持たない
//!
//! # 同時の呼び出しと状態（OS のサインインの受け口がプロセスに 1 つの OS。iOS）
//!
//! - まとめる: 進行中の要求があれば新しく始めず、同じ結果を自分の `timeout` まで待つ。拒否はしない
//! - 状態: 要求は「待ち → 開始済み → 完了」と移り、画面の表示の間だけ「開始済み → 表示中 → 開始済み・完了」を挟む。
//!   待つ呼び出しが全員期限切れになると、「待ち」か「開始済み」から「期限切れ」へ移る（「表示中」からは移らない）
//! - 判定と開始は 1 つの遷移: OS の開始は、同じロックの中で「待ち → 開始済み」へ移せたときだけ行う。
//!   期限切れの確定も同じロックで行う
//! - 表示: サインイン画面は main queue で、同じロックの中で「開始済み → 表示中」へ移せたときだけ出す。
//!   判定の結果をロックの外へ持ち出さない。表示中は「完了」へ移さず、その間に届いた OS の結果（最後の 1 つ）は
//!   保留して表示の終わりで確定する。出せなかったときは、保留が無ければ未サインインで確定する
//! - 期限の判定: 各呼び出しの期限は呼び出しの開始から数え、結果が確定した時点と比べる。期限の後に確定した結果は、
//!   その呼び出しには `NotSignedIn` で返す（期限後の成功は返さない）
//! - 開始の後に期限が切れた要求の結果は捨てる。期限切れの呼び出しは `NotSignedIn` で、後から成功に変わらない
//! - OS が受け付けないスレッド（iOS の main thread）からの呼び出しは、要求に加わる前に `Internal` で弾き、
//!   ほかの呼び出しの結果に混ぜない
//!
//! 守らない: 複数プロセス間のまとめ、期限後に残った OS の画面（閉じる API が無い）

use std::time::Duration;

use crate::error::GameCenterError;

/// サインインの期限。利用者がサインイン画面で ID・パスワードを打ち終えるまでを見込む。
///
/// 呼び出しの開始から数え、画面の表示で延ばさない。過ぎたら `NotSignedIn` で戻り、出した画面は残りうる。
/// 表示中に過ぎたら、表示が終わってから `NotSignedIn` で戻る。OS が結果を返さないときもこの期限で戻る。
/// 各 OS 実装は別の期限を持たない。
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

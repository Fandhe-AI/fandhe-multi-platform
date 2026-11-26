//! Phase 11 の拡充ループ（親 #100、Issue #390）: OS 管理のバックグラウンドダウンロードの契約。
//! `crates/fandhe-cap-background-download/src/driver.rs`（effect ドライバ）が [`BackgroundDownload`] を
//! 呼び、各 OS 実装（macOS: background `NSURLSession` = #390、iOS・Android・Windows・Web は後続の子）が
//! 本トレイトを実装する。ファイル 1 つの転送を OS に依頼し、アプリが閉じても OS が続ける。
//! `http-get`（前面の GET 1 回）や `background_task`（短時間の処理）とは別機能。
//!
//! 範囲は「開始」「取り消し」「状態の読み出し」のみ。再開・複数ファイル・一時停止・URL 入力・
//! 完了通知・背景で失敗したときの理由の保存は扱わない。保存先はアプリのキャッシュ内の固定名
//! 1 ファイル（[`FILE_NAME`]）で、サーバー由来のファイル名は使わない（A01）。
//!
//! # 結果の種類（契約表 6・10）
//!
//! - 利用者の取り消し（Apple の `NSURLErrorCancelled`、Android の `remove` 後、BITS の `Cancel`、
//!   Web の abort）は [`DownloadStatus::Cancelled`]。失敗にしない
//! - HTTP エラー・0 バイト・接続失敗・リダイレクト先の不許可は [`DownloadStatus::Failed`]
//!   （判定は [`completion_status`] を全 OS で共有する）
//! - 非対応・初期化の失敗は `Err(Unsupported("background download"))`。ダミーの成功実装へ倒さない
//! - `Failed` の文言は短い固定文にし、URL・パス・OS の生のエラー文を入れない（A09）
//!
//! # 世代（契約表 2）・期限（契約表 3）
//!
//! `start` ごとに実装が転送の世代を採番し、置き換え後や取り消し後に届いた古い転送の通知は
//! 世代で照合して捨てる（判定と更新は同じロックの内側）。期限は設けず OS の既定に任せる
//! （取り消しで止められる）。経過時間は測らない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1518）の契約。移すまで wasm32 は `Unsupported`。
//! [`BackgroundDownload`] は依頼（`start`・`cancel`）と読み戻し（`status`）に分かれているので、Web も同期の
//! `platform_background_download()` の wasm32 分岐で実装を返す（begin / poll は足さない。screen-orientation と同じ）。
//! Background Fetch・Cache Storage は Promise のため、`start`・`cancel` の `Ok` は依頼を受け付けただけを表し、結果は `status` に表れる。
//!
//! - 経路: 専用の Service Worker（本 crate の `web/background-download-sw.js`。機能の宣言の `web.files` で `cargo fandhe build --os web`
//!   が成果物の直下へ写す）を専用 scope で登録し、`fandhe-platform-web` の
//!   Service Worker の土台で `active` を待ってから `backgroundFetch.fetch` を呼ぶ。保存先は Cache Storage で、key と世代の扱いは
//!   移す前の `fandhe-web-dom::background_download` のまま（`current` を先に差し替えてから旧世代を消す）
//! - 同期に返す失敗: secure context 外・`serviceWorker`・`BackgroundFetchManager`・`caches` のどれかが無い → `Unsupported`。
//!   `start` の URL は document の base で絶対 URL にしてから `check_url` に通し（公開入口の入力を Web でも検証する）、
//!   解決できなければ `InvalidInput("background download url")`、通らなければ `Http`。公開入口の前の依頼が確定する前の
//!   `start`・`cancel` は `Internal("background download busy")`（待ち行列にしない）
//! - start: 進行中の転送があれば abort してから新しい世代で始める（置き換え）。登録・`fetch()` の reject は例外の `name` だけで
//!   分け（`NotAllowedError` → 許可なし、それ以外 → 開始の失敗）、次の `start`・`cancel` まで `status` が `Failed`（固定文言）を返す。
//!   失敗した開始の `current` は残さない
//! - cancel: abort してから世代を差し替え、`Cancelled` を書く。abort が失敗したら世代を変えず、`status` に転送中が残る
//! - status: 最後に読んだ値を返し、読み出しが飛行中でなければ 1 回だけ非同期に読み直す。値が変わったら置いてから
//!   `fandhe_runtime::request_repaint()`。最初の読み出しが終わるまでは `Err(Internal)`（`Idle` と見せない）
//! - 公開入口と DOM 出力の画面は表を共有しない（公開入口はページに 1 つ）。Cache Storage・Service Worker の登録はオリジンに 1 つなので
//!   共有し、同時に使ったときの順序は複数タブと同じく守らない
//! - DOM 出力の画面は、同名の wasm32 版 `driver::background_download_effect`（`fandhe_platform_web::Applier` を受け取る）が移す前と
//!   同じに動かす（進行中なら `start` しない、マウントの破棄後は副作用を起こさない、500 ms のポーリング）。マウントの破棄は
//!   `on_mount_release` でそのマウントのタイマーと飛行中の印を解く（`fandhe-web-dom` の `release_features` の行を消す）
//! - 期限は `fandhe-platform-web` の土台の `active` 待ち（有限回）だけで、経過時間は測らない（`Instant`・`SystemTime` を使わない）。
//!   `pagehide`・`visibilitychange` は購読しない（ページを閉じても続く転送が目的）。`shutdown` を持たないので `register_teardown()` は不要
//! - URL・例外の `message`・`failureReason` の生文字列は画面・ログへ出さない
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 プロセス内の開始・取り消し・完了の順序、失敗を成功値へ畳まないこと、一時ファイルと
//! ジョブの解放。二重開始は「置き換え」（前の転送を取り消し、前回のファイルを消してから開始）。
//!
//! 守らない範囲: リダイレクトは OS が自動で追う（Apple は完了時に最終 URL を [`crate::http::check_url`]
//! で検証し直し、外れていればファイルを捨てて `Failed`）。背景で失敗した理由と前回の完了表示は
//! 再起動で失われる（`status` は参考値。再起動後は再接続できた転送を `Running`、それ以外は `Idle`）。
//! 利用者の強制終了時の挙動は OS に従う（iOS のスワイプ終了は取り消し）。複数プロセス・複数タブ。
//! ポーリング間隔ぶんの表示の遅れ。接続できない間に失敗を確定するかは OS に従う（Apple の background session は
//! 接続を待ち続けるため `Running` のままになりうる。利用者は取り消しで止める）。

use crate::error::BackgroundDownloadError;

/// 保存先のファイル名（アプリのキャッシュ内の固定名）。
pub const FILE_NAME: &str = "background-download";

/// 転送の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadStatus {
    /// 未開始（再起動後で再接続できなかった場合を含む）。
    Idle,
    /// 転送中。
    Running {
        /// 受信済みバイト数。
        received: u64,
        /// 総バイト数（不明なら `None`）。
        total: Option<u64>,
    },
    /// 完了。
    Completed {
        /// 保存したファイルのバイト数。
        bytes: u64,
    },
    /// 利用者の取り消し。失敗ではない。
    Cancelled,
    /// 失敗。固定の短い文言（URL・パス・OS の生の文言を含めない）。
    Failed(String),
}

/// OS 管理のバックグラウンドダウンロード。
pub trait BackgroundDownload: Send + Sync {
    /// 転送を開始する（置き換え）。最初に [`crate::http::check_url`] を通し、前回のファイルを消す。
    fn start(&self, url: &str) -> Result<(), BackgroundDownloadError>;
    /// 転送を取り消し、途中まで落としたファイルと完了済みファイルを消す。冪等（何もなくても `Ok`）。
    fn cancel(&self) -> Result<(), BackgroundDownloadError>;
    /// 最新状態。`Err` は読み出しの失敗で、`Idle` と混同しない。
    fn status(&self) -> Result<DownloadStatus, BackgroundDownloadError>;
}

/// 非対応 OS 向け。3 メソッドとも `Unsupported` を返し、成功を装わない。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedBackgroundDownload;

impl BackgroundDownload for UnsupportedBackgroundDownload {
    fn start(&self, _url: &str) -> Result<(), BackgroundDownloadError> {
        Err(BackgroundDownloadError::Unsupported("background download"))
    }
    fn cancel(&self) -> Result<(), BackgroundDownloadError> {
        Err(BackgroundDownloadError::Unsupported("background download"))
    }
    fn status(&self) -> Result<DownloadStatus, BackgroundDownloadError> {
        Err(BackgroundDownloadError::Unsupported("background download"))
    }
}

/// 完了した転送を判定する純関数（全 OS で共有。契約表 6「嘘の成功」）。HTTP の状態が 2xx でない、
/// または 0 バイトなら `Failed`。HTTP の状態を持たない OS は `None` を渡しバイト数だけで判定する。
pub fn completion_status(http_status: Option<u16>, bytes: u64) -> DownloadStatus {
    match http_status {
        Some(code) if !(200..300).contains(&code) => DownloadStatus::Failed(format!("HTTP {code}")),
        _ if bytes == 0 => DownloadStatus::Failed("空のファイルです".to_string()),
        _ => DownloadStatus::Completed { bytes },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_never_succeeds() {
        let d = UnsupportedBackgroundDownload;
        assert!(matches!(
            d.start("https://x/"),
            Err(BackgroundDownloadError::Unsupported(_))
        ));
        assert!(matches!(
            d.cancel(),
            Err(BackgroundDownloadError::Unsupported(_))
        ));
        assert!(matches!(
            d.status(),
            Err(BackgroundDownloadError::Unsupported(_))
        ));
    }

    #[test]
    fn completion_status_checks_http_and_size() {
        assert_eq!(
            completion_status(Some(404), 40),
            DownloadStatus::Failed("HTTP 404".into())
        );
        assert!(matches!(
            completion_status(Some(500), 40),
            DownloadStatus::Failed(_)
        ));
        assert!(matches!(
            completion_status(Some(200), 0),
            DownloadStatus::Failed(_)
        ));
        assert_eq!(
            completion_status(Some(200), 40),
            DownloadStatus::Completed { bytes: 40 }
        );
        assert_eq!(
            completion_status(None, 40),
            DownloadStatus::Completed { bytes: 40 }
        );
        assert!(matches!(
            completion_status(None, 0),
            DownloadStatus::Failed(_)
        ));
    }
}

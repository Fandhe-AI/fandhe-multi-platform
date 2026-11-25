//! `<input type="file">` で選ぶ画面の共通の駆動（[`drive`]、`wasm32` 専用）。
//!
//! 「ファイル選択」（Issue #875）・「TSV 読み込み」（Issue #981）・「写真選択」（Issue #1103）の Web は #1515 で機能 crate
//! （`fandhe-cap-file-picker`・`fandhe-cap-photo-picker`）の `web.rs` へ移した。本モジュールに残るのは、まだ移していない
//! 「バーコード読み取り」（`barcode_scan.rs`）・「動画の撮影」（`video_capture.rs`、Issue #824）が共有する [`drive`]・[`WebPickHooks`]・
//! [`read`] だけ。2 機能を移したら本モジュールごと消す。
//!
//! `<input>` の生成・購読・解放は `fandhe_platform_web` の隠した input の土台（`open_file_input`・`read_file`）が持つ（#1515）。
//! 要求のたびに新しく作り、確定・マウント破棄で除く。
//!
//! # ブラウザ側の制約
//!
//! - **ユーザー操作起因が必須**: `input.click()` は、ボタンの `click` ハンドラから
//!   始まる同期チェーン（click → 状態更新 → 再描画 → effect）の中で呼ぶ
//!   （`fandhe-cap-tts` の `web.rs` の `speak()` と同じ論拠）。
//! - **`cancel` イベントはキャンセル検知の努力目標**: Chrome 113+ / Firefox 91+ /
//!   Safari 16.4+ で発火するが、非対応の古い環境では発火しない。発火しない場合は
//!   固定タイムアウトで「失敗」に倒さず、`Picking` のまま（ボタンが出ない状態）を
//!   維持する。マウントの破棄で土台が入力を閉じる
//! - **サイズ上限は 2 回確認する**: 読む前と読了後（`fandhe_platform_web::read_file`）
//!
//! ファイル名・例外の詳細（`message`）は `console` 出力・送信を一切行わない（security.md A09）。
//!
//! # 画面ごとの違いを [`WebPickHooks<S, R>`] へ切り出す理由
//!
//! `<input type="file">` を開いて結果を変換・反映する流れは画面の型に依存しない。画面状態 `S` へのアクセスと
//! `File` の変換だけを関数ポインタの束へ切り出し、[`drive`] がジェネリックに処理する
//! （`fandhe-cap-file-picker` の `driver.rs::PickHooks<S>` と同じ設計、契約表「使う部品」節参照）。

use std::future::Future;
use std::pin::Pin;

use fandhe_device::file_picker::MAX_FILE_BYTES;
use fandhe_platform_web::{open_file_input, read_file, InputOwner, ReadError};
use web_sys::File;

use super::mount::Applier;

/// 非対応ブラウザ・取得失敗時の案内（画面の `error` へ出る）。
const UNAVAILABLE: &str = "このブラウザではファイル選択を使えません";
/// 読み取り失敗（`array_buffer()` の reject・型変換失敗）時の案内。
const READ_FAILED: &str = "ファイルを読み取れませんでした";

/// `File` の内容を [`MAX_FILE_BYTES`] まで読み切る（上限の確認は `fandhe_platform_web::read_file` が 2 回行う）。
pub(crate) async fn read(file: File) -> Result<Vec<u8>, String> {
    read_file(&file, MAX_FILE_BYTES).await.map_err(|e| match e {
        ReadError::TooLarge => format!(
            "{} MiB を超えるファイルは選べません",
            MAX_FILE_BYTES / (1024 * 1024)
        ),
        ReadError::Failed => READ_FAILED.to_string(),
    })
}

/// 画面状態 `S` へのアクセスと `File` の変換を渡す関数ポインタの束
/// （`fandhe-cap-file-picker` の `driver.rs::PickHooks<S>` と同じ設計、
/// モジュール doc参照）。すべて `fn` ポインタ（クロージャ環境キャプチャ不可）のため
/// `Copy`（`derive` は `S: Copy` を要求してしまうため手実装）。
pub(crate) struct WebPickHooks<S, R> {
    /// 土台（`fandhe_platform_web::open_file_input`）で入力を引く機能の id。
    pub(crate) id: &'static str,
    /// `<input>` の `accept` 属性（`None` なら付けない。バーコード読み取りは `image/*`）。
    pub(crate) accept: Option<&'static str>,
    /// `<input>` の `capture` 属性（`None` なら付けない）。動画の撮影（#824）は
    /// `environment`。モバイルではカメラを開き、デスクトップでは無視されて通常の
    /// ファイル選択になる（HTML Media Capture）。
    pub(crate) capture: Option<&'static str>,
    /// 未発送の要求があれば世代番号を返す（画面の `take_request` 相当）。
    pub(crate) take_request: fn(&S) -> Option<u64>,
    /// `Requested` → `Picking` へ進める（画面の `mark_picking` 相当）。
    pub(crate) mark_picking: fn(&mut S),
    /// `change` で得た `File` を、画面へ渡す形 `R` へ非同期に変換する
    /// （バーコード読み取りは `barcode_scan.rs` の `scan_boxed`、動画の撮影は `video_capture.rs` の `probe`）。
    /// 第 1 引数は [`Applier::mount_id`]（マウントごとの資源を持つ変換だけが使う）。
    pub(crate) convert: fn(u64, File) -> ConvertFuture<R>,
    /// 完了を反映する（画面の `finish_pick`/`finish_import` 相当）。
    pub(crate) finish: fn(&mut S, u64, Result<Option<R>, String>),
}

/// [`WebPickHooks::convert`] の戻り値（`wasm32` は単一スレッドのため `Send` 不要）。
pub(crate) type ConvertFuture<R> = Pin<Box<dyn Future<Output = Result<R, String>>>>;

impl<S, R> Clone for WebPickHooks<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for WebPickHooks<S, R> {}

/// 要求を失敗として畳み、[`Applier::apply`] へ渡す（各構築失敗の分岐から共通で呼ぶ）。
fn fail<S: 'static, R: 'static>(
    applier: &Applier<S>,
    generation: u64,
    message: &'static str,
    hooks: WebPickHooks<S, R>,
) {
    applier.apply(move |s| (hooks.finish)(s, generation, Err(message.to_string())));
}

/// `mount_with_effect` へ渡す effect の共通本体。`hooks` が指す画面の要求を処理する（モジュール doc 参照）。
///
/// 要求が無ければ何もしない（`mount.rs` モジュール doc の「effect フック」節の契約）。
pub(crate) fn drive<S: 'static, R: 'static>(
    state: &S,
    applier: &Applier<S>,
    hooks: WebPickHooks<S, R>,
) {
    let Some(generation) = (hooks.take_request)(state) else {
        return;
    };
    let mount_id = applier.mount_id();
    applier.apply(hooks.mark_picking);

    // `<input>` の生成・購読・解放（確定・マウント破棄）は土台が持つ。click の同期チェーン内で開く
    // （ユーザー操作起点要件、モジュール doc 参照）。
    let done_applier = applier.clone();
    let opened = open_file_input(
        hooks.id,
        InputOwner::Mount(mount_id),
        hooks.accept,
        hooks.capture,
        move |file| {
            wasm_bindgen_futures::spawn_local(async move {
                let result = match file {
                    Some(file) => (hooks.convert)(mount_id, file).await.map(Some),
                    None => Ok(None),
                };
                done_applier.apply(move |s| (hooks.finish)(s, generation, result));
            });
        },
    );
    if opened.is_err() {
        fail(applier, generation, UNAVAILABLE, hooks);
    }
}

//! drag-drop（ファイルのドラッグ & ドロップ受け取り）の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行、#1302）。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`drag_drop_effect`）。契約（読み取りの検証・上限）は
//! `fandhe_device::drag_drop` に残る（file-association が未移行で共有するため）。Web は `web.rs`（#1521 で `fandhe-web-dom` から移した）。
//! デスクトップ（macOS・Windows）はウィンドウへのドロップを `fandhe_runtime::HostView::file_drag` 越しに観測し
//! （egui を知らない）、iOS（`UIDropInteraction`、`ios/fandhe_ios_drag_drop.m`）と Android（DecorView の
//! `View.OnDragListener`、`DragDropHelper` を `DragDropLifecycle` が束ねる）は OS のコールバックを集約器
//! （`drop_session`、セッション id が世代を兼ねる）へ push する。受け取り側のみで、送り側は範囲外。
//! 守る範囲は 1 プロセス内のセッション順序・画面外イベントの破棄・読み取りの上限（件数・サイズ・スレッド数）・
//! 失敗を成功と見せないこと。守らない範囲はドロップ処理中のプロセス死・複数ウィンドウ・OS 側のドロップ許可の差。
//!
//! 契約・effect ドライバ・OS 実装を 1 つに集める。画面の状態型を参照してよいのは `driver` だけ。
//!
//! # Web（wasm32）
//!
//! Web の実装は `web.rs`（#1521 で `fandhe-web-dom` の `drag_drop.rs` から移した）。ブラウザは HTML Drag and Drop API の
//! 出来事を文書全体へ届け、File API で中身を読ませるので、`#[fandhe::main]`（egui の canvas）の Web でも扱う
//! （デスクトップの `HostView::file_drag` と [`read_dropped`] はブラウザがパスを渡さないので使えない）。
//! `platform_drag_drop()` の wasm32 分岐は iOS・Android と同じく、通常は [`drop_session`] へ積んだ出来事を返し、
//! 購読の登録に失敗したときだけ `Err(`[`DropSetupError`]`)` を返す。
//!
//! - 購読: `window` の capture 段に `dragenter` / `dragover` / `dragleave` / `drop` と `keydown`・`pointermove` を付ける（eframe は
//!   canvas で `drop` の伝播を止めるため、bubbling の `document` では届かない）。登録はページで 1 回。受け付けは iOS・Android と
//!   同じく最後の呼び出しから 500 ms（`performance.now()` で測る）だけ有効で、外れている間は何もしない。有効な間はファイルを含む
//!   `dragenter`・`dragover`・`drop` の既定動作を止め（canvas の外へ落としてもページを離れない）、伝播は止めない（egui も
//!   `dropped_files` を受け取る）
//! - ホバー: `dragenter` / `dragover` で `Hover(true)`（ホバー中は繰り返さない）。取り消しの判定は DOM 出力の画面と同じ
//!   （`relatedTarget` が無く座標がビューポートの外、`Escape`、`dragover` が途切れたときの監視）で `Hover(false)`。終わりの
//!   知らせを取り逃しても戻るよう、押していない `pointermove`（ドラッグ中は届かない）も終わりとみなす
//! - 読み取り: `drop` の同期区間で各項目のフォルダの判別（`webkitGetAsEntry`）・名前・`File` を確定して
//!   [`drop_session::begin`] を呼ぶ（[`MAX_DROP_FILES`] を超えた分は読まず `overflow`）。各件は `spawn_local` で、読む前に
//!   フォルダ → `Folder`、`File.size` が [`MAX_FILE_BYTES`] 超 → `TooLarge` で弾き、`arrayBuffer()` の失敗 → `Unreadable`。
//!   結果は [`drop_session::item`] へ渡し、全件そろうと `Finished`。読み終えたら `fandhe_runtime::request_repaint()` で起こす。
//!   名前は `File.name`（ブラウザはパスを渡さない）。0 件のドロップは空の `Finished` で、画面側が失敗として扱う
//! - リスナーの登録に失敗したら登録済みの分を外し、[`DropSetupError`] を返す（次の呼び出しで登録し直す）
//! - 時刻: [`read_dropped`]（`std::fs`）は使わない。`fandhe_device` の drag_drop と file_picker の `SystemTime::now()` は
//!   試験（`cfg(test)`）の一時ファイル名だけで、wasm32 の本実装からは届かないので外すものは無い。期限と有効期間は
//!   `performance.now()` と `setTimeout` で測り、`Instant`・`SystemTime` は使わない
//! - 画面: ネイティブ版の `driver::drag_drop_effect` は wasm32 では外す（デスクトップの経路は読み取りに `std::thread::spawn` を
//!   使い、wasm32 では panic する）。同名の wasm32 版（`fandhe_platform_web::Applier` を受け取る）を置き、中身は移す前の DOM
//!   出力のまま（`document` のリスナーをマウントごとに持つ）。公開入口の購読とは別に持ち、同時に使わない（今の契約と同じ）
//! - 直す既存の不具合（#1635）: DOM 出力の画面は `release_features` に行が無く、マウントの破棄で `document` の
//!   5 本のリスナー・監視のタイマーと rAF・`ENTRIES` の行が残る。移す PR の中の別のコミットで、`on_mount_release` に登録した
//!   解放で外す
//! - `register_teardown()` は Android の再生成時の破棄だけを登録し、wasm32 では何もしないが、入口・effect の 1 文目で呼ぶ形はそろえる
//! - 守らない範囲（Web）: eframe も同じファイルを `dropped_files` へ読む（中身を 2 度読む分のメモリ）、`relatedTarget` と
//!   座標を正しく送らない古い WebKit のちらつき、フォルダの中身、送り側、複数タブ

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "ios")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "android", target_os = "ios"), deny(unsafe_code))]

#[cfg(target_os = "android")]
mod android;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub mod drop_session;
#[cfg(target_os = "ios")]
mod ios;
mod web;

#[cfg(target_os = "android")]
pub use android::{reset_sessions, set_screen_active};
// 契約（読み取りの検証・上限）の正本は fandhe-device に残し、利用者が直接依存しなくて済むよう再公開する。
pub use fandhe_device::drag_drop::{
    DropError, MAX_DROP_FILES, MAX_FILE_BYTES, PickedFile, read_dropped, read_dropped_from,
};

/// 画面の状態型に依存しない入口（iOS・Android・Web）。OS が積んだドロップの出来事を取り出す。
///
/// 受け取り側は [`drop_session::DropEvent`] を順に適用し、ファイルの読み取りは OS 実装が済ませた
/// [`drop_session::DroppedItem`] を使う。デスクトップ（macOS・Windows）は OS 実装が無く常に空。
/// ウィンドウへのドロップは `fandhe_runtime::HostView::file_drag` と [`read_dropped`] で受け取る。
/// iOS は取り付け、iOS・Android は受け付けの有効化を呼び出しごとに行うため、毎フレーム呼ぶこと
/// （有効期間は 500ms で、呼び出しが止まると受け付けを止める）。
/// iOS で取り付けに失敗したら [`DropSetupError`] を返す（呼び出し側が利用者へ見せる。取り付けは間隔を置いて再試行される）。
/// Web は `window` の capture 段で購読し、登録に失敗したら [`DropSetupError`] を返す（次の呼び出しで登録し直す。
/// crate doc の「Web（wasm32）」）。
/// 画面ドライバ（[`drag_drop_effect`]）と同時に使わない（出来事を取り合う）。
pub fn platform_drag_drop() -> Result<Vec<drop_session::DropEvent>, DropSetupError> {
    crate::driver::register_teardown();
    #[cfg(target_os = "ios")]
    {
        ios::mark_active();
        // 再試行待ちの間は ensure_installed が None を返すため、保持した失敗で装着成功まで Err を返し続ける。
        ios::ensure_installed();
        if ios::install_failed() {
            return Err(DropSetupError);
        }
        Ok(drop_session::take_events())
    }
    #[cfg(target_os = "android")]
    {
        android::mark_active();
        Ok(drop_session::take_events())
    }
    #[cfg(target_arch = "wasm32")]
    {
        web::poll()
    }
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    {
        Ok(Vec::new())
    }
}

/// [`platform_drag_drop`] の受け取り準備（iOS の `UIDropInteraction` 取り付け、Web のリスナーの登録）に失敗した。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropSetupError;

impl std::fmt::Display for DropSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ドロップの受け取りを準備できませんでした")
    }
}

impl std::error::Error for DropSetupError {}

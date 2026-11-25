//! ファイル選択（file-picker）と TSV 読み込み（tsv-parse）の機能 crate（REQ-21 / TASK-21.4、Issue #1354、手順は
//! `docs/operations/capability-crate-migration.md`）。OS 標準の「開く」ダイアログで 1 ファイルを選ばせ、内容を読み切って返す。
//! tsv-parse は同じ選択経路（`driver` の `PickHooks`・`bridge`）を使って TSV を読み込む画面の effect（`tsv_import_effect`）で、
//! 2 つの id が選択経路を共有するため 1 つの crate にまとめた（宣言の `id` は file-picker。対応表の `impl` は両方ともこの crate を指す）。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装（macOS・Windows は `desktop`、
//! iOS は `ios`、Android は `android`）を 1 つに集める。画面の状態型を参照してよいのは `driver` だけ。
//! 画面の状態型に依存しない入口は 2 つある。
//! 1 つは同期の [`platform_file_picker`]。全ターゲットで公開し、macOS・Windows はダイアログを開いて結果を返し、iOS・Android は `Unsupported` を返す。
//! もう 1 つは iOS・Android 向けの非同期の [`begin_file_pick`]（開始）・[`poll_file_pick`]（結果を 1 度だけ取得）・
//! [`discard_file_pick`]（取り出さない要求を捨てる）。
//! 非同期の入口は画面 effect と同じ slot を共有し、進行中は busy。公開側の未取得の結果は守り、画面側の届いた未取得の結果は公開入口の開始が捨てずに画面の受け取り待ちへ移す（画面はそのまま受け取る）。他の機能（写真選択・ドラッグ & ドロップ・ファイル関連付け・フォルダ監視）も
//! 使う部品（`PickedFile`・読み取り・受け取りの検証・Windows のダイアログ起動）は `fandhe-device::file_picker` に残り、この crate は
//! それを再公開して使う（`docs/operations/capability-crate-migration.md` §7）。
//!
//! 呼び出し元は最終成果物（`fandhe-gallery`）の画面レジストリ（`file_pick_effect`・`tsv_import_effect`）。
//! Android の JNI 受け口（`nativeOnFilePickerResult`）と iOS の FFI 受け口は、この crate 内の `bridge::deliver` へ結果を届ける。
//! この crate に `reset_pending_tracking` は無い。Web の実体は `web`（#1515 で `fandhe-web-dom` から移した）で、wasm32 の begin / poll / discard と
//! DOM 出力の 2 画面（`fandhe-web-dom` の `demo.rs` が wasm32 版の `driver::file_pick_effect`・`tsv_import_effect` を渡す）が使う。
//!
//! 守る範囲: 1 プロセス内での要求と結果の順序・嘘の成功の禁止（キャンセルと失敗を区別し、古い世代の結果は捨てる。ダイアログを使えない
//! 環境でダミー実装へ倒さない）・選んだファイルのパスと中身をログに出さないこと・サイズ上限（`MAX_FILE_BYTES`）。守らない範囲:
//! OS がコールバックしない（シーン破棄等）ときの OS 側の固着（固定タイムアウトは掛けない。公開入口の要求は
//! [`discard_file_pick`] で slot から回収できるが、画面 effect の要求は画面状態の破棄まで残る）、Activity 再生成をまたいだ保留中の要求の復元
//! （static の要求 id と slot が再生成後も残り、新しい Activity の画面 effect が結果を 1 度だけ拾う）。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "ios")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "android", target_os = "ios"), deny(unsafe_code))]

#[cfg(target_os = "android")]
mod android;
mod contract;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod desktop;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_arch = "wasm32")]
mod web;

pub use contract::*;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use desktop::RfdFilePicker;
pub use driver::begin_file_pick;
pub use driver::{discard_file_pick, platform_file_picker, poll_file_pick};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::FilePickerError;

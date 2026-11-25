//! ファイル選択ダイアログの契約（Phase 11、Issue #872）。
//!
//! `Clipboard`/`Tts` と同じ request/response の一発呼び出し型（1 回の `pick()` = 1 回のダイアログ）。[`FilePicker`] トレイトの
//! 同期契約はデスクトップ（macOS/Windows）専用。
//!
//! iOS/Android/Web は本トレイトを通らない。OS がコールバック型（ダイアログ提示 → 結果を非同期通知）であり、ワーカースレッド +
//! mailbox で同期化するとトレイト実装・mailbox・コア状態機械の 3 層管理が生まれ、再生成・プロセス死・遅延配送で継ぎ目がずれるため。
//! 代わりに `driver`（iOS/Android 橋渡し）と今の Web（`fandhe-web-dom`。移した後は下の「Web（wasm32）」）は、コアの画面状態機械 `fandhe_core::screens::file_pick`
//! （`take_request`/`finish_pick` + `generation` 照合）へ OS コールバックから直接書き戻す。OS 側の責務は
//! 「ダイアログ提示 → 結果を渡された要求 ID（橋渡し側がプロセス内で採番。`generation` との対応は橋渡し側が持つ）付きで 1 回だけ通知 →
//! 一時ファイルの後始末」のみとし、ネイティブ（iOS/Android）の読み取り・8 MiB 判定は `fandhe-device::file_picker` の
//! [`read_picked`]（iOS: サンドボックス tmp コピーのパス）・[`read_picked_from`]（Android: SAF の fd を `OwnedFd` で借用した `File`）に
//! 一本化する。Web はパスを持たない（DOM の `File` を読む）ため [`MAX_FILE_BYTES`] と 3 値の結果契約のみを共有する
//! （3 値・上限・読み取り失敗の扱いはトレイト経由・状態機械経由のどちらでも同一）。
//!
//! # 契約（各実装・呼び出し元が守る不変条件）
//!
//! - 1 回の [`FilePicker::pick`] 呼び出し = 1 回のダイアログ。ユーザーが閉じるまで確定しない。**固定タイムアウトを掛けない**
//! - 結果は 3 値: 選択 `Ok(Some(PickedFile))` / キャンセル `Ok(None)`（失敗ではない）/ 失敗 `Err`
//! - ファイルパスは返さない・表示しない・ログに出さない（モバイル/Web ではパス自体が無意味であり、返り値に含めると呼び出し元が
//!   うっかり表示してしまう）
//! - ダイアログを閉じた時点で内容を読み切る。サイズ上限は [`MAX_FILE_BYTES`]（5 OS 共通の唯一の定数）。超過は
//!   `Err(FilePickerError::InvalidInput)`
//! - 使えない環境（Linux 等）は `Err(FilePickerError::Unsupported)`。読み取り失敗は `Err(FilePickerError::Internal)`
//! - 進行中に再度呼ばれたら `Err(FilePickerError::Internal("file_picker busy"))`（二重にダイアログを開かない）
//!
//! macOS の `NSOpenPanel` はメインスレッド必須。呼び出し元（`driver` の effect ドライバ）は UI スレッド（= 描画ループのスレッド）から
//! **同期で**呼ぶ契約とし、別スレッドへ逃がさない（`camera_capture` のようなワーカースレッド + mailbox 方式を誤って適用しないこと）。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1515）の契約。移すまで wasm32 は `Unsupported`。
//! 隠した `<input type="file">` の結果は `change` の後に届くため [`FilePicker::pick`] の同期の戻り値では返せず、同期の
//! `platform_file_picker()` は wasm32 でも `Err`（固定の案内）のまま。iOS・Android と同じく begin / poll / discard を使う。
//!
//! - 入口: `begin_file_pick` / `poll_file_pick` / `discard_file_pick` に wasm32 分岐を足す（型は iOS・Android と同じ）
//! - begin: `fandhe_platform_web` の隠した input の土台（`fandhe-platform-web` の crate doc）で、持ち主を公開入口にして同期で開いてから
//!   要求 id を返す。`accept` は付けない（全種類）。公開入口の要求が途中 → `Err(Internal("file_picker busy"))`、開けない →
//!   `Err(Internal("file_picker present"))`。どちらも結果は届かない
//! - 結果（poll で 1 度だけ。上の 3 値と同じ）: 選択 → `File.name` を [`sanitize_picked_name`] に通し（通らない →
//!   `Err(Internal("file_picker name"))`）、土台の `read_file` で [`MAX_FILE_BYTES`] を確かめて読み切った `Ok(Some(PickedFile))`。
//!   上限超過 → `Err(InvalidInput("file_picker size"))`、読み取り失敗 → `Err(Internal("file_picker read"))`。キャンセル（`cancel`・
//!   ファイル 0 件の `change`）→ `Ok(None)`。結果を置いたら `fandhe_runtime::request_repaint()` で次フレームを起こす
//! - discard: 記録を捨て、土台の `close_input` で input と購読を外す。ブラウザの選択画面は閉じないが、確定を待たずに次の begin を
//!   通す（`cancel` を出さないブラウザでは確定が来ず、#1511 のように確定まで busy にすると戻れないため）
//! - 公開入口は自分だけの `RequestSlot` を持ち、画面（DOM 出力の `file_pick`・`tsv_import`。マウントごと）と共有しない（input は
//!   要求ごとに独立した要素で、片方の解放が他方を壊さないため。#1512〜#1514 の例外と同じ）。iOS・Android の slot の共有と
//!   受け取り待ちへの移し替えは wasm32 では使わない。バイト列は poll で渡すまでの間だけ記録に持つ
//! - tsv-parse の公開入口は足さない。利用者は `begin_file_pick` の結果を `fandhe_core::tsv::parse_tsv` へ渡す（ネイティブと同じ）
//! - DOM 出力の画面（`file_pick_effect`・`tsv_import_effect`）の挙動は移す前と同じ。どちらも土台を使い、画面の破棄で土台がそのマウントの
//!   input を閉じる
//! - 期限は張らない。`pagehide` でも閉じない。ファイル名・中身・例外の `message` はログへ出さない

use crate::error::FilePickerError;

pub use fandhe_device::file_picker::{
    MAX_FILE_BYTES, PickedFile, read_picked, read_picked_from, sanitize_picked_name,
};

/// ファイル選択ダイアログの契約（モジュール doc の「契約」節を参照。iOS/Android/Web の実装者が読む唯一の仕様）。
pub trait FilePicker: Send + Sync {
    /// OS 標準の「開く」ダイアログを 1 回開く。
    fn pick(&self) -> Result<Option<PickedFile>, FilePickerError>;
}

/// ダイアログを開けない環境（Linux 等）を表す実装。常に `Unsupported` を返し、成功を偽装しない。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedFilePicker;

impl FilePicker for UnsupportedFilePicker {
    fn pick(&self) -> Result<Option<PickedFile>, FilePickerError> {
        Err(FilePickerError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_picker_returns_unsupported_error() {
        let err = UnsupportedFilePicker.pick().unwrap_err();
        assert!(matches!(err, FilePickerError::Unsupported));
    }
}

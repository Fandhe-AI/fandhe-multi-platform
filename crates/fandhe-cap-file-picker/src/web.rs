//! file-picker（tsv-parse を含む）の Web 実装（`wasm32` 専用、#1515 で `fandhe-web-dom` の `file_picker.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。`<input type="file">` の生成・購読・解放は `fandhe_platform_web` の隠した input の
//! 土台（`open_file_input`・`close_input`・`read_file`）が持ち、本モジュールは「開く → 読む → 3 値で返す」だけを書く。
//! 呼び出し元は 2 つで、受け口を共有しない（input は要求ごとに独立した要素のため）。
//!
//! - 公開入口（`driver` の `begin_file_pick` / `poll_file_pick` / `discard_file_pick` の wasm32 分岐）: 持ち主は `InputOwner::Public`。
//!   自分だけの `RequestSlot`（[`public`]）に結果を置き、`request_repaint()` で次フレームを起こす
//! - DOM 出力の画面（`driver` の wasm32 版 `file_pick_effect`・`tsv_import_effect`。`fandhe-web-dom` の `demo.rs` が渡す）: 持ち主は
//!   `InputOwner::Mount`。画面の破棄では土台がそのマウントの input を閉じるため、本 crate は `on_mount_release` を登録しない
//!
//! ブラウザの制約: `click()` はボタンの click から続く同期区間で呼ぶ（土台の `open_file_input` が同期で開く）。`cancel` を出さない
//! ブラウザでは確定が来ないため、画面は `Picking` のまま残り（固定タイムアウトは掛けない）、公開入口は discard で抜ける。
//! ファイル名・中身・例外の `message` はログへ出さない（security.md A09）。

use fandhe_core::screens::file_pick::PickPhase;
use fandhe_platform_web::{Applier, InputOwner, OpenError, ReadError, open_file_input, read_file};
use web_sys::File;

use crate::driver::{PickHooks, to_message};
use crate::error::FilePickerError;
use crate::{MAX_FILE_BYTES, PickedFile, sanitize_picked_name};

/// 土台で入力を引く機能の id。
const ID: &str = "file-picker";
/// 画面で開けなかったときの案内（移す前の `fandhe-web-dom` と同じ文言）。
const UNAVAILABLE: &str = "このブラウザではファイル選択を使えません";
/// 画面で読めなかったときの案内（移す前と同じ文言）。
const READ_FAILED: &str = "ファイルを読み取れませんでした";

/// 結果の 3 値（選択・キャンセル `Ok(None)`・失敗）。
type Outcome = Result<Option<PickedFile>, FilePickerError>;

/// `owner` の入力を開き、確定したら読み切って `done` を 1 回呼ぶ。開けなければ `Err` で、`done` は呼ばない。
fn pick(owner: InputOwner, done: impl FnOnce(Outcome) + 'static) -> Result<(), OpenError> {
    open_file_input(ID, owner, None, None, move |file| {
        wasm_bindgen_futures::spawn_local(async move {
            done(match file {
                Some(file) => read(file).await.map(Some),
                None => Ok(None),
            });
        });
    })
}

/// 名前を [`sanitize_picked_name`] に通し、[`MAX_FILE_BYTES`] まで読み切る（上限は土台の `read_file` が 2 回確かめる）。
async fn read(file: File) -> Result<PickedFile, FilePickerError> {
    let name =
        sanitize_picked_name(&file.name()).ok_or(FilePickerError::Internal("file_picker name"))?;
    let bytes = read_file(&file, MAX_FILE_BYTES)
        .await
        .map_err(|e| match e {
            ReadError::TooLarge => FilePickerError::InvalidInput("file_picker size"),
            ReadError::Failed => FilePickerError::Internal("file_picker read"),
        })?;
    Ok(PickedFile { name, bytes })
}

/// DOM 出力の画面の effect の本体。要求があれば `Picking` へ進めて開き、確定を `hooks.finish` で反映する。
/// 要求が無ければ何もしない。
pub(crate) fn drive<S: 'static>(state: &S, applier: &Applier<S>, hooks: PickHooks<S>) {
    if (hooks.phase)(state) != PickPhase::Requested {
        return;
    }
    let generation = (hooks.generation)(state);
    applier.apply(hooks.mark_picking);
    let done_applier = applier.clone();
    let opened = pick(InputOwner::Mount(applier.mount_id()), move |result| {
        // 画面の文言は移す前と同じ（上限超過だけ上限値入り、他の失敗は読み取り失敗）。
        let result = result.map_err(|e| match e {
            FilePickerError::InvalidInput(_) => to_message(e),
            _ => READ_FAILED.to_string(),
        });
        done_applier.apply(move |s| (hooks.finish)(s, generation, result));
    });
    if opened.is_err() {
        applier.apply(move |s| (hooks.finish)(s, generation, Err(UNAVAILABLE.to_string())));
    }
}

/// 公開入口の記録。画面とは共有しない（`contract` の「Web（wasm32）」）。
mod public {
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    use super::Outcome;

    pub(super) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    pub(super) static ENTRY: PublicEntry = PublicEntry::new();
    /// 画面は slot を共有しないため、持ち主の印は常に空（`PublicEntry::begin` の引数を埋めるだけ）。
    pub(super) static NO_SCREEN: SlotOwner = SlotOwner::new();
}

/// `begin_file_pick` の wasm32 分岐。公開入口の要求が途中なら busy、開けなければ present の失敗（どちらも結果は届かない）。
pub(crate) fn begin() -> Result<u64, FilePickerError> {
    let id = public::ENTRY
        .begin(&public::SLOT, &public::NO_SCREEN)
        .ok_or(FilePickerError::Internal("file_picker busy"))?;
    let opened = pick(InputOwner::Public, move |result| {
        if public::ENTRY.owner().current() == id {
            public::SLOT.deliver(id, result);
        } else {
            // 捨てた要求（読み取り中に discard された）。バイト列を記録に残さない。
            public::SLOT.clear_if_pending(id);
        }
        // `#[fandhe::main]` の画面が poll し直すよう、次の描画を起こす。
        fandhe_runtime::request_repaint();
    });
    if opened.is_err() {
        public::ENTRY.abort(&public::SLOT, id);
        return Err(FilePickerError::Internal("file_picker present"));
    }
    Ok(id)
}

/// `poll_file_pick` の wasm32 分岐。取り出すと同時に記録から外す。
pub(crate) fn poll(request_id: u64) -> Option<Outcome> {
    public::ENTRY.poll(&public::SLOT, request_id, || {
        Err(FilePickerError::Internal("file_picker lost"))
    })
}

/// `discard_file_pick` の wasm32 分岐。記録を捨てて input と購読を外し、確定を待たずに次の begin を通す。
pub(crate) fn discard(request_id: u64) -> bool {
    if !public::ENTRY.discard(&public::SLOT, request_id) {
        return false;
    }
    fandhe_platform_web::close_input(ID, InputOwner::Public);
    public::SLOT.clear(request_id);
    true
}

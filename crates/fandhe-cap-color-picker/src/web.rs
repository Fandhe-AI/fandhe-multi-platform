//! color-picker の Web 実装（`wasm32` 専用、#1515 で `fandhe-web-dom` の `color_picker.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。`<input type="color">` の生成・購読・解放は `fandhe_platform_web` の隠した input の土台
//! （`open_color_input`・`close_input`）が持ち、本モジュールは「初期色で開く → `change` の値を [`color_from_input_value`] で検査」を書く。
//! 呼び出し元は 2 つで、受け口を共有しない（input は要求ごとに独立した要素のため）。
//!
//! - 公開入口（`driver` の `begin_color_pick` / `poll_color_pick` / `discard_color_pick` の wasm32 分岐）: 持ち主は `InputOwner::Public`。
//!   自分だけの `RequestSlot`（[`public`]）に結果を置き、`request_repaint()` で次フレームを起こす
//! - DOM 出力の画面（`driver` の wasm32 版 `color_picker_pick_effect`。`fandhe-web-dom` の `demo.rs` が渡す）: 持ち主は `InputOwner::Mount`。
//!   本モジュールは契約の形の結果を返すだけで、画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。input は土台が
//!   マウントの破棄で閉じる
//!
//! ブラウザの制約: `showPicker()`（無ければ `click()`）はボタンの click から続く同期区間で呼ぶ（土台が同期で開く）。閉じた通知が無いため
//! 色を変えずに閉じると確定せず、画面は「やめる」、公開入口は discard で抜ける（`Cancelled` は返さない）。期限は張らない。
//! 選んだ色と例外の `message` はログへ出さない（フィンガープリントに使えるため）。

use fandhe_device::eye_dropper::PickedColor;
use fandhe_platform_web::{InputOwner, OpenError, close_input, open_color_input};

use crate::contract::{INITIAL_RGB, color_from_input_value};
use crate::error::ColorPickerError;

/// 土台で入力を引く機能の id。
const ID: &str = "color-picker";

/// 結果（選んだ色・失敗。`Cancelled` は来ない）。
type Outcome = Result<PickedColor, ColorPickerError>;

/// `owner` の入力を初期色で開き、`change` の値を検査して `done` を 1 回呼ぶ。開けなければ `Err` で、`done` は呼ばない
/// （`type` が `color` にならない → `Unsupported`、作れない・`showPicker()` の例外 → `Internal(failed)`）。
fn open(
    owner: InputOwner,
    failed: &'static str,
    done: impl FnOnce(Outcome) + 'static,
) -> Result<(), ColorPickerError> {
    open_color_input(ID, owner, &format!("#{INITIAL_RGB:06x}"), move |value| {
        done(color_from_input_value(&value));
    })
    .map_err(|e| match e {
        OpenError::Unsupported => ColorPickerError::Unsupported,
        OpenError::Failed => ColorPickerError::Internal(failed),
    })
}

/// 画面の入力を開く。開けなかったときの識別子は移す前の `fandhe-web-dom` と同じ（画面の文言を変えない）。
pub(crate) fn pick_for_mount(
    mount_id: u64,
    done: impl FnOnce(Outcome) + 'static,
) -> Result<(), ColorPickerError> {
    open(InputOwner::Mount(mount_id), "color_picker open", done)
}

/// 画面の入力を閉じる（やめて `Idle` へ戻った要求の input を残さない。確定済みなら何も残っていない）。
pub(crate) fn close_for_mount(mount_id: u64) {
    close_input(ID, InputOwner::Mount(mount_id));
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

/// `begin_color_pick` の wasm32 分岐。公開入口の要求が途中なら busy、開けなければ `Unsupported` か present の失敗
/// （どれも結果は届かない）。
pub(crate) fn begin() -> Result<u64, ColorPickerError> {
    let id = public::ENTRY
        .begin(&public::SLOT, &public::NO_SCREEN)
        .ok_or(ColorPickerError::Internal("color_picker busy"))?;
    let opened = open(InputOwner::Public, "color_picker present", move |result| {
        // discard で捨てた要求の input は土台が閉じる。万一届いても、記録が空か別の id なので deliver が捨てる。
        public::SLOT.deliver(id, result);
        // `#[fandhe::main]` の画面が poll し直すよう、次の描画を起こす。
        fandhe_runtime::request_repaint();
    });
    if let Err(e) = opened {
        public::ENTRY.abort(&public::SLOT, id);
        return Err(e);
    }
    Ok(id)
}

/// `poll_color_pick` の wasm32 分岐。取り出すと同時に記録から外す。
pub(crate) fn poll(request_id: u64) -> Option<Outcome> {
    public::ENTRY.poll(&public::SLOT, request_id, || {
        Err(ColorPickerError::Internal("color_picker lost"))
    })
}

/// `discard_color_pick` の wasm32 分岐。記録を捨てて input と購読を外し、確定を待たずに次の begin を通す
/// （ブラウザの選択画面は閉じない）。
pub(crate) fn discard(request_id: u64) -> bool {
    if !public::ENTRY.discard(&public::SLOT, request_id) {
        return false;
    }
    close_input(ID, InputOwner::Public);
    public::SLOT.clear(request_id);
    true
}

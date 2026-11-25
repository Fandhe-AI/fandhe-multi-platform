//! photo-picker の Web 実装（`wasm32` 専用、#1515 で `fandhe-web-dom` の `file_picker.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。`<input type="file" accept="image/*">` の生成・購読・解放は `fandhe_platform_web` の
//! 隠した input の土台（`open_file_input`・`close_input`・`read_file`）が持ち、本モジュールは「開く → 読む → 1 段目の検査」と、
//! 画面だけが使う 2 段目（`createImageBitmap` での復号の確かめ）とマウントごとの `blob:` URL を書く。
//! 呼び出し元は 2 つで、受け口を共有しない（input は要求ごとに独立した要素のため）。
//!
//! - 公開入口（`driver` の `begin_photo_pick` / `poll_photo_pick` / `discard_photo_pick` の wasm32 分岐）: 持ち主は `InputOwner::Public`。
//!   自分だけの `RequestSlot`（[`public`]）に [`validate_photo`] 済みの写真を置き、`request_repaint()` で次フレームを起こす。
//!   iOS・Android の公開入口と同じく、復号できることは保証しない
//! - DOM 出力の画面（`driver` の wasm32 版 `photo_pick_effect`。`fandhe-web-dom` の `demo.rs` が渡す）: 持ち主は `InputOwner::Mount`。
//!   本モジュールは [`pick_for_mount`] で 2 段目まで通した [`Displayed`]（または画面の文言）を返すだけで、画面の状態型には依存しない
//!   （画面の状態遷移と `ShownPhoto` への写しは `driver` が持つ。`consumer-app-structure.md` §8.1）。input は土台がマウントの破棄で閉じ、
//!   本 crate は土台の外で持つ `blob:` URL だけを `on_mount_release` で解く（[`release_unshown`]）
//!
//! ブラウザの制約: `click()` はボタンの click から続く同期区間で呼ぶ（土台の `open_file_input` が同期で開く）。`cancel` を出さない
//! ブラウザでは確定が来ないため、画面は `Picking` のまま残り（固定タイムアウトは掛けない）、公開入口は discard で抜ける。
//! 画像のバイト列・ファイル名・例外の `message` はログへ出さない（security.md A09）。

use std::cell::RefCell;
use std::collections::HashMap;

use fandhe_platform_web::{
    InputOwner, OpenError, ReadError, is_live, on_mount_release, open_file_input, read_file,
};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, File, ImageBitmap, Url};

use crate::contract::{
    MAX_PHOTO_BYTES, PickedPhoto, dimensions_within_limits, image_dimensions, validate_photo,
};
use crate::error::PhotoPickerError;

/// 土台で入力を引く機能の id。
const ID: &str = "photo-picker";
/// 写真だけを選ばせる `accept`。
const ACCEPT: &str = "image/*";

// 画面の文言は移す前の `fandhe-web-dom` と同じ（対応表の確認記録が引く）。読む前の上限超過だけ、1 段目と同じ「画像」の文言にそろえた。
const UNAVAILABLE: &str = "このブラウザではファイル選択を使えません";
const READ_FAILED: &str = "ファイルを読み取れませんでした";
const UNREADABLE: &str = "画像として読み取れませんでした";
const UNDISPLAYABLE: &str = "画像を表示できませんでした";
const TOO_LARGE_DIMENSIONS: &str = "画像のサイズが大きすぎるため選べません";

/// 公開入口の結果（選択・キャンセル `Err(Cancelled)`・失敗。同期の `PhotoPicker::pick` と同じ形）。
type Outcome = Result<PickedPhoto, PhotoPickerError>;

/// `owner` の入力を開き、確定したら読み切って 1 段目を通し、`done` を 1 回呼ぶ。開けなければ `Err` で、`done` は呼ばない。
fn pick(owner: InputOwner, done: impl FnOnce(Outcome) + 'static) -> Result<(), OpenError> {
    open_file_input(ID, owner, Some(ACCEPT), None, move |file| {
        wasm_bindgen_futures::spawn_local(async move {
            done(match file {
                Some(file) => read(file).await,
                None => Err(PhotoPickerError::Cancelled("photo_picker")),
            });
        });
    })
}

/// [`MAX_PHOTO_BYTES`] まで読み切り（上限は土台の `read_file` が 2 回確かめる）、[`validate_photo`] を通す。
async fn read(file: File) -> Outcome {
    let bytes = read_file(&file, MAX_PHOTO_BYTES)
        .await
        .map_err(|e| match e {
            ReadError::TooLarge => PhotoPickerError::InvalidInput("photo_picker size"),
            ReadError::Failed => PhotoPickerError::Internal("photo_picker read"),
        })?;
    validate_photo(bytes).map_err(PhotoPickerError::from)
}

/// 1 段目までの失敗を画面の文言へ写す（上限超過は上限値入り）。
fn screen_message(e: PhotoPickerError) -> String {
    match e {
        PhotoPickerError::InvalidInput(_) => format!(
            "{} MiB を超える画像は選べません",
            MAX_PHOTO_BYTES / (1024 * 1024)
        ),
        PhotoPickerError::Internal("photo_picker read") => READ_FAILED.to_string(),
        _ => UNREADABLE.to_string(),
    }
}

thread_local! {
    /// 画面で表示中の `blob:` URL をマウントごとに 1 件持つ（複数マウントが互いの URL を解放しない）。
    static SHOWN_URL: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
}

/// `mount_id` の `blob:` URL を解く。マウントの破棄（`on_mount_release`）からも呼ばれる。
fn revoke(mount_id: u64) {
    if let Some(url) = SHOWN_URL.with(|m| m.borrow_mut().remove(&mount_id)) {
        let _ = Url::revoke_object_url(&url);
    }
}

/// 画面の 2 段目まで通った写真。`url` はマウントごとに 1 件持つ `blob:` URL で、`width`・`height` は復号で分かった寸法。
pub(crate) struct Displayed {
    pub(crate) url: String,
    pub(crate) photo: PickedPhoto,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// 画面の 2 段目: 寸法の上限を復号の前に確かめ、判定した形式の MIME（`file.type` は信用しない、A03）で作った Blob を
/// `createImageBitmap` で復号できたときだけ `blob:` URL を作る（失敗の経路で URL を作らない）。
async fn show(mount_id: u64, photo: PickedPhoto) -> Result<Displayed, String> {
    let undisplayable = |_| UNDISPLAYABLE.to_string();
    // 展開後の確保量はバイト数の上限では抑えられない（小さな巨大 PNG）ため、ヘッダーの寸法で先に断る。
    match image_dimensions(&photo) {
        Some((w, h)) if dimensions_within_limits(w, h) => {}
        Some(_) => return Err(TOO_LARGE_DIMENSIONS.to_string()),
        None => return Err(UNDISPLAYABLE.to_string()),
    }
    let opts = BlobPropertyBag::new();
    opts.set_type(photo.format.mime());
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(&photo.bytes[..]));
    let blob =
        Blob::new_with_buffer_source_sequence_and_options(&parts, &opts).map_err(undisplayable)?;
    let window = web_sys::window().ok_or_else(|| UNDISPLAYABLE.to_string())?;
    let promise = window
        .create_image_bitmap_with_blob(&blob)
        .map_err(undisplayable)?;
    let bitmap: ImageBitmap = JsFuture::from(promise)
        .await
        .map_err(undisplayable)?
        .dyn_into()
        .map_err(undisplayable)?;
    let (width, height) = (bitmap.width(), bitmap.height());
    bitmap.close();
    // 復号を待つ間にマウントが破棄されていたら URL を作らない（解く相手がいなくなる）。
    if !is_live(mount_id) {
        return Err(UNDISPLAYABLE.to_string());
    }
    let url = Url::create_object_url_with_blob(&blob).map_err(undisplayable)?;
    if let Some(old) = SHOWN_URL.with(|m| m.borrow_mut().insert(mount_id, url.clone())) {
        let _ = Url::revoke_object_url(&old);
    }
    Ok(Displayed {
        url,
        photo,
        width,
        height,
    })
}

/// マウントの破棄で `blob:` URL を解くよう登録し、画面が今表示していない URL（`shown` と違うもの。新しい要求・キャンセル・失敗・
/// 古い世代の完了で写真が消えたとき）を解く。`driver` の effect が毎回呼ぶ。
pub(crate) fn release_unshown(mount_id: u64, shown: &str) {
    on_mount_release(ID, revoke);
    if SHOWN_URL.with(|m| m.borrow().get(&mount_id).is_some_and(|u| u != shown)) {
        revoke(mount_id);
    }
}

/// 画面の入力を開き、確定したら 2 段目まで通して `done` を 1 回呼ぶ（選択 `Ok(Some)`・キャンセル `Ok(None)`・失敗は画面の文言）。
/// 開けなければ画面の文言の `Err` を返し、`done` は呼ばない。
pub(crate) fn pick_for_mount(
    mount_id: u64,
    done: impl FnOnce(Result<Option<Displayed>, String>) + 'static,
) -> Result<(), String> {
    pick(InputOwner::Mount(mount_id), move |outcome| {
        wasm_bindgen_futures::spawn_local(async move {
            done(match outcome {
                Ok(photo) => show(mount_id, photo).await.map(Some),
                Err(PhotoPickerError::Cancelled(_)) => Ok(None),
                Err(e) => Err(screen_message(e)),
            });
        });
    })
    .map_err(|_| UNAVAILABLE.to_string())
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

/// `begin_photo_pick` の wasm32 分岐。公開入口の要求が途中なら busy、開けなければ present の失敗（どちらも結果は届かない）。
pub(crate) fn begin() -> Result<u64, PhotoPickerError> {
    let id = public::ENTRY
        .begin(&public::SLOT, &public::NO_SCREEN)
        .ok_or(PhotoPickerError::Internal("photo_picker busy"))?;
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
        return Err(PhotoPickerError::Internal("photo_picker present"));
    }
    Ok(id)
}

/// `poll_photo_pick` の wasm32 分岐。取り出すと同時に記録から外す。
pub(crate) fn poll(request_id: u64) -> Option<Outcome> {
    public::ENTRY.poll(&public::SLOT, request_id, || {
        Err(PhotoPickerError::Internal("photo_picker lost"))
    })
}

/// `discard_photo_pick` の wasm32 分岐。記録を捨てて input と購読を外し、確定を待たずに次の begin を通す。
pub(crate) fn discard(request_id: u64) -> bool {
    if !public::ENTRY.discard(&public::SLOT, request_id) {
        return false;
    }
    fandhe_platform_web::close_input(ID, InputOwner::Public);
    public::SLOT.clear(request_id);
    true
}

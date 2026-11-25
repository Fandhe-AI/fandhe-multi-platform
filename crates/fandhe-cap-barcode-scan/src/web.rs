//! barcode-scan の Web 実装（`wasm32` 専用、#1515 で `fandhe-web-dom` の `barcode_scan.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。`<input type="file" accept="image/*">` の生成・購読・解放は `fandhe_platform_web` の
//! 隠した input の土台（`open_file_input`・`close_input`・`read_file`）が持ち、本モジュールは「開く → 読む → 検査 →
//! `createImageBitmap` → `BarcodeDetector.detect()`」だけを書く。写真選択の crate には依存しない。画面の状態型にも依存せず、
//! 結果は契約の [`Outcome`]（選択 `Ok(Some)`・キャンセル `Ok(None)`・失敗 `Err`）で返す（画面への写しは `driver`、§8.1）。
//! 呼び出し元は 2 つで、受け口を共有しない（input は要求ごとに独立した要素のため）。
//!
//! - 公開入口（`driver` の `begin_barcode_scan` / `poll_barcode_scan` / `discard_barcode_scan` の wasm32 分岐）: 持ち主は
//!   `InputOwner::Public`。自分だけの `RequestSlot`（[`public`]）に結果を置き、`request_repaint()` で次フレームを起こす
//! - DOM 出力の画面（`driver` の wasm32 版 `barcode_scan_effect`）: 持ち主は `InputOwner::Mount`（[`scan_for_mount`]）。
//!   input は土台がマウントの破棄で閉じ、走っている検出の結果は `Applier::apply` が `is_live` と世代照合で捨てる
//!
//! ブラウザの制約: `click()` はボタンの click から続く同期区間で呼ぶ（土台の `open_file_input` が同期で開く）。
//! `getSupportedFormats()` は `await` でユーザー操作起点が切れるため、選んだ後に確かめる。`cancel` を出さないブラウザでは
//! 確定が来ず、画面は処理中のまま残り（期限は掛けない）、公開入口は discard で抜ける。走っている `detect()` は取り消せない。
//! 読んだ中身・画像のバイト列・例外の `message` はログへ出さない（security.md A09）。

use fandhe_device::photo_picker::{MAX_PHOTO_BYTES, precheck_dimensions, validate_photo};
use fandhe_platform_web::{InputOwner, OpenError, ReadError, open_file_input, read_file};
use js_sys::{Array, Function, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, File, ImageBitmap};

use crate::contract::normalize_payloads;
use crate::error::BarcodeScanError;

/// 土台で入力を引く機能の id。
const ID: &str = "barcode-scan";
/// 画像だけを選ばせる `accept`。
const ACCEPT: &str = "image/*";
const UNSUPPORTED: BarcodeScanError = BarcodeScanError::Unsupported("barcode_scan");
const DECODE_FAILED: BarcodeScanError = BarcodeScanError::Internal("barcode_scan decode");
const DETECT_FAILED: BarcodeScanError = BarcodeScanError::Internal("barcode_scan detect");

/// 結果（選択・読み取り `Ok(Some)`、キャンセル `Ok(None)`、失敗 `Err`。`poll_barcode_scan` と同じ形）。
pub(crate) type Outcome = Result<Option<Vec<String>>, BarcodeScanError>;

/// `window.BarcodeDetector`（実在する関数のときだけ `Some`）。
fn detector_ctor() -> Option<Function> {
    Reflect::get(&js_sys::global(), &JsValue::from_str("BarcodeDetector"))
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok())
}

/// `BarcodeDetector` が関数として在るか（選択画面を開く前の判定。選ばせてから「非対応」と言わない）。
pub(crate) fn detector_available() -> bool {
    detector_ctor().is_some()
}

/// `BarcodeDetector.getSupportedFormats()` の件数。reject・配列でない場合は 0。
async fn supported_format_count(ctor: &Function) -> u32 {
    let Ok(f) = Reflect::get(ctor, &JsValue::from_str("getSupportedFormats"))
        .and_then(|v| v.dyn_into::<Function>())
    else {
        return 0;
    };
    let Ok(p) = f.call0(ctor).and_then(|v| v.dyn_into::<Promise>()) else {
        return 0;
    };
    match JsFuture::from(p).await {
        Ok(v) => v.dyn_into::<Array>().map(|a| a.length()).unwrap_or(0),
        Err(_) => 0,
    }
}

/// 構築済みの `ImageBitmap` を検出器へ渡して `rawValue` 一覧を得る（文字列にできない値は除く）。
async fn detect(ctor: &Function, bitmap: &ImageBitmap) -> Result<Vec<String>, BarcodeScanError> {
    let detector = Reflect::construct(ctor, &Array::new()).map_err(|_| DETECT_FAILED)?;
    let f: Function = Reflect::get(&detector, &JsValue::from_str("detect"))
        .and_then(|v| v.dyn_into())
        .map_err(|_| DETECT_FAILED)?;
    let promise: Promise = f
        .call1(&detector, bitmap)
        .and_then(|v| v.dyn_into())
        .map_err(|_| DETECT_FAILED)?;
    let found: Array = JsFuture::from(promise)
        .await
        .map_err(|_| DETECT_FAILED)?
        .dyn_into()
        .map_err(|_| DETECT_FAILED)?;
    Ok(normalize_payloads(found.iter().filter_map(|item| {
        Reflect::get(&item, &JsValue::from_str("rawValue"))
            .ok()
            .and_then(|v| v.as_string())
    })))
}

/// 選ばれた `File` を 8 MiB まで読み（上限は土台の `read_file` が 2 回確かめる）、`validate_photo` と辺・画素数の事前検査を通して
/// 読む。バイト列は Blob へ写した時点で手放し、`ImageBitmap` は検出の成否によらず `close()` する。
async fn scan(file: File) -> Result<Vec<String>, BarcodeScanError> {
    let bytes = read_file(&file, MAX_PHOTO_BYTES)
        .await
        .map_err(|e| match e {
            ReadError::TooLarge => BarcodeScanError::InvalidInput("photo_picker size"),
            ReadError::Failed => BarcodeScanError::Internal("barcode_scan read"),
        })?;
    let photo = validate_photo(bytes)?;
    precheck_dimensions(&photo)?;

    let ctor = detector_ctor().ok_or(UNSUPPORTED)?;
    if supported_format_count(&ctor).await == 0 {
        return Err(UNSUPPORTED);
    }

    // `file.type` は信用せず、判定した形式の MIME で Blob を作る（A03）。
    let opts = BlobPropertyBag::new();
    opts.set_type(photo.format.mime());
    let parts = Array::of1(&js_sys::Uint8Array::from(&photo.bytes[..]));
    let decode_failed = |_| DECODE_FAILED;
    let blob =
        Blob::new_with_buffer_source_sequence_and_options(&parts, &opts).map_err(decode_failed)?;
    drop(photo);
    let promise = web_sys::window()
        .ok_or(DECODE_FAILED)?
        .create_image_bitmap_with_blob(&blob)
        .map_err(decode_failed)?;
    let bitmap: ImageBitmap = JsFuture::from(promise)
        .await
        .map_err(decode_failed)?
        .dyn_into()
        .map_err(decode_failed)?;
    let result = detect(&ctor, &bitmap).await;
    bitmap.close();
    result
}

/// `owner` の入力を開き、確定したら読み取りまで通して `done` を 1 回呼ぶ。開けなければ `Err` で、`done` は呼ばない。
fn pick(owner: InputOwner, done: impl FnOnce(Outcome) + 'static) -> Result<(), OpenError> {
    open_file_input(ID, owner, Some(ACCEPT), None, move |file| {
        wasm_bindgen_futures::spawn_local(async move {
            done(match file {
                Some(file) => scan(file).await.map(Some),
                None => Ok(None),
            });
        });
    })
}

/// 画面の入力を開く（持ち主は `mount_id` のマウント）。`done` と戻り値は [`pick`] と同じ。
pub(crate) fn scan_for_mount(
    mount_id: u64,
    done: impl FnOnce(Outcome) + 'static,
) -> Result<(), OpenError> {
    pick(InputOwner::Mount(mount_id), done)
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

/// `begin_barcode_scan` の wasm32 分岐。`BarcodeDetector` が無ければ開かずに `Unsupported`、公開入口の要求が途中なら busy、
/// 開けなければ present の失敗（どれも結果は届かない）。
pub(crate) fn begin() -> Result<u64, BarcodeScanError> {
    if !detector_available() {
        return Err(UNSUPPORTED);
    }
    let id = public::ENTRY
        .begin(&public::SLOT, &public::NO_SCREEN)
        .ok_or(BarcodeScanError::Internal("barcode_scan busy"))?;
    let opened = pick(InputOwner::Public, move |result| {
        if public::ENTRY.owner().current() == id {
            public::SLOT.deliver(id, result);
        } else {
            // 捨てた要求（読み取り中に discard された）。読んだ中身を記録に残さない。
            public::SLOT.clear_if_pending(id);
        }
        // `#[fandhe::main]` の画面が poll し直すよう、次の描画を起こす。
        fandhe_runtime::request_repaint();
    });
    if opened.is_err() {
        public::ENTRY.abort(&public::SLOT, id);
        return Err(BarcodeScanError::Internal("barcode_scan present"));
    }
    Ok(id)
}

/// `poll_barcode_scan` の wasm32 分岐。取り出すと同時に記録から外す。
pub(crate) fn poll(request_id: u64) -> Option<Outcome> {
    public::ENTRY.poll(&public::SLOT, request_id, || {
        Err(BarcodeScanError::Internal("barcode_scan lost"))
    })
}

/// `discard_barcode_scan` の wasm32 分岐。記録を捨てて input と購読を外し、確定を待たずに次の begin を通す。
/// 走っている `detect()` は確定まで走り、結果は id の照合で捨てる。
pub(crate) fn discard(request_id: u64) -> bool {
    if !public::ENTRY.discard(&public::SLOT, request_id) {
        return false;
    }
    fandhe_platform_web::close_input(ID, InputOwner::Public);
    public::SLOT.clear(request_id);
    true
}

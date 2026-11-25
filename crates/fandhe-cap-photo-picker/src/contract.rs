//! 写真選択（既存の画像 1 枚の取り込み）の契約（Phase 11 の拡充ループ、対応表 `docs/device/capabilities/photo-picker.json`）。
//!
//! 扱う範囲は「画像を 1 枚選んで画面に表示する」ことだけ。複数選択・動画・EXIF・保存は扱わない。[`PhotoPicker`] トレイトの同期契約は
//! デスクトップ（macOS / Windows）専用で、iOS・Android は OS のピッカーがコールバック型のため trait を通らず、`driver` の pull 型
//! `bridge` で結果を受ける（`driver` のモジュール doc）。Web は今は `fandhe-web-dom` が受ける（移した後は下の「Web（wasm32）」）。
//!
//! 結果の型・検証・上限（[`PickedPhoto`]・[`validate_photo`]・[`MAX_PHOTO_BYTES`]）と 3 値（選択・キャンセル・失敗）・2 段検査・
//! 守る範囲と既知の制約の SSOT は `fandhe_device::photo_picker` のモジュール doc（文字認識・バーコード読み取り・Web も同じ部品を使う
//! ため `fandhe-device` に残した。`docs/operations/capability-crate-migration.md` §7）。この crate はそれを再公開して使う。
//!
//! # 契約（この trait の実装・呼び出し元が守る不変条件）
//!
//! - 1 回の [`PhotoPicker::pick`] = 1 回のダイアログ。ユーザーが閉じるまで確定しない。固定タイムアウトを掛けない
//! - 結果は選択 `Ok(PickedPhoto)`（[`validate_photo`] 済み。復号できることは保証しない）/ キャンセル `Err(Cancelled)`（失敗として見せない）/
//!   失敗 `Err`。非対応 OS は `Err(Unsupported)`、起動失敗・0 バイト・形式不明は `Err(Internal)`、上限超過は `Err(InvalidInput)`
//! - 進行中に再度呼ばれたら `Err(Internal("photo_picker busy"))`（二重にダイアログを開かない）
//! - macOS の `NSOpenPanel` はメインスレッド必須。呼び出し元は UI スレッドから同期で呼ぶ
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1515）の契約。移すまで wasm32 は `Unsupported`。
//! 選択画面は隠した `<input type="file" accept="image/*">` で開き、結果は `change` の後に届くため、[`PhotoPicker::pick`] の同期の
//! 戻り値では返せない。同期の `platform_photo_picker()` は wasm32 でも [`UnsupportedPhotoPicker`] のまま。
//!
//! - 入口: `begin_photo_pick` / `poll_photo_pick` / `discard_photo_pick` に wasm32 分岐を足す（iOS・Android と同じ型）。3 関数とも
//!   最初に `register_teardown()` を呼ぶ（今と同じ）
//! - begin: `fandhe_platform_web` の隠した input の土台（`fandhe-platform-web` の crate doc）で、持ち主を公開入口にして同期で開いてから
//!   要求 id を返す。公開入口の要求が途中 → `Err(Internal("photo_picker busy"))`、開けない → `Err(Internal("photo_picker present"))`。
//!   どちらも結果は届かない
//! - 結果（poll で 1 度だけ）: 選択 → 土台の `read_file` で [`MAX_PHOTO_BYTES`] を確かめて読み、[`validate_photo`] を通したものだけを
//!   `Ok(PickedPhoto)`。上限超過 → `Err(InvalidInput("photo_picker size"))`、読み取り失敗 → `Err(Internal)`、検証の失敗はその値。
//!   iOS・Android の公開入口と同じく、復号できることは保証しない（辺・画素数と復号の確かめは画面の 2 段目）。キャンセル（`cancel`・
//!   ファイル 0 件の `change`）→ `Err(Cancelled("photo_picker"))`。結果を置いたら `fandhe_runtime::request_repaint()` で次フレームを起こす
//! - discard: 記録を捨て、土台の `close_input` で input と購読を外す（`cancel` を出さないブラウザで要求が残り続けないため。ブラウザの
//!   選択画面は閉じない）。Promise の選択画面（#1511）と違い、確定を待たずに次の begin を通す
//! - 公開入口は自分だけの `RequestSlot` を持ち、画面（DOM 出力の `photo_pick`。マウントごと）と共有しない（input は要求ごとに独立した
//!   要素で、片方の解放が他方を壊さないため。#1512〜#1514 の例外と同じ）。バイト列は poll で渡すまでの間だけ記録に持つ
//! - DOM 出力の画面の挙動（2 段検査・`createImageBitmap` での復号の確かめ・マウントごとの blob URL）は移す前と同じ。blob URL は
//!   差し替え・画面の破棄（`on_mount_release`）の両方で `revokeObjectURL` し、`ImageBitmap` はどの経路でも `close()` する
//! - 期限は張らない。`pagehide` でも閉じない。画像のバイト列・ファイル名・例外の `message` はログへ出さない

use crate::error::PhotoPickerError;

pub use fandhe_device::file_picker::PickedFile;
pub use fandhe_device::photo_picker::{
    ImageFormat, MAX_PHOTO_BYTES, MAX_PHOTO_PIXELS, MAX_PHOTO_SIDE, PickedPhoto,
    dimensions_within_limits, image_dimensions, validate_photo,
};

/// 写真選択の契約（モジュール doc の「契約」節）。デスクトップ向けの同期 API。
pub trait PhotoPicker: Send + Sync {
    /// 画像選択 UI を 1 回開き、選ばれた 1 枚を [`validate_photo`] 済みで返す。キャンセルは `Err(Cancelled)`。
    fn pick(&self) -> Result<PickedPhoto, PhotoPickerError>;
}

/// 対象外 OS（Linux 等）・初期化失敗時のフォールバック。ダミーの成功実装へは倒さない。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedPhotoPicker;

impl PhotoPicker for UnsupportedPhotoPicker {
    fn pick(&self) -> Result<PickedPhoto, PhotoPickerError> {
        Err(PhotoPickerError::Unsupported("photo_picker"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_picker_is_not_a_fake_success() {
        let err = UnsupportedPhotoPicker.pick().unwrap_err();
        assert!(matches!(err, PhotoPickerError::Unsupported(_)));
    }
}

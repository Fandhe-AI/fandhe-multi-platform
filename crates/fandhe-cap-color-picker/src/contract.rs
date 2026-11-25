//! システムの色選択ダイアログの契約（Phase 11 の拡充ループ、親 #184、Issue #941）。
//!
//! 固定の初期色 [`INITIAL_RGB`] から OS 標準の色選択 UI で 1 色を選ばせ、sRGB の `#rrggbb` で返す。
//! 呼び出し元は本 crate の effect ドライバ（`driver.rs`。macOS・Windows・iOS）と、
//! Web 子（#943）の `fandhe-web-dom`（今。移した後は下の「Web（wasm32）」）。画面から色を拾う eye-dropper とは別機能。
//! 色の型は [`fandhe_device::eye_dropper::PickedColor`] を使い、エラー識別子だけ `color_picker` へ付け替える。
//!
//! # 結果の区別（嘘の成功を作らない）
//!
//! | 種別 | macOS | Windows | iOS |
//! | --- | --- | --- | --- |
//! | `Ok(PickedColor)` | 閉じるまでに色の変化通知が 1 回以上 | `ChooseColorW` が非 0 | 閉じるまでに選択通知が 1 回以上 |
//! | `Cancelled("color_picker")` | 変化通知 0 回のまま閉じた | 戻り値 0 かつ拡張エラー 0 | 選択通知 0 回のまま閉じた |
//! | `Internal(..)` | `NSApp` 無し・sRGB 変換失敗・NaN | owner 窓無し・拡張エラー非 0・`rgbResult` の最上位バイトが非 0 | 提示先無し・変換失敗・遷移中や自分のピッカーが出ている間（busy）・提示先のシーンの切断 |
//!
//! `Unsupported("color_picker")` は Android・Linux など実装の無い OS が返す。権限は要らないので
//! `PermissionDenied` は返さない（該当なし）。「選んだ」は OS の通知・戻り値だけで決め、
//! 初期色との比較では推測しない。Web の「やめる」は OS の結果ではなく画面側の操作。
//!
//! # OS を正にする
//!
//! 期限・タイマーを持たない。確定は OS の閉じた通知と戻り値だけで決める（iOS は提示先のシーンの切断の通知でも
//! 失敗として確定する）。初期色はプログラムで
//! 入れてから購読する（初期設定による通知を「選んだ」と取り違えない）。
//!
//! # 守る範囲・守らない範囲
//!
//! 守る: 1 プロセス内の要求と完了の順序、取り消し・不正値・失敗を成功に見せないこと、購読の解放。
//! 守らない: macOS で非アクティブ中の表示（`hidesOnDeactivate`）、閉じた通知が届かない場合の復旧、
//! Web で色を変えずに閉じた場合と初期色と同じ色を選んだ場合の区別、sRGB 外の色、ブラウザごとの差、
//! 複数タブ・複数プロセス・複数窓。Windows の `ChooseColorW` はモーダルで、表示中は egui の描画が止まる。
//!
//! # 情報非保持
//!
//! 選んだ色（フィンガープリントに使える）、HRESULT・拡張エラーの値はログ・エラーに出さず永続化しない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1515）の契約。移すまで wasm32 は `Unsupported`。
//! `<input type="color">` の結果は `change` の後に届くため [`ColorPicker`] の同期の戻り値では返せず、同期の
//! `platform_color_picker()` は wasm32 でも `Unsupported` のまま。macOS・iOS と同じく begin / poll を使い、discard を新しく足す。
//!
//! - 入口: `begin_color_pick` / `poll_color_pick` に wasm32 分岐を足し、新しい `discard_color_pick(id) -> bool` を全ターゲットに足す。
//!   wasm32 以外の discard は `false` で何もしない（macOS・iOS の今の動きを変えない）
//! - begin: `fandhe_platform_web` の隠した input の土台（`fandhe-platform-web` の crate doc）で、持ち主を公開入口にして、初期値
//!   （[`INITIAL_RGB`] を `#rrggbb` にしたもの）を入れてから購読した `<input type="color">` を開いて要求 id を返す（`showPicker()` が有ればそれ、
//!   無ければ `click()`）。`type` を読み戻して `color` でない → `Err(Unsupported)`、公開入口の要求が途中 →
//!   `Err(Internal("color_picker busy"))`、作れない・`showPicker()` の例外 → `Err(Internal("color_picker present"))`。どれも結果は届かない
//! - 結果（poll で 1 度だけ）: `change` の `value` を [`color_from_input_value`] に通した `Ok(PickedColor)`。通らない →
//!   `Err(Internal("color_picker hex"))`。結果を置いたら `fandhe_runtime::request_repaint()` で次フレームを起こす
//! - `Cancelled` は返さない: `<input type="color">` は閉じた通知を出さず、色を変えずに閉じても `change` が来ない（上の「守らない」の
//!   区別できない場合）。そのため要求は確定しないまま残り、呼び出し側が「やめる」の操作で `discard_color_pick` を呼ぶ。discard は
//!   記録を捨て、土台の `close_input` で input と購読を外し、確定を待たずに次の begin を通す（ブラウザの選択画面は閉じない）
//! - 公開入口は自分だけの `RequestSlot` を持ち、画面（DOM 出力の `color_picker_pick`。マウントごと）と共有しない（#1512〜#1514 の
//!   例外と同じ）
//! - DOM 出力の画面の挙動（画面の「やめる」・世代の古い input の解放）は移す前と同じ。画面の破棄で土台がそのマウントの input を閉じる
//! - 期限は張らない。`pagehide` でも閉じない。選んだ色・例外の `message` はログへ出さない

use crate::error::ColorPickerError;
use fandhe_device::eye_dropper::{PickedColor, color_from_rgb, color_from_srgb_hex};

/// ダイアログに入れる固定の初期色（0xRRGGBB）。
pub const INITIAL_RGB: u32 = 0x33_66cc;

/// eye-dropper 側（`fandhe-device` の `PickColorError`）の失敗を、`color_picker` 自身の失敗の種類と識別子へ写す。
fn rgb_err(e: fandhe_device::eye_dropper::PickColorError) -> ColorPickerError {
    use fandhe_device::eye_dropper::PickColorError;
    match e {
        PickColorError::Unsupported(_) => ColorPickerError::Unsupported,
        PickColorError::Cancelled(_) => ColorPickerError::Cancelled,
        PickColorError::Internal(_) => ColorPickerError::Internal("color_picker rgb"),
    }
}

/// Apple（macOS・iOS 共用）の `.m` 側の結果コード → 結果の写像（SSOT）。0 = 選択（`rgb` を検査）、
/// 1 = 選ばずに閉じた、2 = sRGB 変換の失敗・NaN、3 = 提示できなかった、4 = busy（iOS のみ）、
/// 5 = 提示先のシーンが切断された（iOS のみ。完了通知を失った要求を失敗で確定する）。未知は `Internal`。
pub fn result_from_apple_code(code: i32, rgb: i32) -> Result<PickedColor, ColorPickerError> {
    match code {
        0 => color_from_rgb(i64::from(rgb)).map_err(rgb_err),
        1 => Err(ColorPickerError::Cancelled),
        2 => Err(ColorPickerError::Internal("color_picker convert")),
        3 => Err(ColorPickerError::Internal("color_picker present")),
        4 => Err(ColorPickerError::Internal("color_picker busy")),
        5 => Err(ColorPickerError::Internal(
            "color_picker scene disconnected",
        )),
        _ => Err(ColorPickerError::Internal("color_picker outcome")),
    }
}

/// 0xRRGGBB → `COLORREF`（`0x00bbggrr`）。最上位バイトは 0 になる。
pub fn colorref_from_rgb(rgb: u32) -> u32 {
    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
}

/// `ChooseColorW` の結果の写像。`ok == false` のとき `rgb_result` は未定義なので読まない。
/// 拡張エラー 0 は取り消し、非 0 は失敗。`COLORREF` の最上位バイトが非 0 なら成功にしない。
pub fn result_from_choose_color(
    ok: bool,
    ext_error: u32,
    rgb_result: u32,
) -> Result<PickedColor, ColorPickerError> {
    if !ok {
        return if ext_error == 0 {
            Err(ColorPickerError::Cancelled)
        } else {
            Err(ColorPickerError::Internal("color_picker dialog"))
        };
    }
    if rgb_result >> 24 != 0 {
        return Err(ColorPickerError::Internal("color_picker rgb"));
    }
    color_from_rgb(i64::from(colorref_from_rgb(rgb_result))).map_err(rgb_err)
}

/// Web の `<input type="color">` の `value` を契約へ写す（`#` + 16 進 6 桁のみ、trim しない）。
pub fn color_from_input_value(s: &str) -> Result<PickedColor, ColorPickerError> {
    color_from_srgb_hex(s).map_err(|_| ColorPickerError::Internal("color_picker hex"))
}

/// 色選択ダイアログの契約。同期モーダルな OS（Windows）が実装する。コールバック型 OS
/// （macOS・iOS）は本 crate の `driver.rs` の pull 型 bridge を使いこのトレイトを通らない。
pub trait ColorPicker: Send + Sync {
    /// ダイアログを 1 回開き、選ばれた色を返す。取り消しは `Err(Cancelled)`。
    fn pick(&self) -> Result<PickedColor, ColorPickerError>;
}

/// 実装の無い OS 用。ダミーの成功実装へは倒さない。
pub struct UnsupportedColorPicker;

impl ColorPicker for UnsupportedColorPicker {
    fn pick(&self) -> Result<PickedColor, ColorPickerError> {
        Err(ColorPickerError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_code_table() {
        assert_eq!(
            result_from_apple_code(0, 0x12_3456).unwrap().hex(),
            "#123456"
        );
        for rgb in [-1, 0x100_0000] {
            assert!(matches!(
                result_from_apple_code(0, rgb),
                Err(ColorPickerError::Internal("color_picker rgb"))
            ));
        }
        assert!(matches!(
            result_from_apple_code(1, 0),
            Err(ColorPickerError::Cancelled)
        ));
        assert!(matches!(
            result_from_apple_code(2, 0),
            Err(ColorPickerError::Internal("color_picker convert"))
        ));
        assert!(matches!(
            result_from_apple_code(3, 0),
            Err(ColorPickerError::Internal("color_picker present"))
        ));
        assert_eq!(
            result_from_apple_code(4, 0),
            Err(ColorPickerError::Internal("color_picker busy"))
        );
        assert_eq!(
            result_from_apple_code(5, 0),
            Err(ColorPickerError::Internal(
                "color_picker scene disconnected"
            ))
        );
        for code in [-1, 6, 99] {
            assert!(matches!(
                result_from_apple_code(code, 0x12_3456),
                Err(ColorPickerError::Internal("color_picker outcome"))
            ));
        }
    }

    #[test]
    fn colorref_swaps_channels() {
        assert_eq!(colorref_from_rgb(0x12_3456), 0x0056_3412);
        assert_eq!(colorref_from_rgb(colorref_from_rgb(0xAB_CDEF)), 0xAB_CDEF);
    }

    #[test]
    fn choose_color_table() {
        assert_eq!(
            result_from_choose_color(true, 0, 0x0056_3412)
                .unwrap()
                .hex(),
            "#123456"
        );
        assert!(matches!(
            result_from_choose_color(true, 0, 0x0156_3412),
            Err(ColorPickerError::Internal("color_picker rgb"))
        ));
        // 取り消し時の rgbResult は未定義。何が入っていても成功にならない。
        for junk in [0, 0x0056_3412, u32::MAX] {
            assert!(matches!(
                result_from_choose_color(false, 0, junk),
                Err(ColorPickerError::Cancelled)
            ));
        }
        assert!(matches!(
            result_from_choose_color(false, 0x1234, 0x0056_3412),
            Err(ColorPickerError::Internal("color_picker dialog"))
        ));
    }

    #[test]
    fn input_value_rejects_invalid() {
        assert_eq!(color_from_input_value("#AABBCC").unwrap().hex(), "#aabbcc");
        for s in ["", "#abc", "aabbcc", " #aabbcc", "#gggggg"] {
            assert!(matches!(
                color_from_input_value(s),
                Err(ColorPickerError::Internal("color_picker hex"))
            ));
        }
    }

    #[test]
    fn unsupported_never_succeeds() {
        assert!(matches!(
            UnsupportedColorPicker.pick(),
            Err(ColorPickerError::Unsupported)
        ));
    }
}

//! 型サンプル「システムの色選択ダイアログ」の Web 経路（Issue #943、親 #184）。
//!
//! `fandhe_core::screens::color_picker_pick`（端末依存ゼロ）を [`super::mount::mount_with_effect`] の
//! effect として観測し、`<input type="color">` を開いて `change` の値を `finish_pick` へ書き戻す。
//! 呼び出し元は `demo.rs` の `mount_color_picker_screen`。契約（初期色・`#rrggbb` の検査）は
//! `fandhe-cap-color-picker` が SSOT で、macOS / Windows / iOS 実装と共用する。
//! `fandhe-device` の `ColorPicker` トレイトは経由しない（Web は本クレートの担当）。
//!
//! # ブラウザ側の制約
//!
//! - 開くのはユーザー操作の中で行う。effect の同期区間で `showPicker()`（無ければ `click()`）を呼び、
//!   その前に await を挟まない
//! - `type = "color"` の読み戻しが `color` でなければ非対応（`Unsupported`）。対応状況を前もって
//!   問い合わせず、ブラウザの結果で判定する
//! - `showPicker()` は描画されていない要素で例外になりうるため、`hidden` / `display:none` を使わず
//!   透明・1px で描画対象のまま置く。`alpha` / `colorspace` は付けない（`value` が `#rrggbb` 以外になりうる）
//!
//! # 結果の写像
//!
//! - `change`: `value` を `color_from_input_value` で検査（trim しない）。不正は `Failed`
//! - 初期色を入れてから購読する（初期設定を「選んだ」と取り違えない）。初期色との比較で推測しない
//! - `showPicker()` の例外は `Failed`。例外の `message` は読まない
//! - `<input type="color">` には取り消しの通知が無い（`cancel` は file 型のみ）ので `Cancelled` は返さない。
//!   利用者は画面の「やめる」（`abandon_pick`）で抜ける
//!
//! # ライフサイクル
//!
//! `<input>` は `fandhe_platform_web` の隠した input の土台（`open_color_input`）が要求ごとに作る。確定・
//! やめて `Idle` へ戻った検知（`close_input`）・マウント破棄・生成後の失敗のいずれでも、リスナーを外して `<input>` を除く。
//! `pagehide`（bfcache 退避）では保留を維持する。結果は `change` が正で、復帰後も「やめる」で抜けられる。
//! 期限・タイマーは持たない。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 非対応・不正値・失敗を成功に見せないこと、世代照合、`<input>` とリスナーの解放、
//! 選んだ色と例外の `message` をログ・永続化に出さないこと。
//! 守らない: 色を変えずに閉じた場合（`change` が来ず `Picking` のまま。「やめる」で抜ける）と
//! 初期色と同じ色を選んだ場合の区別、ブラウザごとの UI・`change` の時機の差、複数タブ・複数マウント。

use fandhe_cap_color_picker::{color_from_input_value, ColorPickerError};
use fandhe_core::screens::color_picker_pick::ColorPickerOutcome;
use fandhe_device::eye_dropper::PickedColor;

/// `Result<PickedColor, ColorPickerError>` を画面用の結果へ畳む。`fandhe-cap-color-picker` の `driver.rs` の同名処理と同じ写像
/// （重複を許容する）。権限拒否が来ても成功にしない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn outcome_from_result(
    result: Result<PickedColor, ColorPickerError>,
) -> ColorPickerOutcome {
    match result {
        Ok(c) => ColorPickerOutcome::Picked(c.rgb()),
        Err(ColorPickerError::Cancelled) => ColorPickerOutcome::Cancelled,
        Err(ColorPickerError::Unsupported) => ColorPickerOutcome::Unsupported,
        Err(e) => ColorPickerOutcome::Failed(e.to_string()),
    }
}

/// `change` 時の `input.value` から結果を作る。取れない・形式不正は `Failed`（嘘の成功にしない）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn outcome_from_value(value: Option<&str>) -> ColorPickerOutcome {
    let result = match value {
        Some(v) => color_from_input_value(v),
        None => Err(ColorPickerError::Internal("color_picker hex")),
    };
    outcome_from_result(result)
}

#[cfg(target_arch = "wasm32")]
mod web {
    use fandhe_cap_color_picker::{ColorPickerError, INITIAL_RGB};
    use fandhe_core::screens::color_picker_pick::{
        finish_pick, mark_picking, take_request, ColorPickerOutcome, ColorPickerState, PickPhase,
    };
    use fandhe_platform_web::{close_input, open_color_input, InputOwner, OpenError};

    use super::{outcome_from_result, outcome_from_value};
    use crate::mount::Applier;

    /// 土台で入力を引く機能の id。
    const ID: &str = "color-picker";

    /// `mount_with_effect` へ渡す effect。要求 1 件ごとに 1 回だけ色選択を開く。
    /// `<input>` の生成・購読・解放（確定・マウント破棄）は `fandhe_platform_web` の隠した input の土台が持つ。
    pub fn color_picker_pick_effect(state: &ColorPickerState, applier: &Applier<ColorPickerState>) {
        let owner = InputOwner::Mount(applier.mount_id());
        // やめて `Idle` へ戻った要求の `<input>` は残さない（確定済みなら何も残っていない）。
        if state.phase == PickPhase::Idle {
            close_input(ID, owner);
        }
        let Some(generation) = take_request(state) else {
            return;
        };
        applier.apply(mark_picking);

        // クリックからの同期チェーンで開く（この前に await を挟まない）。
        let done_applier = applier.clone();
        let opened = open_color_input(ID, owner, &format!("#{INITIAL_RGB:06x}"), move |value| {
            let outcome = outcome_from_value(Some(&value));
            done_applier.apply(move |s| finish_pick(s, generation, outcome));
        });
        let outcome = match opened {
            Ok(()) => return,
            Err(OpenError::Unsupported) => ColorPickerOutcome::Unsupported,
            Err(OpenError::Failed) => {
                outcome_from_result(Err(ColorPickerError::Internal("color_picker open")))
            }
        };
        applier.apply(move |s| finish_pick(s, generation, outcome));
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::color_picker_pick_effect;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uppercase_hex_is_picked() {
        assert_eq!(
            outcome_from_value(Some("#AABBCC")),
            ColorPickerOutcome::Picked(0xaabbcc)
        );
    }

    #[test]
    fn invalid_value_never_picked() {
        for v in [
            None,
            Some(""),
            Some("#abc"),
            Some(" #aabbcc"),
            Some("#aabbcc "),
            Some("aabbcc"),
        ] {
            assert!(
                matches!(outcome_from_value(v), ColorPickerOutcome::Failed(_)),
                "{v:?}"
            );
        }
    }

    #[test]
    fn result_mapping_covers_all_branches() {
        assert_eq!(
            outcome_from_result(Err(ColorPickerError::Cancelled)),
            ColorPickerOutcome::Cancelled
        );
        assert_eq!(
            outcome_from_result(Err(ColorPickerError::Unsupported)),
            ColorPickerOutcome::Unsupported
        );
        for e in [
            ColorPickerError::PermissionDenied,
            ColorPickerError::Internal("x"),
        ] {
            assert!(matches!(
                outcome_from_result(Err(e)),
                ColorPickerOutcome::Failed(_)
            ));
        }
    }
}

//! gamepad の Web 経路（Issue #936、親 #932。#1490 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebGamepad`]: `driver::platform_gamepad()` の wasm32 分岐が返し、Gamepad API（`navigator.getGamepads()`、
//!   pull 型）を呼ばれるたびに読む。`#[fandhe::main]`（egui の canvas）のアプリと、`driver` の wasm32 版の画面 effect
//!   （DOM 出力）の両方が使う
//! - 画面側 [`start_raf_loop`]: DOM 出力の画面 effect が `requestAnimationFrame` の自己再スケジュールでポーリングする
//!
//! # ポーリング方式（独自タイマーを作らない理由）
//!
//! Gamepad API は継続 push 型のイベントを持たず、毎フレーム `navigator.getGamepads()` を読み直す pull 型が標準的な使い方
//! （MDN Gamepad API ガイド）。ブラウザの `requestAnimationFrame` を自己再スケジュールしてポーリングし、`setInterval` 等の
//! 独自タイマー機構は作らない。`gamepaddisconnected` は購読しない（毎フレーム pull しているため、切断は次フレームの
//! `getGamepads()` が返す null / `connected === false` で検知できる。古い値を張り付かせない）。`pagehide`/`pageshow` の購読も
//! 不要（`requestAnimationFrame` はページが非表示・bfcache 中は発火せず、表示復帰で自動的に再開する）。
//!
//! # 軸の向き（符号反転しない）
//!
//! 契約（画面座標系・y 下が正）に対し、Web Gamepad API の `axes` は既に y 下が正で返る（Windows/`XInput` の y 上が正とは逆）。
//! そのため他 OS 実装と異なり**符号反転しない**（[`snapshot_from_pads`] のテストで固定する）。
//!
//! # 非標準配置・非対応
//!
//! `mapping !== "standard"` の接続は `GamepadError::Unsupported("gamepad mapping")`（コントローラの差し替えで解消しうる）、
//! `window` が無い・非 secure context・API 不在・呼び出しの失敗は `GamepadError::Unsupported("gamepad")`（永続的な非対応）。
//! 2 つはペイロードで区別できる。`axes`/`buttons` の要素数が足りないときは `Internal`（欠けた要素を 0 で埋めない）。
//! デバイス名（`id`）は読まない（security.md A09、フィンガープリント素材を取り込まない）。

use crate::contract::{
    BUTTON_A, BUTTON_B, BUTTON_DPAD_DOWN, BUTTON_DPAD_LEFT, BUTTON_DPAD_RIGHT, BUTTON_DPAD_UP,
    BUTTON_LEFT_SHOULDER, BUTTON_LEFT_STICK, BUTTON_MENU, BUTTON_RIGHT_SHOULDER,
    BUTTON_RIGHT_STICK, BUTTON_VIEW, BUTTON_X, BUTTON_Y, GamepadSnapshot, normalize_axis,
    normalize_trigger,
};
use crate::error::GamepadError;

/// 永続的な非対応（API 不在・非 secure context。差し替えで解消しない）を表す
/// [`GamepadError::Unsupported`] のペイロード（`UnsupportedGamepad` と同じ `"gamepad"`）。
pub(crate) const UNSUPPORTED_PLATFORM: &str = "gamepad";
/// 非標準配置（`mapping !== "standard"`。コントローラの差し替えで解消しうる）を表す
/// [`GamepadError::Unsupported`] のペイロード。[`UNSUPPORTED_PLATFORM`] と区別する。
pub(crate) const UNSUPPORTED_MAPPING: &str = "gamepad mapping";

/// `getGamepads()` が返す 1 要素ぶんの生値。JS 側の `Gamepad` オブジェクトから
/// 必要なフィールドだけを剥がした型（`id`〈デバイス名〉は読まない。
/// security.md A09、フィンガープリント素材をログ・保存・送信しない方針と同じ
/// 理由で、そもそも取り込まない）。
pub(crate) struct RawPad {
    pub connected: bool,
    /// `mapping === "standard"` か。
    pub standard: bool,
    pub axes: Vec<f64>,
    /// `(pressed, value)` の組。
    pub buttons: Vec<(bool, f64)>,
}

/// `getGamepads()` の配列（null 混在）から、先頭の「`Some` かつ `connected`」の
/// 1 台だけを見て [`Gamepad::read`](crate::Gamepad::read) の 3 分岐へ写す。
///
/// - 該当する台が無い: `Ok(None)`（全 0 スナップショットを「未接続」の代用にしない）
/// - `!standard`: `Err(GamepadError::Unsupported(UNSUPPORTED_MAPPING))`
/// - `standard` だが `axes`/`buttons` の要素数が足りない: `Err(GamepadError::Internal(
///   "gamepad read"))`（欠けた要素を 0 で埋めない。添字アクセスは長さ検査の後のみ）
pub(crate) fn snapshot_from_pads(
    pads: &[Option<RawPad>],
) -> Result<Option<GamepadSnapshot>, GamepadError> {
    let Some(pad) = pads.iter().flatten().find(|pad| pad.connected) else {
        return Ok(None);
    };
    if !pad.standard {
        return Err(GamepadError::Unsupported(UNSUPPORTED_MAPPING));
    }
    if pad.axes.len() < 4 || pad.buttons.len() < 16 {
        return Err(GamepadError::Internal("gamepad read"));
    }

    let axis = |i: usize| normalize_axis(pad.axes[i] as f32);
    let left_stick = (axis(0), axis(1));
    let right_stick = (axis(2), axis(3));
    let left_trigger = normalize_trigger(pad.buttons[6].1 as f32);
    let right_trigger = normalize_trigger(pad.buttons[7].1 as f32);

    // 標準配置ボタン index → 本クレート共通の `BUTTON_*` ビット対応
    // （W3C Gamepad API の standard mapping。index 16 以降〈ホーム等〉は無視する。
    // モジュール関数として切り出さず、この関数専用のローカル `match` に留める
    // （呼び出し元が本関数のみのため、dead_code 検査対象を増やさない、ponytail）。
    let mut buttons = 0u16;
    for (index, (pressed, _)) in pad.buttons.iter().enumerate() {
        if !pressed {
            continue;
        }
        let bit = match index {
            0 => BUTTON_A,
            1 => BUTTON_B,
            2 => BUTTON_X,
            3 => BUTTON_Y,
            4 => BUTTON_LEFT_SHOULDER,
            5 => BUTTON_RIGHT_SHOULDER,
            8 => BUTTON_VIEW,
            9 => BUTTON_MENU,
            10 => BUTTON_LEFT_STICK,
            11 => BUTTON_RIGHT_STICK,
            12 => BUTTON_DPAD_UP,
            13 => BUTTON_DPAD_DOWN,
            14 => BUTTON_DPAD_LEFT,
            15 => BUTTON_DPAD_RIGHT,
            _ => continue,
        };
        buttons |= bit;
    }

    Ok(Some(GamepadSnapshot {
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        buttons,
    }))
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebGamepad, start_raf_loop};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::rc::Rc;

    use js_sys::Reflect;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::{RawPad, UNSUPPORTED_PLATFORM, snapshot_from_pads};
    use crate::contract::{Gamepad, GamepadSnapshot};
    use crate::error::GamepadError;

    /// rAF 自己再スケジュール用クロージャの保持型。
    type FrameClosureHolder = Rc<RefCell<Option<Closure<dyn FnMut(f64)>>>>;

    /// `target[name]` が呼び出し可能な関数として実在するかを確認する
    /// （`share.rs::has_function` と同じ理由。`Navigator::get_gamepads` は
    /// web-sys の型上は常に呼び出せるように見えるが、非対応ブラウザでは実際には
    /// `undefined` になる。型に現れない JS 側の実態を境界で検証する、
    /// security.md A03）。
    fn has_function(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name))
            .map(|value| value.is_function())
            .unwrap_or(false)
    }

    /// `navigator.getGamepads()` を読み、`Vec<Option<RawPad>>` へ剥がす。
    /// 非 secure context・API 不在・呼び出し自体の失敗は
    /// `Err(Unsupported(UNSUPPORTED_PLATFORM))`（永続的な非対応）にする。
    fn read_raw_pads() -> Result<Vec<Option<RawPad>>, GamepadError> {
        let window = web_sys::window().ok_or(GamepadError::Unsupported(UNSUPPORTED_PLATFORM))?;
        if !window.is_secure_context() {
            return Err(GamepadError::Unsupported(UNSUPPORTED_PLATFORM));
        }
        let navigator = window.navigator();
        let navigator_value: JsValue = navigator.clone().into();
        if !has_function(&navigator_value, "getGamepads") {
            return Err(GamepadError::Unsupported(UNSUPPORTED_PLATFORM));
        }
        let array = navigator
            .get_gamepads()
            .map_err(|_| GamepadError::Unsupported(UNSUPPORTED_PLATFORM))?;

        let mut pads = Vec::with_capacity(array.length() as usize);
        for i in 0..array.length() {
            let item = array.get(i);
            if item.is_null() || item.is_undefined() {
                pads.push(None);
                continue;
            }
            let Ok(pad) = item.dyn_into::<web_sys::Gamepad>() else {
                pads.push(None);
                continue;
            };
            let axes: Vec<f64> = pad
                .axes()
                .iter()
                .map(|value| value.as_f64().unwrap_or(f64::NAN))
                .collect();
            let buttons: Vec<(bool, f64)> = pad
                .buttons()
                .iter()
                .map(|value| match value.dyn_into::<web_sys::GamepadButton>() {
                    Ok(button) => (button.pressed(), button.value()),
                    // 要素が `GamepadButton` へキャストできない想定外の値は
                    // 「未押下・値 0」として扱う（偽の押下を作らない、
                    // security.md A03 と同じ fail-safe 方針）。
                    Err(_) => (false, 0.0),
                })
                .collect();
            pads.push(Some(RawPad {
                connected: pad.connected(),
                standard: pad.mapping() == web_sys::GamepadMappingType::Standard,
                axes,
                buttons,
            }));
        }
        Ok(pads)
    }

    /// 同期の入口の Web 実装（Gamepad API）。状態を持たない unit struct（`read()` のたびに
    /// `navigator.getGamepads()` を pull する。`WindowsGamepad` と同型）。
    pub(crate) struct WebGamepad;

    impl Gamepad for WebGamepad {
        fn read(&self) -> Result<Option<GamepadSnapshot>, GamepadError> {
            let pads = read_raw_pads()?;
            snapshot_from_pads(&pads)
        }
    }

    /// `window.requestAnimationFrame(closure)` を呼ぶ。失敗はコンソールへ出すのみ（次フレームが来なくなるだけで、
    /// 既に適用済みの表示が壊れるわけではない）。
    fn schedule_next(closure_holder: &FrameClosureHolder) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let holder = closure_holder.borrow();
        let Some(closure) = holder.as_ref() else {
            return;
        };
        if let Err(err) = window.request_animation_frame(closure.as_ref().unchecked_ref()) {
            web_sys::console::error_1(&err);
        }
    }

    /// `requestAnimationFrame` の自己再スケジュールで `tick(タイムスタンプ ms)` を呼び続ける。`tick` が `false` を返したら止める。
    /// 自己参照クロージャは `Rc<RefCell<Option<Closure>>>` を複製して自分自身から次回分を再登録する標準的な組み方。
    // ponytail: マウント単位の解放が無いため、`Closure` 1 個をページ寿命ぶん保持し続ける意図的なリーク。
    // upgrade path: 止める必要が出たら `on_mount_release` で `cancelAnimationFrame` する形へ上げる。
    pub(crate) fn start_raf_loop(mut tick: impl FnMut(f64) -> bool + 'static) {
        let holder: FrameClosureHolder = Rc::new(RefCell::new(None));
        let holder_for_closure = holder.clone();
        *holder.borrow_mut() = Some(Closure::new(move |ts_ms: f64| {
            if tick(ts_ms) {
                schedule_next(&holder_for_closure);
            }
        }));
        schedule_next(&holder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard_pad(axes: [f64; 4], buttons: &[(bool, f64)]) -> RawPad {
        RawPad {
            connected: true,
            standard: true,
            axes: axes.to_vec(),
            buttons: buttons.to_vec(),
        }
    }

    fn buttons_all_released() -> Vec<(bool, f64)> {
        vec![(false, 0.0); 16]
    }

    #[test]
    fn snapshot_from_pads_empty_or_all_null_is_ok_none() {
        assert_eq!(snapshot_from_pads(&[]).unwrap(), None);
        assert_eq!(snapshot_from_pads(&[None, None]).unwrap(), None);
    }

    #[test]
    fn snapshot_from_pads_disconnected_only_is_ok_none() {
        let mut pad = standard_pad([0.0, 0.0, 0.0, 0.0], &buttons_all_released());
        pad.connected = false;
        assert_eq!(snapshot_from_pads(&[Some(pad)]).unwrap(), None);
    }

    #[test]
    fn snapshot_from_pads_non_standard_mapping_is_unsupported() {
        let mut pad = standard_pad([0.0, 0.0, 0.0, 0.0], &buttons_all_released());
        pad.standard = false;
        let result = snapshot_from_pads(&[Some(pad)]);
        assert!(matches!(
            result,
            Err(GamepadError::Unsupported(UNSUPPORTED_MAPPING))
        ));
    }

    #[test]
    fn snapshot_from_pads_short_axes_or_buttons_is_internal_error() {
        let short_axes = RawPad {
            connected: true,
            standard: true,
            axes: vec![0.0, 0.0, 0.0],
            buttons: buttons_all_released(),
        };
        assert!(matches!(
            snapshot_from_pads(&[Some(short_axes)]),
            Err(GamepadError::Internal("gamepad read"))
        ));

        let short_buttons = RawPad {
            connected: true,
            standard: true,
            axes: vec![0.0, 0.0, 0.0, 0.0],
            buttons: vec![(false, 0.0); 15],
        };
        assert!(matches!(
            snapshot_from_pads(&[Some(short_buttons)]),
            Err(GamepadError::Internal("gamepad read"))
        ));
    }

    #[test]
    fn snapshot_from_pads_does_not_flip_axis_sign() {
        // Web Gamepad API は既に y 下が正で返るため、Windows と異なり反転しない
        // （モジュール doc「軸の向き」節参照）。
        let pad = standard_pad([0.0, 1.0, 0.0, -1.0], &buttons_all_released());
        let snapshot = snapshot_from_pads(&[Some(pad)]).unwrap().unwrap();
        assert_eq!(snapshot.left_stick.1, 1.0);
        assert_eq!(snapshot.right_stick.1, -1.0);
    }

    #[test]
    fn snapshot_from_pads_clamps_out_of_range_axis_and_replaces_nan_trigger() {
        let mut buttons = buttons_all_released();
        buttons[6] = (false, f64::NAN);
        buttons[7] = (false, 2.0);
        let pad = standard_pad([2.0, -2.0, 0.0, 0.0], &buttons);
        let snapshot = snapshot_from_pads(&[Some(pad)]).unwrap().unwrap();
        assert_eq!(snapshot.left_stick, (1.0, -1.0));
        assert_eq!(snapshot.left_trigger, 0.0);
        assert_eq!(snapshot.right_trigger, 1.0);
    }

    #[test]
    fn snapshot_from_pads_maps_button_indices_and_ignores_undefined() {
        let mut buttons = buttons_all_released();
        buttons[0] = (true, 1.0);
        buttons[9] = (true, 1.0);
        buttons[12] = (true, 1.0);
        let pad = standard_pad([0.0, 0.0, 0.0, 0.0], &buttons);
        let snapshot = snapshot_from_pads(&[Some(pad)]).unwrap().unwrap();
        assert_eq!(snapshot.buttons, BUTTON_A | BUTTON_MENU | BUTTON_DPAD_UP);
    }

    #[test]
    fn snapshot_from_pads_ignores_button_index_16_and_beyond() {
        let mut buttons = buttons_all_released();
        buttons.push((true, 1.0)); // index 16（ホーム等）
        let pad = standard_pad([0.0, 0.0, 0.0, 0.0], &buttons);
        let snapshot = snapshot_from_pads(&[Some(pad)]).unwrap().unwrap();
        assert_eq!(snapshot.buttons, 0);
    }

    #[test]
    fn snapshot_from_pads_skips_leading_null_and_uses_first_connected() {
        let pad = standard_pad([0.5, 0.0, 0.0, 0.0], &buttons_all_released());
        let snapshot = snapshot_from_pads(&[None, Some(pad)]).unwrap().unwrap();
        assert_eq!(snapshot.left_stick.0, 0.5);
    }
}

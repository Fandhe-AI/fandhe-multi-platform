//! pen-stylus の Web 実装（親 #95、Issue #358。#1521 で `fandhe-web-dom` の `pen_stylus.rs` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。Pointer Events の値の写し方を 2 つの入口が共用する。
//! - 同期の入口 `WebPen`: `driver::platform_pen_stylus()` の wasm32 分岐が返す。`window` の capture 段で購読し、
//!   最新値を [`SharedPen`](crate::SharedPen) に置く。`#[fandhe::main]`（egui の canvas）のアプリが `latest` で読む
//! - 画面側: `driver` の wasm32 版 `pen_draw_effect`（DOM 出力の `mount_with_effect`）。マウント root の Pointer Events を
//!   rAF 1 本でまとめて反映する（位置も DOM から取る）。本ファイルの [`sample_from_pointer`] で値を写す
//!
//! 契約（購読・値・接触なしに戻す契機・結果・守らない範囲）は `contract` の「Web（wasm32）」。
//! 筆圧・座標・例外の message は DOM・ログへ出さない（security.md A09）。

use crate::contract::{PenSample, PointerKind, altitude_from_tilt_deg};

/// `PointerEvent.pointerType` を種類へ。未知の値は `Unknown`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn kind_from_pointer_type(t: &str) -> PointerKind {
    match t {
        "pen" => PointerKind::Pen,
        "touch" => PointerKind::Touch,
        "mouse" => PointerKind::Mouse,
        _ => PointerKind::Unknown,
    }
}

/// イベントの生の値を 1 サンプルへ写す。筆圧と傾きはペンのときだけ取り（マウスが返す 0.5 を筆圧にしない）、
/// 必ず [`PenSample::new`] を通す。傾きは変換の前に範囲を検証する（[`altitude_from_tilt_deg`]）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn sample_from_pointer(
    pointer_type: &str,
    pressure: f32,
    tilt_x: f32,
    tilt_y: f32,
) -> PenSample {
    let kind = kind_from_pointer_type(pointer_type);
    if kind == PointerKind::Pen {
        PenSample::new(kind, Some(pressure), altitude_from_tilt_deg(tilt_x, tilt_y))
    } else {
        PenSample::new(kind, None, None)
    }
}

/// 公開入口の値を 1 つのイベントでどう変えるか。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Update {
    Set(PenSample),
    Clear,
    Keep,
}

/// 公開入口の追跡。`isPrimary` の `pointerdown` から同じ `pointerId` の `pointerup` / `pointercancel` までだけ値を置く
/// （押していないペンの移動は `Keep`）。`active` は追っている `pointerId` と種類。接触中の別の種類の `pointerdown` は
/// 主ポインタでも追わない（マウスは常に主ポインタで、ペンと同時に主になりうる。最初の接触を保つ）。
/// 取り逃した `pointerup` からは戻る: 同じ `pointerId` か同じ種類の `pointerdown` は新しい接触として受け直し、
/// 追っている `pointerId` の `pointermove` で `buttons == 0`（何も押していない）なら離したとみなして消す。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn track(
    active: &mut Option<(i32, PointerKind)>,
    event_type: &str,
    pointer_id: i32,
    is_primary: bool,
    buttons: u16,
    sample: PenSample,
) -> Update {
    let is_active = active.is_some_and(|(id, _)| id == pointer_id);
    match event_type {
        "pointerdown"
            if is_active || (is_primary && active.is_none_or(|(_, kind)| kind == sample.kind)) =>
        {
            *active = Some((pointer_id, sample.kind));
            Update::Set(sample)
        }
        "pointermove" if is_active && buttons == 0 => {
            *active = None;
            Update::Clear
        }
        "pointermove" if is_active => Update::Set(sample),
        "pointerup" | "pointercancel" if is_active => {
            *active = None;
            Update::Clear
        }
        _ => Update::Keep,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::implementation;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use web_sys::{Event, PointerEvent, Window};

    use super::{Update, sample_from_pointer, track};
    use crate::contract::{PenSample, PenStylus, SharedPen};
    use crate::error::PenStylusError;

    /// `window` の capture 段で購読する Pointer Events。
    const POINTER_EVENTS: [&str; 4] = ["pointerdown", "pointermove", "pointerup", "pointercancel"];
    /// 接触なしに戻す契機（`visibilitychange` は `document` から `window` へ届く）。
    const LIFECYCLE_EVENTS: [&str; 3] = ["blur", "pagehide", "visibilitychange"];

    /// 購読の結果を持つ。購読に失敗したら以後ずっと同じ `Err`（再読み込みまで、再試行しない）。
    struct WebPen(Result<SharedPen, PenStylusError>);

    impl PenStylus for WebPen {
        fn latest(&self) -> Result<Option<PenSample>, PenStylusError> {
            match &self.0 {
                Ok(pen) => pen.latest(),
                Err(e) => Err(*e),
            }
        }
    }

    /// `platform_pen_stylus()` の wasm32 分岐（`OnceLock` でページに 1 回だけ呼ばれる）。
    pub(crate) fn implementation() -> Arc<dyn PenStylus> {
        Arc::new(WebPen(subscribe()))
    }

    fn subscribe() -> Result<SharedPen, PenStylusError> {
        let w = web_sys::window().ok_or(PenStylusError::Unsupported)?;
        if !js_sys::Reflect::has(&w, &JsValue::from_str("PointerEvent")).unwrap_or(false) {
            return Err(PenStylusError::Unsupported);
        }
        let pen = SharedPen::new();
        let active = Rc::new(Cell::new(None));

        let (p, a) = (pen.clone(), active.clone());
        let pointer = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            let mut cur = a.get();
            let sample = sample_from_pointer(
                &ev.pointer_type(),
                ev.pressure(),
                ev.tilt_x() as f32,
                ev.tilt_y() as f32,
            );
            match track(
                &mut cur,
                &ev.type_(),
                ev.pointer_id(),
                ev.is_primary(),
                ev.buttons(),
                sample,
            ) {
                Update::Set(s) => p.set(s),
                Update::Clear => p.clear(),
                Update::Keep => {}
            }
            a.set(cur);
        });
        let (p, a) = (pen.clone(), active);
        let lifecycle = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
            // 要素のフォーカス喪失（伝播しない blur も capture 段には届く）では消さない。window 自身の blur だけ。
            if ev.type_() == "blur" && !ev.target().is_some_and(|t| t.is_instance_of::<Window>()) {
                return;
            }
            a.set(None);
            p.clear();
        });

        let listeners: Vec<(&str, &js_sys::Function)> = POINTER_EVENTS
            .iter()
            .map(|n| (*n, pointer.as_ref().unchecked_ref()))
            .chain(
                LIFECYCLE_EVENTS
                    .iter()
                    .map(|n| (*n, lifecycle.as_ref().unchecked_ref())),
            )
            .collect();
        for (i, (name, f)) in listeners.iter().enumerate() {
            if w.add_event_listener_with_callback_and_bool(name, f, true)
                .is_err()
            {
                for (name, f) in &listeners[..i] {
                    let _ = w.remove_event_listener_with_callback_and_bool(name, f, true);
                }
                return Err(PenStylusError::Internal);
            }
        }
        // ページの寿命と同じだけ購読する（外さない）。
        pointer.forget();
        lifecycle.forget();
        Ok(pen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_and_touch_never_carry_pressure_or_tilt() {
        for t in ["mouse", "touch"] {
            let v = sample_from_pointer(t, 0.5, 30.0, 0.0);
            assert_eq!(v.pressure, None);
            assert_eq!(v.altitude_deg, None);
        }
        assert_eq!(
            sample_from_pointer("mouse", 0.5, 0.0, 0.0).kind,
            PointerKind::Mouse
        );
        assert_eq!(
            sample_from_pointer("touch", 1.0, 0.0, 0.0).kind,
            PointerKind::Touch
        );
    }

    #[test]
    fn pen_values_are_validated() {
        let v = sample_from_pointer("pen", 0.8, 0.0, 0.0);
        assert_eq!(v.kind, PointerKind::Pen);
        assert_eq!(v.pressure, Some(0.8));
        assert_eq!(v.altitude_deg, Some(90.0));
        assert_eq!(
            sample_from_pointer("pen", f32::NAN, 0.0, 0.0).pressure,
            None
        );
        assert_eq!(
            sample_from_pointer("pen", 1.5, 0.0, 0.0).pressure,
            Some(1.0)
        );
        assert_eq!(
            sample_from_pointer("pen", 0.5, 120.0, 0.0).altitude_deg,
            None
        );
        let tilted = sample_from_pointer("pen", 0.5, 30.0, 0.0)
            .altitude_deg
            .unwrap();
        assert!((tilted - 60.0).abs() < 0.01);
    }

    #[test]
    fn unknown_pointer_type_is_unknown() {
        assert_eq!(kind_from_pointer_type("hologram"), PointerKind::Unknown);
        assert_eq!(kind_from_pointer_type(""), PointerKind::Unknown);
    }

    #[test]
    fn track_holds_value_only_between_primary_down_and_up() {
        let s = sample_from_pointer("pen", 0.7, 0.0, 0.0);
        let mut active = None;
        // 押していないペンの移動（ホバー）は値にしない。
        assert_eq!(
            track(&mut active, "pointermove", 1, true, 0, s),
            Update::Keep
        );
        // 主ポインタでない押下は追わない。
        assert_eq!(
            track(&mut active, "pointerdown", 2, false, 1, s),
            Update::Keep
        );
        assert_eq!(
            track(&mut active, "pointerdown", 1, true, 1, s),
            Update::Set(s)
        );
        assert_eq!(
            track(&mut active, "pointermove", 1, true, 1, s),
            Update::Set(s)
        );
        // 別のポインタの移動・離すは無視する。
        assert_eq!(
            track(&mut active, "pointermove", 2, false, 1, s),
            Update::Keep
        );
        assert_eq!(
            track(&mut active, "pointerup", 2, false, 0, s),
            Update::Keep
        );
        assert_eq!(
            track(&mut active, "pointerup", 1, true, 0, s),
            Update::Clear
        );
        assert_eq!(active, None);
        assert_eq!(
            track(&mut active, "pointermove", 1, true, 0, s),
            Update::Keep
        );
    }

    #[test]
    fn track_clears_on_cancel() {
        let s = sample_from_pointer("touch", 0.0, 0.0, 0.0);
        let mut active = None;
        track(&mut active, "pointerdown", 5, true, 1, s);
        assert_eq!(
            track(&mut active, "pointercancel", 5, true, 0, s),
            Update::Clear
        );
        assert_eq!(active, None);
    }

    #[test]
    fn track_keeps_first_contact_while_another_primary_pointer_is_pressed() {
        let pen = sample_from_pointer("pen", 0.7, 0.0, 0.0);
        let mouse = sample_from_pointer("mouse", 0.5, 0.0, 0.0);
        let mut active = None;
        track(&mut active, "pointerdown", 1, true, 1, pen);
        // マウスは常に主ポインタ。ペンの接触中に押し・離しても、ペンの値を置き換えも消しもしない。
        assert_eq!(
            track(&mut active, "pointerdown", 2, true, 1, mouse),
            Update::Keep
        );
        assert_eq!(
            track(&mut active, "pointerup", 2, true, 0, mouse),
            Update::Keep
        );
        assert_eq!(
            track(&mut active, "pointermove", 1, true, 1, pen),
            Update::Set(pen)
        );
        assert_eq!(active, Some((1, PointerKind::Pen)));
    }

    #[test]
    fn track_recovers_from_a_missed_pointerup() {
        let pen = sample_from_pointer("pen", 0.7, 0.0, 0.0);
        let mouse = sample_from_pointer("mouse", 0.5, 0.0, 0.0);
        // ウィンドウの外で離して up が届かなかった後、同じ pointerId の押下で受け直す。
        let mut active = None;
        track(&mut active, "pointerdown", 1, true, 1, pen);
        assert_eq!(
            track(&mut active, "pointerdown", 1, true, 1, pen),
            Update::Set(pen)
        );
        // 同じ種類の別の pointerId の押下は古い接触の置き換え。以後はその pointerId を追う。
        assert_eq!(
            track(&mut active, "pointerdown", 3, true, 1, pen),
            Update::Set(pen)
        );
        assert_eq!(active, Some((3, PointerKind::Pen)));
        assert_eq!(
            track(&mut active, "pointerup", 3, true, 0, pen),
            Update::Clear
        );
        // 追っている pointerId の移動で何も押していなければ、離したとみなして消す。
        track(&mut active, "pointerdown", 4, true, 1, mouse);
        assert_eq!(
            track(&mut active, "pointermove", 4, true, 0, mouse),
            Update::Clear
        );
        assert_eq!(active, None);
    }
}

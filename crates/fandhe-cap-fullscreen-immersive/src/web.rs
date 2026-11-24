//! fullscreen-immersive の Web 経路（Fullscreen API。旧 #1315、#1512 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`prepare`] と [`observed`]）を使う。
//! - 公開入口: `driver::platform_fullscreen_immersive` の wasm32 分岐が [`implementation`] を返す
//! - 画面 effect: `driver` の wasm32 版 `fullscreen_toggle_effect`（DOM 出力の画面）が [`prepare`]・[`Listeners`]・[`Timer`] を使い、
//!   Promise の reject と `fullscreenerror` も失敗として画面へ返す（移す前と同じ挙動）
//!
//! 契約は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # ブラウザ側の制約
//!
//! - `requestFullscreen()` は transient activation を要するため、利用者の操作から続く同期区間で呼ぶ（前に `await` を挟まない）
//! - 実状態は `document.fullscreenElement` だけを真実とする（`null` = 通常、object = 全画面、それ以外 = 読めない）
//! - 非対応（API 無し・`fullscreenEnabled` が偽）は `Unsupported`。prefixed API は使わない
//!
//! 例外の `message` は転送しない（security.md A09）。

/// 要求の扱い。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// 既に目標の状態。API を呼ばない（通常時の `exitFullscreen` は TypeError で reject される）。
    Already,
    /// 非対応。
    Unsupported,
    /// API を呼ぶ。
    Call,
}

/// 要求を発送するかの判定。`observed=None`（読めない）は `Already` にしない。
pub(crate) fn decide_start(
    target: bool,
    observed: Option<bool>,
    has_api: bool,
    enabled: bool,
) -> Start {
    if observed == Some(target) {
        Start::Already
    } else if !has_api || (target && !enabled) {
        Start::Unsupported
    } else {
        Start::Call
    }
}

/// 読み戻しが目標に届いたか。`None` は届いたと見なさない。
pub(crate) fn reached(target: bool, observed: Option<bool>) -> bool {
    observed == Some(target)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::*;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::Cell;
    use std::sync::Arc;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{Start, decide_start};
    use crate::contract::Fullscreen;
    use crate::error::FullscreenImmersiveError;

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn document() -> Option<web_sys::Document> {
        web_sys::window()?.document()
    }

    /// `null` = 通常、object = 全画面、`undefined`・取得失敗 = 読めない（`Some(false)` と偽らない）。
    pub(crate) fn observed() -> Option<bool> {
        let doc = document()?;
        let v = get(&doc, "fullscreenElement");
        if v.is_null() {
            Some(false)
        } else if v.is_object() {
            Some(true)
        } else {
            None
        }
    }

    /// 呼ぶと決まった API（`documentElement.requestFullscreen` か `document.exitFullscreen`）。
    pub(crate) struct Call {
        target: JsValue,
        method: Function,
    }

    impl Call {
        /// 同期で呼ぶ。同期例外は `Err(Internal)`。戻り値（Promise のはず）はそのまま返す。
        pub(crate) fn invoke(&self) -> Result<JsValue, FullscreenImmersiveError> {
            self.method
                .call0(&self.target)
                .map_err(|_| FullscreenImmersiveError::Internal)
        }
    }

    /// `on` へ切り替える呼び出しを決める。すでに目標なら `Ok(None)`、API 無し・`fullscreenEnabled` が偽なら `Err(Unsupported)`。
    pub(crate) fn prepare(on: bool) -> Result<Option<Call>, FullscreenImmersiveError> {
        let doc = document().ok_or(FullscreenImmersiveError::Unsupported)?;
        let (target, method) = if on {
            let root = doc.document_element().map(JsValue::from);
            (root.unwrap_or(JsValue::UNDEFINED), "requestFullscreen")
        } else {
            (JsValue::from(doc.clone()), "exitFullscreen")
        };
        let method = get(&target, method).dyn_into::<Function>().ok();
        let enabled = get(&doc, "fullscreenEnabled").as_bool() == Some(true);
        match decide_start(on, observed(), method.is_some(), enabled) {
            Start::Already => Ok(None),
            Start::Unsupported => Err(FullscreenImmersiveError::Unsupported),
            Start::Call => method
                .map(|method| Some(Call { target, method }))
                .ok_or(FullscreenImmersiveError::Unsupported),
        }
    }

    /// 公開入口の実装。成否は読み戻し（`is_fullscreen`）にだけ表れる（`contract` の「Web（wasm32）」）。
    struct WebFullscreen;

    impl Fullscreen for WebFullscreen {
        fn request(&self, on: bool) -> Result<(), FullscreenImmersiveError> {
            subscribe_repaint();
            let Some(call) = prepare(on)? else {
                return Ok(());
            };
            if let Ok(p) = call.invoke()?.dyn_into::<Promise>() {
                // reject は捨てる（未処理の reject を残さない）。成否は読み戻しで決まる。
                wasm_bindgen_futures::spawn_local(async move {
                    let _ = JsFuture::from(p).await;
                });
            }
            Ok(())
        }

        fn is_fullscreen(&self) -> Option<bool> {
            subscribe_repaint();
            observed()
        }
    }

    /// `driver::platform_fullscreen_immersive` の wasm32 分岐が返す実装。
    pub(crate) fn implementation() -> Arc<dyn Fullscreen> {
        Arc::new(WebFullscreen)
    }

    thread_local! {
        static SUBSCRIBED: Cell<bool> = const { Cell::new(false) };
    }

    /// `fullscreenchange`（Esc での解除もここに届く）で次のフレームに読み戻させる。購読はページの寿命まで持つ。
    fn subscribe_repaint() {
        if SUBSCRIBED.get() {
            return;
        }
        let Some(doc) = document() else {
            return;
        };
        let cb = Closure::<dyn FnMut()>::new(fandhe_runtime::request_repaint);
        if doc
            .add_event_listener_with_callback("fullscreenchange", cb.as_ref().unchecked_ref())
            .is_ok()
        {
            SUBSCRIBED.set(true);
            cb.forget();
        }
    }

    /// 画面 1 マウント分の購読。document の `fullscreenchange` と window の `pageshow` に `on_change`、
    /// document の `fullscreenerror` に `on_error` を張り、落とすと外す。
    pub(crate) struct Listeners {
        on_change: Closure<dyn FnMut()>,
        on_error: Closure<dyn FnMut()>,
    }

    impl Listeners {
        pub(crate) fn add(
            on_change: impl FnMut() + 'static,
            on_error: impl FnMut() + 'static,
        ) -> Option<Self> {
            let win = web_sys::window()?;
            let doc = win.document()?;
            let l = Self {
                on_change: Closure::new(on_change),
                on_error: Closure::new(on_error),
            };
            let change = l.on_change.as_ref().unchecked_ref();
            let _ = doc.add_event_listener_with_callback("fullscreenchange", change);
            let _ = win.add_event_listener_with_callback("pageshow", change);
            let _ = doc.add_event_listener_with_callback(
                "fullscreenerror",
                l.on_error.as_ref().unchecked_ref(),
            );
            Some(l)
        }
    }

    impl Drop for Listeners {
        fn drop(&mut self) {
            let Some(win) = web_sys::window() else {
                return;
            };
            let change = self.on_change.as_ref().unchecked_ref();
            let _ = win.remove_event_listener_with_callback("pageshow", change);
            if let Some(doc) = win.document() {
                let _ = doc.remove_event_listener_with_callback("fullscreenchange", change);
                let _ = doc.remove_event_listener_with_callback(
                    "fullscreenerror",
                    self.on_error.as_ref().unchecked_ref(),
                );
            }
        }
    }

    /// `setTimeout` の予約。落とすと止める。
    pub(crate) struct Timer {
        handle: i32,
        _cb: Closure<dyn FnMut()>,
    }

    impl Timer {
        pub(crate) fn after(ms: i32, f: impl FnMut() + 'static) -> Option<Self> {
            let cb = Closure::<dyn FnMut()>::new(f);
            let handle = web_sys::window()?
                .set_timeout_with_callback_and_timeout_and_arguments_0(
                    cb.as_ref().unchecked_ref(),
                    ms,
                )
                .ok()?;
            Some(Self { handle, _cb: cb })
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            if let Some(w) = web_sys::window() {
                w.clear_timeout_with_handle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_decision() {
        assert_eq!(decide_start(true, Some(true), true, true), Start::Already);
        assert_eq!(
            decide_start(false, Some(false), false, false),
            Start::Already
        );
        assert_eq!(
            decide_start(true, Some(false), false, true),
            Start::Unsupported
        );
        assert_eq!(
            decide_start(true, Some(false), true, false),
            Start::Unsupported
        );
        assert_eq!(decide_start(true, None, true, true), Start::Call);
        assert_eq!(decide_start(false, Some(true), true, false), Start::Call);
    }

    #[test]
    fn unknown_never_reached() {
        assert!(!reached(true, None));
        assert!(!reached(false, None));
        assert!(reached(true, Some(true)));
    }
}

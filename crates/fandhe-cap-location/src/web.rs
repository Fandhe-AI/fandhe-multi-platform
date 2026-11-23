//! Web（wasm32）の位置情報。`navigator.geolocation.watchPosition` の結果を `driver.rs` の共有の
//! [`crate::SharedLocation`] へ push する（#891 の実装を #1506 で `fandhe-web-dom` の `location.rs` から移した）。
//!
//! 購読はページに 1 本で、`#[fandhe::main]` の Web（`platform_location()`・`begin_location()`）と DOM 出力の画面
//! （`driver.rs` の wasm32 版 `location_effect`）が共有する。入口は `driver.rs` だけが呼ぶ:
//! 初回の `shared_location()` が [`start_once`]、再試行と失敗中の `begin_location()` が [`restart`]。
//!
//! - `PositionError.code` は 1 → `PermissionDenied`、3 → `Timeout`、2・その他 → `Failed`（[`failure_from_code`]）
//! - `geolocation` が無い・非 secure context・`watchPosition` の起動失敗は `Unsupported`。Web には位置情報サービスの
//!   無効を区別する API が無いため `ServiceDisabled` は入れない
//! - `pagehide` で購読を外して「取得中」へ戻し（最後の座標を返し続けない）、`pageshow` で購読し直す
//! - 座標・`PositionError.message` は console 出力・保存・送信をしない（拒否理由の文言に環境情報が乗りうる、security.md A09）
//!
//! 守らない範囲: `clearWatch` の後に届く呼び出しは仕様上起きないため、購読ごとの世代は持たない。

use crate::contract::LocationFailure;

/// `PositionError.code` を失敗の種類へ写す純関数（モジュール doc の対応）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn failure_from_code(code: u16) -> LocationFailure {
    match code {
        1 => LocationFailure::PermissionDenied,
        3 => LocationFailure::Timeout,
        _ => LocationFailure::Failed,
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};

    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::failure_from_code;
    use crate::contract::{Fix, LocationFailure, SharedLocation};

    type Callback = Closure<dyn FnMut(JsValue)>;
    type EventClosure = Closure<dyn FnMut(web_sys::Event)>;

    /// ページ寿命で持つ closure。購読のたびに作り直さない（解除と同時に drop すると、既に積まれた呼び出しが
    /// drop 済みの closure を呼んで例外になる）。
    struct Page {
        on_success: Callback,
        on_error: Callback,
        _lifecycle: [EventClosure; 2],
    }

    thread_local! {
        /// 初回の [`start_once`] で作る。作れなかった（`window` が無い）ときも `Some(None)` にして作り直さない。
        static PAGE: RefCell<Option<Option<Page>>> = const { RefCell::new(None) };
        /// 動いている購読の id。`None` は止まっている。
        static WATCH: Cell<Option<i32>> = const { Cell::new(None) };
        /// `pagehide` で止めた（`pageshow` まで始めない）。
        static HIDDEN: Cell<bool> = const { Cell::new(false) };
        /// 共有の状態が変わったときに呼ぶ口（`driver.rs` の DOM 版 effect が入れる）。
        static ON_CHANGE: Cell<Option<fn()>> = const { Cell::new(None) };
    }

    fn shared() -> Option<&'static SharedLocation> {
        crate::driver::SHARED.get()
    }

    /// 変化を知らせる。`#[fandhe::main]` の Web は次のフレームで `last_fix()` を読む。
    fn notify() {
        fandhe_runtime::request_repaint();
        if let Some(f) = ON_CHANGE.get() {
            f();
        }
    }

    pub(crate) fn set_on_change(f: fn()) {
        ON_CHANGE.set(Some(f));
    }

    fn geolocation() -> Option<web_sys::Geolocation> {
        web_sys::window()
            .filter(|w| w.is_secure_context())
            .and_then(|w| w.navigator().geolocation().ok())
    }

    fn on_position(value: JsValue) {
        let (Some(shared), Some(_)) = (shared(), WATCH.get()) else {
            return;
        };
        let coords = value.unchecked_into::<web_sys::Position>().coords();
        // 範囲外・非有限値は `push_fix` が `Failed` にする。
        shared.push_fix(Fix {
            latitude_deg: coords.latitude(),
            longitude_deg: coords.longitude(),
            accuracy_m: coords.accuracy(),
        });
        notify();
    }

    fn on_position_error(value: JsValue) {
        let (Some(shared), Some(_)) = (shared(), WATCH.get()) else {
            return;
        };
        let code = value.unchecked_into::<web_sys::PositionError>().code();
        shared.push_failure(failure_from_code(code));
        notify();
    }

    fn lifecycle(event: &str, f: fn()) -> EventClosure {
        let closure = EventClosure::new(move |_: web_sys::Event| f());
        if let Some(w) = web_sys::window() {
            // 登録できなくても購読は動く（非表示の間の停止はブラウザの扱いに任せる）。
            let _ = w.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
        }
        closure
    }

    fn page_hide() {
        HIDDEN.set(true);
        stop();
        if let Some(shared) = shared() {
            shared.reset_to_waiting();
        }
        notify();
    }

    fn page_show() {
        if HIDDEN.replace(false)
            && let Some(shared) = shared()
        {
            start(shared);
            notify();
        }
    }

    fn stop() {
        if let (Some(id), Some(geo)) = (WATCH.take(), geolocation()) {
            geo.clear_watch(id);
        }
    }

    /// 購読を始める（動いている・非表示の間は何もしない）。始められなければ `Unsupported` を入れる。
    fn start(shared: &SharedLocation) {
        if WATCH.get().is_some() || HIDDEN.get() {
            return;
        }
        let started = PAGE.with(|p| {
            let p = p.borrow();
            let (Some(Some(page)), Some(geo)) = (p.as_ref(), geolocation()) else {
                return None;
            };
            let options = web_sys::PositionOptions::new();
            // 取れないまま「取得中」で固まらせず `Timeout` を届かせる（購読は続く）。値は 1 回取得の期限と揃える。
            options.set_timeout(crate::LOCATION_TIMEOUT.as_millis() as u32);
            // キャッシュの古い座標を新しい測位として受け取らない。
            options.set_maximum_age(0);
            // 高精度（GPS の常時起動）は求めない（必要最小限、security.md A05）。
            options.set_enable_high_accuracy(false);
            geo.watch_position_with_error_callback_and_options(
                page.on_success.as_ref().unchecked_ref(),
                Some(page.on_error.as_ref().unchecked_ref()),
                &options,
            )
            .ok()
        });
        match started {
            Some(id) => WATCH.set(Some(id)),
            None => shared.push_failure(LocationFailure::Unsupported),
        }
    }

    /// 初回だけ購読を始める（`driver.rs` の `shared_location_for` が呼ぶ）。
    pub(crate) fn start_once(shared: &SharedLocation) {
        let first = PAGE.with(|p| {
            let mut p = p.borrow_mut();
            if p.is_some() {
                return false;
            }
            *p = Some(web_sys::window().map(|_| Page {
                on_success: Callback::new(on_position),
                on_error: Callback::new(on_position_error),
                _lifecycle: [
                    lifecycle("pagehide", page_hide),
                    lifecycle("pageshow", page_show),
                ],
            }));
            true
        });
        if first {
            start(shared);
        }
    }

    /// 購読を外して「取得中」へ戻し、始め直す（再試行・失敗中の `begin_location`）。許可のプロンプトが出ることがある。
    pub(crate) fn restart(shared: &SharedLocation) {
        start_once(shared);
        stop();
        shared.reset_to_waiting();
        start(shared);
        notify();
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{restart, set_on_change, start_once};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_from_code_maps_each_position_error() {
        assert_eq!(failure_from_code(1), LocationFailure::PermissionDenied);
        assert_eq!(failure_from_code(2), LocationFailure::Failed);
        assert_eq!(failure_from_code(3), LocationFailure::Timeout);
        assert_eq!(failure_from_code(99), LocationFailure::Failed);
    }
}

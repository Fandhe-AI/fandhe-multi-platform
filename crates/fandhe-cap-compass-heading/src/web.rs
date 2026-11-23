//! 方位（コンパス）の Web 実装（親 #1154、Issue #1407。#1506 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。購読はページに 1 本で、2 つの入口が同じ値を読む。
//! - 同期の入口 [`WebCompass`]: `driver::platform_compass_heading()` の wasm32 分岐が返す。`#[fandhe::main]`
//!   （egui の canvas）のアプリが `start` / `read` / `stop` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `compass_show_effect`（DOM 出力の `mount_with_effect`）が [`WebCompass`] を
//!   `setInterval(READ_INTERVAL)` で読み、値なしの期限を数える
//!
//! # 方式
//!
//! - Chromium / Firefox: `deviceorientationabsolute` の `alpha`（反時計回り）を `360 - alpha`
//!   で時計回りの磁北基準へ。`absolute` が偽・`alpha` が null / 範囲外は値なし
//! - Safari: `deviceorientation` の `webkitCompassHeading`。iOS は `requestPermission()` を
//!   `start` の同期区間で呼ぶ（transient activation。DOM 出力では「開始」押下の中で呼ばれる）。
//!   応答を待つ間の `read` は `Ok(None)`、拒否は以後の `read` が `Err(PermissionDenied)` を返す
//! - イベントは最新値と受信時刻（`performance.now()`）を書くだけ。受信から [`STALE_MS`] 途絶えた値と、
//!   非表示中に届いた値は捨てる（最後の値を出し続けない）
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 0° や古い値を出さない、二重に購読しない、`stop`・失敗・マウント破棄で購読を解除する、
//! 非対応・権限拒否・値なしの区別、`stop` 後に解決した許可の結果を捨てる。
//! 守らない: 偏角（真北）とブラウザ間の基準の違い、画面回転・端末を立てた姿勢、磁気の乱れ、
//! 許可ダイアログの応答待ちの期限、Permissions Policy の区別、複数タブ、同じページの複数の利用者
//! （購読は 1 本なので、片方の `stop` が他方の購読も止める）、表示の遅れ（最大 `READ_INTERVAL` + イベント周期。
//! 背景タブでは間引きでさらに遅れる）。
//!
//! 方位・精度・例外の message は DOM・ログへ出さない（security.md A09）。

use crate::contract::{Accuracy, CompassFailure, Heading, normalize_heading};

/// Chromium / Firefox: `alpha`（反時計回り）を時計回りの方位へ。`absolute` が偽・null・範囲外は値なし。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn heading_from_absolute(alpha: Option<f64>, absolute: bool) -> Option<f64> {
    if !absolute {
        return None;
    }
    let a = alpha.filter(|a| a.is_finite() && (0.0..=360.0).contains(a))?;
    normalize_heading(360.0 - a)
}

/// Safari: `webkitCompassHeading`（時計回り）。無い・範囲外は値なし。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn heading_from_webkit(raw: Option<f64>) -> Option<f64> {
    raw.and_then(normalize_heading)
}

/// Safari の `webkitCompassAccuracy`（負は較正不能）。それ以外は OS 間で閾値を作らず不明。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn accuracy_from_webkit(raw: Option<f64>) -> Accuracy {
    match raw {
        Some(a) if a < 0.0 => Accuracy::Unreliable,
        _ => Accuracy::Unknown,
    }
}

/// `requestPermission()` の解決値。`"granted"` だけ許可。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn permission_outcome(result: Option<&str>) -> Result<(), CompassFailure> {
    match result {
        Some("granted") => Ok(()),
        Some("denied") => Err(CompassFailure::PermissionDenied),
        _ => Err(CompassFailure::Failed),
    }
}

/// `requestPermission()` の reject の例外名。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn permission_error(name: &str) -> CompassFailure {
    if name == "NotAllowedError" {
        CompassFailure::PermissionDenied
    } else {
        CompassFailure::Failed
    }
}

/// 受信から経過してよい上限（ms）。超えた値は「途絶」として値なし扱いにする
/// （`deviceorientation` は通常数十 ms 周期。端末が静止していても多くのブラウザは周期的に届く）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const STALE_MS: f64 = 2000.0;

/// 保持値（方位と受信時刻 ms）から、今 `read` が返す値を決める。非表示中・[`STALE_MS`] を超えた値は捨てる。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn fresh(latest: Option<(Heading, f64)>, hidden: bool, now_ms: f64) -> Option<Heading> {
    if hidden {
        return None;
    }
    latest
        .filter(|(_, at)| now_ms - at <= STALE_MS)
        .map(|(h, _)| h)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebCompass, is_pending, resume_count};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{
        accuracy_from_webkit, fresh, heading_from_absolute, heading_from_webkit, permission_error,
        permission_outcome,
    };
    use crate::contract::{Accuracy, Compass, CompassFailure, Heading};

    #[derive(Clone, Copy, PartialEq)]
    enum Phase {
        Idle,
        /// `requestPermission()` の応答待ち。
        Pending,
        /// このイベント名を購読中。
        Listening(&'static str),
        /// 許可の拒否・登録の失敗。`stop` まで `read` が返す。
        Failed(CompassFailure),
    }

    /// ページに 1 つの購読。closure は 1 度だけ作り、`start` / `stop` では add/remove だけを行う。
    struct Sub {
        /// `start` / `stop` のたびに進める。許可の応答の再開後に照合する。
        generation: u64,
        phase: Phase,
        latest: Option<(Heading, f64)>,
        /// 可視へ戻った回数（DOM 出力の画面が値なしの期限の起点を引き直す）。
        resumed: u64,
        watching_visibility: bool,
        listener: Closure<dyn FnMut(JsValue)>,
        visibility: Closure<dyn FnMut()>,
    }

    thread_local! {
        static SUB: RefCell<Option<Sub>> = const { RefCell::new(None) };
    }

    fn hidden() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }

    fn now_ms() -> Option<f64> {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
    }

    fn get_num(o: &JsValue, key: &str) -> Option<f64> {
        Reflect::get(o, &JsValue::from_str(key)).ok()?.as_f64()
    }

    /// イベントから方位を作る。`webkitCompassHeading` を持つなら Safari の経路。
    fn heading_of(ev: &JsValue) -> Option<Heading> {
        if Reflect::has(ev, &JsValue::from_str("webkitCompassHeading")).unwrap_or(false) {
            let degrees = heading_from_webkit(get_num(ev, "webkitCompassHeading"))?;
            return Some(Heading {
                degrees,
                accuracy: accuracy_from_webkit(get_num(ev, "webkitCompassAccuracy")),
            });
        }
        let absolute = Reflect::get(ev, &JsValue::from_str("absolute"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let degrees = heading_from_absolute(get_num(ev, "alpha"), absolute)?;
        Some(Heading {
            degrees,
            accuracy: Accuracy::Unknown,
        })
    }

    fn new_sub() -> Sub {
        // 非表示中・時計が無いときは保持しない（tick より先に凍結されても復帰後に古い値を出さない）。
        let listener = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            let v = match (hidden(), now_ms()) {
                (false, Some(at)) => heading_of(&ev).map(|h| (h, at)),
                _ => None,
            };
            SUB.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.latest = v;
                }
            });
        });
        let visibility = Closure::<dyn FnMut()>::new(move || {
            let h = hidden();
            SUB.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    if h {
                        s.latest = None;
                    } else {
                        s.resumed += 1;
                    }
                }
            });
        });
        Sub {
            generation: 0,
            phase: Phase::Idle,
            latest: None,
            resumed: 0,
            watching_visibility: false,
            listener,
            visibility,
        }
    }

    fn with_sub<R>(f: impl FnOnce(&mut Sub) -> R) -> R {
        SUB.with(|s| f(s.borrow_mut().get_or_insert_with(new_sub)))
    }

    /// リスナーを外し、保持値を捨てる（冪等）。
    fn unregister(s: &mut Sub) {
        if let Some(w) = web_sys::window() {
            if let Phase::Listening(name) = s.phase {
                let _ = w
                    .remove_event_listener_with_callback(name, s.listener.as_ref().unchecked_ref());
            }
            if std::mem::take(&mut s.watching_visibility)
                && let Some(d) = w.document()
            {
                let _ = d.remove_event_listener_with_callback(
                    "visibilitychange",
                    s.visibility.as_ref().unchecked_ref(),
                );
            }
        }
        s.phase = Phase::Idle;
        s.latest = None;
    }

    /// リスナーを登録する。失敗時は登録済みの分を外して `Err`。
    fn register(s: &mut Sub, name: &'static str) -> Result<(), CompassFailure> {
        let w = web_sys::window().ok_or(CompassFailure::Failed)?;
        // 単調時計が無ければ受信時刻を付けられない（値が届いても常に値なしになる）。
        w.performance().ok_or(CompassFailure::Failed)?;
        w.add_event_listener_with_callback(name, s.listener.as_ref().unchecked_ref())
            .map_err(|_| CompassFailure::Failed)?;
        s.phase = Phase::Listening(name);
        let added = w.document().is_some_and(|d| {
            d.add_event_listener_with_callback(
                "visibilitychange",
                s.visibility.as_ref().unchecked_ref(),
            )
            .is_ok()
        });
        if !added {
            unregister(s);
            return Err(CompassFailure::Failed);
        }
        s.watching_visibility = true;
        Ok(())
    }

    /// 使うイベント名。非 secure context・センサー API 無しは `None`。
    fn event_name(w: &web_sys::Window) -> Option<&'static str> {
        if !w.is_secure_context() {
            return None;
        }
        let has = |k: &str| Reflect::has(w, &JsValue::from_str(k)).unwrap_or(false);
        if has("ondeviceorientationabsolute") {
            Some("deviceorientationabsolute")
        } else if has("DeviceOrientationEvent") {
            Some("deviceorientation")
        } else {
            None
        }
    }

    /// iOS Safari の `DeviceOrientationEvent.requestPermission` を呼ぶ（無ければ `None`）。
    /// 同期区間で呼ぶこと。呼び出しの例外は `Some(Err)`。
    fn request_permission(w: &web_sys::Window) -> Option<Result<Promise, CompassFailure>> {
        let ctor = Reflect::get(w, &JsValue::from_str("DeviceOrientationEvent")).ok()?;
        let f = Reflect::get(&ctor, &JsValue::from_str("requestPermission")).ok()?;
        let f: Function = f.dyn_into().ok()?;
        Some(match f.call0(&ctor) {
            Ok(p) => Ok(Promise::resolve(&p)),
            Err(_) => Err(CompassFailure::Failed),
        })
    }

    fn get_name(e: &JsValue) -> Option<String> {
        Reflect::get(e, &JsValue::from_str("name"))
            .ok()?
            .as_string()
    }

    /// 許可の応答を待って、まだ同じ世代なら購読する（`stop` 済みなら何もしない）。
    fn finish_permission(promise: Promise, generation: u64, name: &'static str) {
        wasm_bindgen_futures::spawn_local(async move {
            let result = JsFuture::from(promise).await;
            let outcome = match result {
                Ok(v) => permission_outcome(v.as_string().as_deref()),
                Err(e) => Err(permission_error(&get_name(&e).unwrap_or_default())),
            };
            with_sub(|s| {
                if s.generation != generation || s.phase != Phase::Pending {
                    return;
                }
                if let Err(f) = outcome.and_then(|()| register(s, name)) {
                    s.phase = Phase::Failed(f);
                }
            });
        });
    }

    /// 同期の入口の Web 実装。状態はページに 1 つの購読（`SUB`）が持つ（wasm32 は単一スレッドなので `Send + Sync`）。
    pub(crate) struct WebCompass;

    impl Compass for WebCompass {
        fn start(&self) -> Result<(), CompassFailure> {
            let w = web_sys::window().ok_or(CompassFailure::Unsupported)?;
            let name = event_name(&w).ok_or(CompassFailure::Unsupported)?;
            with_sub(|s| {
                if matches!(s.phase, Phase::Pending | Phase::Listening(_)) {
                    return Ok(());
                }
                unregister(s);
                s.generation += 1;
                match request_permission(&w) {
                    None => register(s, name),
                    Some(Err(f)) => Err(f),
                    Some(Ok(promise)) => {
                        s.phase = Phase::Pending;
                        finish_permission(promise, s.generation, name);
                        Ok(())
                    }
                }
            })
        }

        fn read(&self) -> Result<Option<Heading>, CompassFailure> {
            let now = now_ms();
            let hidden = hidden();
            with_sub(|s| match s.phase {
                Phase::Idle | Phase::Pending => Ok(None),
                Phase::Failed(f) => Err(f),
                Phase::Listening(_) => {
                    let now = now.ok_or(CompassFailure::Failed)?;
                    let v = fresh(s.latest, hidden, now);
                    if v.is_none() {
                        s.latest = None;
                    }
                    Ok(v)
                }
            })
        }

        fn stop(&self) {
            with_sub(|s| {
                unregister(s);
                s.generation += 1;
            });
        }
    }

    /// 許可の応答待ちか（DOM 出力の画面は待つ間、値なしの期限を数えない）。
    pub(crate) fn is_pending() -> bool {
        with_sub(|s| s.phase == Phase::Pending)
    }

    /// 可視へ戻った回数。
    pub(crate) fn resume_count() -> u64 {
        with_sub(|s| s.resumed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(d: f64) -> Heading {
        Heading {
            degrees: d,
            accuracy: Accuracy::Unknown,
        }
    }

    #[test]
    fn absolute_maps_counterclockwise_alpha() {
        assert_eq!(heading_from_absolute(Some(270.0), true), Some(90.0));
        assert_eq!(heading_from_absolute(Some(0.0), true), Some(0.0));
        assert_eq!(heading_from_absolute(Some(360.0), true), Some(0.0));
        assert_eq!(heading_from_absolute(Some(90.0), false), None);
        for bad in [None, Some(f64::NAN), Some(-1.0), Some(361.0)] {
            assert_eq!(heading_from_absolute(bad, true), None);
        }
    }

    #[test]
    fn webkit_and_accuracy() {
        assert_eq!(heading_from_webkit(Some(123.0)), Some(123.0));
        assert_eq!(heading_from_webkit(Some(400.0)), None);
        assert_eq!(heading_from_webkit(None), None);
        assert_eq!(accuracy_from_webkit(Some(-1.0)), Accuracy::Unreliable);
        assert_eq!(accuracy_from_webkit(Some(15.0)), Accuracy::Unknown);
        assert_eq!(accuracy_from_webkit(None), Accuracy::Unknown);
    }

    #[test]
    fn permission_mapping() {
        assert_eq!(permission_outcome(Some("granted")), Ok(()));
        assert_eq!(
            permission_outcome(Some("denied")),
            Err(CompassFailure::PermissionDenied)
        );
        assert_eq!(permission_outcome(None), Err(CompassFailure::Failed));
        assert_eq!(
            permission_error("NotAllowedError"),
            CompassFailure::PermissionDenied
        );
        assert_eq!(permission_error("TypeError"), CompassFailure::Failed);
    }

    #[test]
    fn fresh_drops_hidden_and_stale_values() {
        let latest = Some((h(30.0), 0.0));
        assert_eq!(fresh(latest, false, STALE_MS), Some(h(30.0)));
        // 途絶: 古い値は出さない。
        assert_eq!(fresh(latest, false, STALE_MS + 1.0), None);
        // 非表示中は値を出さない。
        assert_eq!(fresh(latest, true, 1.0), None);
        assert_eq!(fresh(None, false, 1.0), None);
    }
}

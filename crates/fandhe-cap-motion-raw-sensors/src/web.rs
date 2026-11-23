//! ジャイロ・磁気・線形加速度の Web 実装（親 #180、Issue #902。#1506 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。購読はページに 1 本で、2 つの入口が同じ値を読む。
//! - 同期の入口 [`WebMotionRawSensors`]: `driver::platform_motion_raw_sensors()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが `start` / `read` / `stop` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `motion_raw_sensors_show_effect`（DOM 出力の `mount_with_effect`）が
//!   `setInterval(READ_INTERVAL)` で読む
//!
//! # 方式
//!
//! - `devicemotion` の `rotationRate`（度/秒。beta→x、gamma→y、alpha→z）と
//!   `acceleration`（m/s²。重力を除く）。成分が 1 つでも null・非有限なら値なし
//! - 磁場は Web で取れないため常に `UnsupportedOnOs`（Generic Sensor の `Magnetometer` は使わない）
//! - secure context が必須。`DeviceMotionEvent.requestPermission` があれば `start` の同期区間で呼ぶ
//!   （transient activation。DOM 出力では「開始」押下の中で呼ばれる）。応答を待つ間の `read` は `Ok(None)`、
//!   拒否は以後の `read` が `Err(PermissionDenied)` を返す（`stop` で全種類を止めるまで）
//! - イベントは最新値を書くだけ。非表示で `devicemotion` のリスナーを外して値を捨て、可視へ戻ると付け直す
//!   （許可の応答が非表示中に届いた場合も、登録は可視へ戻るまで保留する）
//! - **期限・古さの閾値を置かない**（契約どおり）。値が届かない間は `Ok(None)` のまま
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 0 や前回値を出さない、二重に購読しない、全種類の `stop`・非表示で解除する、`stop` 後に解決した許可の結果を捨てる、
//! 非対応・権限拒否・失敗の区別。
//! 守らない: 値が届かないまま待ち続ける場合（Web では `NotPresent` を出さない）、ブラウザ間の座標・軸の違いと画面回転、
//! 許可ダイアログの応答待ちの期限、複数タブ、同じページの複数の利用者（購読は種類ごとに 1 つで、片方の `stop` が他方の同じ種類の購読も止める）、
//! 表示の遅れ（最大 `READ_INTERVAL` + イベント周期）。
//!
//! センサー値・例外の name / message は DOM・ログへ出さない（security.md A09）。

use crate::contract::{RawKind, RawReading, RawSensorFailure, RawUnit, validate_reading};

/// `rotationRate` の 3 成分から角速度を作る。1 つでも null、または非有限なら値なし。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn angular_from(alpha: Option<f64>, beta: Option<f64>, gamma: Option<f64>) -> Option<RawReading> {
    validate_reading(
        RawKind::AngularVelocity,
        RawReading {
            x: beta?,
            y: gamma?,
            z: alpha?,
            unit: RawUnit::DegPerSec,
        },
    )
}

/// `acceleration` の 3 成分から線形加速度を作る。1 つでも null、または非有限なら値なし。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn linear_from(x: Option<f64>, y: Option<f64>, z: Option<f64>) -> Option<RawReading> {
    validate_reading(
        RawKind::LinearAcceleration,
        RawReading {
            x: x?,
            y: y?,
            z: z?,
            unit: RawUnit::MetersPerSec2,
        },
    )
}

/// `requestPermission()` の解決値。`"granted"` だけ許可。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn permission_outcome(result: Option<&str>) -> Result<(), RawSensorFailure> {
    match result {
        Some("granted") => Ok(()),
        Some("denied") => Err(RawSensorFailure::PermissionDenied),
        _ => Err(RawSensorFailure::Failed),
    }
}

/// `requestPermission()` の reject の例外名。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn permission_error(name: &str) -> RawSensorFailure {
    if name == "NotAllowedError" {
        RawSensorFailure::PermissionDenied
    } else {
        RawSensorFailure::Failed
    }
}

/// 届いた値を、使われている種類（`wanted`）の枠にだけ入れる。停止中の種類に値を残すと、後から `start` した直後の
/// `read` が開始前の値を返すため（古い世代の値を捨てる契約）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn store(wanted: [bool; 2], latest: &mut [Option<RawReading>; 2], v: [Option<RawReading>; 2]) {
    for ((w, l), v) in wanted.into_iter().zip(latest.iter_mut()).zip(v) {
        if w {
            *l = v;
        }
    }
}

/// Web で取れる種類の添字（0 が角速度、1 が線形加速度）。磁場は `None`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn slot(kind: RawKind) -> Option<usize> {
    match kind {
        RawKind::AngularVelocity => Some(0),
        RawKind::LinearAcceleration => Some(1),
        RawKind::MagneticField => None,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebMotionRawSensors, hidden, set_on_visibility};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{angular_from, linear_from, permission_error, permission_outcome, slot, store};
    use crate::contract::{MotionRawSensors, RawKind, RawReading, RawSensorFailure};

    #[derive(Clone, Copy, PartialEq)]
    enum Phase {
        Idle,
        /// `requestPermission()` の応答待ち。
        Pending,
        /// 許可済み。表示中は `devicemotion` を購読する（`listening`）。
        Active,
        /// 許可の拒否・登録の失敗。全種類の `stop` まで `read` が返す。
        Failed(RawSensorFailure),
    }

    /// ページに 1 つの購読。closure は 1 度だけ作り、`start` / `stop` では add/remove だけを行う。
    struct Sub {
        /// 購読を始め直す・止めるたびに進める。許可の応答の再開後に照合する。
        generation: u64,
        phase: Phase,
        /// 種類ごとに `start` 済みか。
        wanted: [bool; 2],
        latest: [Option<RawReading>; 2],
        listening: bool,
        watching_visibility: bool,
        listener: Closure<dyn FnMut(JsValue)>,
        visibility: Closure<dyn FnMut()>,
    }

    thread_local! {
        static SUB: RefCell<Option<Sub>> = const { RefCell::new(None) };
        /// 可視性が変わった後に呼ぶ口（`driver.rs` の DOM 版 effect が読み取りの interval を外す・戻すために入れる）。
        static ON_VISIBILITY: Cell<Option<fn()>> = const { Cell::new(None) };
    }

    pub(crate) fn set_on_visibility(f: fn()) {
        ON_VISIBILITY.set(Some(f));
    }

    pub(crate) fn hidden() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }

    fn get_num(o: &JsValue, key: &str) -> Option<f64> {
        Reflect::get(o, &JsValue::from_str(key)).ok()?.as_f64()
    }

    fn get_obj(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::NULL)
    }

    fn new_sub() -> Sub {
        let listener = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            // 非表示中は保持しない（復帰後に古い値を出さない）。
            let v = if hidden() {
                [None; 2]
            } else {
                let rr = get_obj(&ev, "rotationRate");
                let acc = get_obj(&ev, "acceleration");
                [
                    angular_from(
                        get_num(&rr, "alpha"),
                        get_num(&rr, "beta"),
                        get_num(&rr, "gamma"),
                    ),
                    linear_from(get_num(&acc, "x"), get_num(&acc, "y"), get_num(&acc, "z")),
                ]
            };
            SUB.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    store(s.wanted, &mut s.latest, v);
                }
            });
        });
        let visibility = Closure::<dyn FnMut()>::new(move || {
            let h = hidden();
            SUB.with(|s| {
                let mut s = s.borrow_mut();
                let Some(s) = s.as_mut() else { return };
                if h {
                    detach_motion(s);
                } else if s.phase == Phase::Active
                    && !s.listening
                    && let Err(f) = attach_motion(s)
                {
                    unregister(s);
                    s.phase = Phase::Failed(f);
                }
            });
            // SUB の borrow を落としてから呼ぶ（呼び先が `read` / `start` へ戻りうる）。
            if let Some(f) = ON_VISIBILITY.get() {
                f();
            }
        });
        Sub {
            generation: 0,
            phase: Phase::Idle,
            wanted: [false; 2],
            latest: [None; 2],
            listening: false,
            watching_visibility: false,
            listener,
            visibility,
        }
    }

    fn with_sub<R>(f: impl FnOnce(&mut Sub) -> R) -> R {
        SUB.with(|s| f(s.borrow_mut().get_or_insert_with(new_sub)))
    }

    /// `devicemotion` のリスナーを付ける（冪等）。
    fn attach_motion(s: &mut Sub) -> Result<(), RawSensorFailure> {
        if s.listening {
            return Ok(());
        }
        let w = web_sys::window().ok_or(RawSensorFailure::Failed)?;
        w.add_event_listener_with_callback("devicemotion", s.listener.as_ref().unchecked_ref())
            .map_err(|_| RawSensorFailure::Failed)?;
        s.listening = true;
        Ok(())
    }

    /// `devicemotion` のリスナーを外し、保持値を捨てる（冪等）。visibilitychange の監視は残す。
    fn detach_motion(s: &mut Sub) {
        if std::mem::take(&mut s.listening)
            && let Some(w) = web_sys::window()
        {
            let _ = w.remove_event_listener_with_callback(
                "devicemotion",
                s.listener.as_ref().unchecked_ref(),
            );
        }
        s.latest = [None; 2];
    }

    /// 全リスナーを外し、保持値を捨てる（冪等）。`phase` は呼び出し側が決める。
    fn unregister(s: &mut Sub) {
        detach_motion(s);
        if std::mem::take(&mut s.watching_visibility)
            && let Some(d) = web_sys::window().and_then(|w| w.document())
        {
            let _ = d.remove_event_listener_with_callback(
                "visibilitychange",
                s.visibility.as_ref().unchecked_ref(),
            );
        }
    }

    /// visibilitychange を監視し、表示中なら `devicemotion` も購読する。失敗時は全て外して `Err`。
    fn register(s: &mut Sub) -> Result<(), RawSensorFailure> {
        let d = web_sys::window()
            .and_then(|w| w.document())
            .ok_or(RawSensorFailure::Failed)?;
        d.add_event_listener_with_callback(
            "visibilitychange",
            s.visibility.as_ref().unchecked_ref(),
        )
        .map_err(|_| RawSensorFailure::Failed)?;
        s.watching_visibility = true;
        if !d.hidden()
            && let Err(f) = attach_motion(s)
        {
            unregister(s);
            return Err(f);
        }
        s.phase = Phase::Active;
        Ok(())
    }

    /// `DeviceMotionEvent.requestPermission` を呼ぶ（無ければ `None`）。同期区間で呼ぶこと。
    fn request_permission(w: &web_sys::Window) -> Option<Result<Promise, RawSensorFailure>> {
        let ctor = Reflect::get(w, &JsValue::from_str("DeviceMotionEvent")).ok()?;
        let f = Reflect::get(&ctor, &JsValue::from_str("requestPermission")).ok()?;
        let f: Function = f.dyn_into().ok()?;
        Some(match f.call0(&ctor) {
            Ok(p) => Ok(Promise::resolve(&p)),
            Err(_) => Err(RawSensorFailure::Failed),
        })
    }

    fn get_name(e: &JsValue) -> Option<String> {
        Reflect::get(e, &JsValue::from_str("name"))
            .ok()?
            .as_string()
    }

    /// 許可の応答を待って、まだ同じ世代なら購読する（全種類の `stop` 済みなら何もしない）。
    fn finish_permission(promise: Promise, generation: u64) {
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
                if let Err(f) = outcome.and_then(|()| register(s)) {
                    s.phase = Phase::Failed(f);
                }
            });
        });
    }

    /// 同期の入口の Web 実装。状態はページに 1 つの購読（`SUB`）が持つ（wasm32 は単一スレッドなので `Send + Sync`）。
    pub(crate) struct WebMotionRawSensors;

    impl MotionRawSensors for WebMotionRawSensors {
        fn start(&self, kind: RawKind) -> Result<(), RawSensorFailure> {
            let i = slot(kind).ok_or(RawSensorFailure::UnsupportedOnOs)?;
            let w = web_sys::window().ok_or(RawSensorFailure::UnsupportedOnOs)?;
            let has_api =
                Reflect::has(&w, &JsValue::from_str("DeviceMotionEvent")).unwrap_or(false);
            if !w.is_secure_context() || !has_api {
                return Err(RawSensorFailure::UnsupportedOnOs);
            }
            with_sub(|s| {
                if !matches!(s.phase, Phase::Pending | Phase::Active) {
                    unregister(s);
                    s.generation += 1;
                    match request_permission(&w) {
                        None => register(s)?,
                        Some(Err(f)) => return Err(f),
                        Some(Ok(promise)) => {
                            s.phase = Phase::Pending;
                            finish_permission(promise, s.generation);
                        }
                    }
                }
                // 止まっていた種類は前の値を持たない状態から始める（開始済みへの `start` では消さない）。
                if !std::mem::replace(&mut s.wanted[i], true) {
                    s.latest[i] = None;
                }
                Ok(())
            })
        }

        fn read(&self, kind: RawKind) -> Result<Option<RawReading>, RawSensorFailure> {
            let i = slot(kind).ok_or(RawSensorFailure::UnsupportedOnOs)?;
            let hidden = hidden();
            with_sub(|s| match s.phase {
                _ if !s.wanted[i] => Ok(None),
                Phase::Failed(f) => Err(f),
                Phase::Active if !hidden => Ok(s.latest[i]),
                _ => Ok(None),
            })
        }

        fn stop(&self, kind: RawKind) {
            let Some(i) = slot(kind) else { return };
            with_sub(|s| {
                s.wanted[i] = false;
                s.latest[i] = None;
                if s.wanted == [false; 2] {
                    unregister(s);
                    s.phase = Phase::Idle;
                    s.generation += 1;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angular_maps_axes() {
        let r = angular_from(Some(3.0), Some(1.0), Some(2.0)).unwrap();
        assert_eq!((r.x, r.y, r.z, r.unit), (1.0, 2.0, 3.0, RawUnit::DegPerSec));
    }

    #[test]
    fn linear_maps_axes() {
        let r = linear_from(Some(1.0), Some(2.0), Some(3.0)).unwrap();
        assert_eq!(
            (r.x, r.y, r.z, r.unit),
            (1.0, 2.0, 3.0, RawUnit::MetersPerSec2)
        );
    }

    #[test]
    fn null_or_non_finite_component_is_no_value() {
        assert_eq!(angular_from(None, Some(1.0), Some(1.0)), None);
        assert_eq!(angular_from(Some(1.0), Some(f64::NAN), Some(1.0)), None);
        assert_eq!(linear_from(Some(1.0), None, Some(1.0)), None);
        assert_eq!(linear_from(Some(1.0), Some(1.0), Some(f64::INFINITY)), None);
    }

    #[test]
    fn permission_mapping() {
        assert_eq!(permission_outcome(Some("granted")), Ok(()));
        assert_eq!(
            permission_outcome(Some("denied")),
            Err(RawSensorFailure::PermissionDenied)
        );
        assert_eq!(permission_outcome(None), Err(RawSensorFailure::Failed));
        assert_eq!(
            permission_outcome(Some("prompt")),
            Err(RawSensorFailure::Failed)
        );
        assert_eq!(
            permission_error("NotAllowedError"),
            RawSensorFailure::PermissionDenied
        );
        assert_eq!(permission_error("TypeError"), RawSensorFailure::Failed);
    }

    #[test]
    fn store_skips_kinds_not_started() {
        let a = Some(RawReading {
            x: 1.0,
            y: 2.0,
            z: 3.0,
            unit: RawUnit::DegPerSec,
        });
        let l = Some(RawReading {
            x: 4.0,
            y: 5.0,
            z: 6.0,
            unit: RawUnit::MetersPerSec2,
        });
        let mut latest = [None; 2];
        store([true, false], &mut latest, [a, l]);
        assert_eq!(latest, [a, None]);
        store([true, true], &mut latest, [a, l]);
        assert_eq!(latest, [a, l]);
    }

    #[test]
    fn magnetic_field_has_no_web_slot() {
        assert_eq!(slot(RawKind::AngularVelocity), Some(0));
        assert_eq!(slot(RawKind::LinearAcceleration), Some(1));
        assert_eq!(slot(RawKind::MagneticField), None);
    }
}

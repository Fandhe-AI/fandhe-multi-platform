//! 傾き（`deviceorientation`）の Web 実装（Issue #989、親 #988。#1506 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。購読はページに 1 本で、2 つの入口が同じ値を読む。
//! - 同期の入口 [`WebMotion`]: `driver::platform_tilt_motion()` の wasm32 分岐が返す。`#[fandhe::main]`
//!   （egui の canvas）のアプリが `tilt` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `tilt_ball_effect`（DOM 出力の `mount_with_effect`）が rAF ごとに [`WebMotion`] を読む
//!
//! 返す値の契約は [`crate::Motion`] の doc の「Web（wasm32）」節。
//!
//! # 重力ベクトルへの変換（画面座標: x 右・y 下が正）
//!
//! `DeviceOrientationEvent.beta`/`gamma`（度）から、端末座標の「下向き」ベクトル
//! `(dx, dy) = (cos(beta)·sin(gamma), -sin(beta))`（右・上が正の基底）を求め、
//! `screen.orientation.angle`（0/90/180/270）で `driver::gravity_to_tilt` と同じ表に従って画面基準へ回転してから
//! `tilt = (sx, -sy)` へ写す（`-1.0..=1.0` へクランプ）。横持ちでの向きの正しさは実機でしか確かめられない。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 0 の傾きや古い値を成功として返さない（未受信・非表示は `NoReading`、取れない環境は `Unsupported`）、
//! 二重に購読しない、非表示・`pagehide` でリスナーを外して最後の値を捨て、表示に戻った後の次の `tilt` で付け直す。
//! 守らない: 横持ちの軸（実機確認待ち）、iOS Safari の `requestPermission()`（呼ばないため許可されず、3 秒後に
//! `Unsupported`）、複数タブ、購読の停止（止める入口は持たず、ページの寿命ぶん続く）。

/// 初回の `deviceorientation` が届かないまま `Unsupported` にするまでの猶予（ms）
/// （Firefox デスクトップ・許可されていない iOS Safari のように 1 件も来ない環境向け）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const UNAVAILABLE_TIMEOUT_MS: f64 = 3_000.0;

/// `beta`/`gamma`（度）と `screen.orientation.angle` から画面座標の傾き `(tilt_x, tilt_y)` を求める
/// （モジュール doc の変換式）。どちらかが `None`・非有限値なら `None`（センサ無し・null イベント）。
/// 出力は必ず `-1.0..=1.0` に収まる。未知の `screen_angle` は `0` と同じ扱いにする（`gravity_to_tilt` の
/// 「その他」分岐と同じ判断）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn tilt_from_orientation(
    beta: Option<f64>,
    gamma: Option<f64>,
    screen_angle: i32,
) -> Option<(f32, f32)> {
    let beta = beta.filter(|v| v.is_finite())?;
    let gamma = gamma.filter(|v| v.is_finite())?;
    let b = beta.to_radians();
    let g = gamma.to_radians();
    // 端末座標の「下向き」ベクトル（右・上が正の基底）。
    let dx = (b.cos() * g.sin()) as f32;
    let dy = -(b.sin()) as f32;
    // 画面基準（右方向・上方向）へ回転する（`gravity_to_tilt` と同じ表）。
    let (sx, sy) = match screen_angle {
        90 => (-dy, dx),
        180 => (-dx, -dy),
        270 => (dy, -dx),
        _ => (dx, dy),
    };
    Some((sx.clamp(-1.0, 1.0), (-sy).clamp(-1.0, 1.0)))
}

/// 最後のイベントが残した内容。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Reading {
    /// 最初の値を待っている（購読直後・表示への復帰直後）。起点の時刻（ms）を持つ。
    Waiting(f64),
    /// `beta`/`gamma` が null・非有限値のイベントが届いた・期限までに 1 件も届かなかった。
    Unavailable,
    Live(f32, f32),
}

/// 今 `tilt` が返す値を決める。期限切れの `Waiting` は `Unavailable` へ進める。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn resolve(reading: &mut Reading, now_ms: f64) -> Result<(f32, f32), crate::TiltMotionError> {
    use crate::TiltMotionError;
    if let Reading::Waiting(since) = *reading
        && now_ms - since >= UNAVAILABLE_TIMEOUT_MS
    {
        *reading = Reading::Unavailable;
    }
    match *reading {
        Reading::Live(x, y) => Ok((x, y)),
        Reading::Waiting(_) => Err(TiltMotionError::NoReading),
        Reading::Unavailable => Err(TiltMotionError::Unsupported("motion")),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebMotion, start_raf_loop};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use js_sys::Reflect;
    use wasm_bindgen::prelude::*;

    use super::{Reading, resolve, tilt_from_orientation};
    use crate::{Motion, TiltMotionError};

    type EventClosure = Closure<dyn FnMut(web_sys::Event)>;

    /// ページに 1 つの購読。closure は 1 度だけ作り、ページの寿命ぶん保持する（add/remove だけを行う）。
    struct Sub {
        reading: Reading,
        /// `deviceorientation` を購読中か（非表示・`pagehide` で外し、次の `tilt` が付け直す）。
        listening: bool,
        /// `pagehide` から `pageshow` までの間か（`pagehide` の時点では `document.hidden` がまだ false のことがある）。
        page_hidden: bool,
        orientation: EventClosure,
        _lifecycle: EventClosure,
    }

    thread_local! {
        /// `None` は未初期化。`Some(None)` は取れない環境（API 無し・非 secure context・単調時計無し・登録の失敗）。
        static SUB: RefCell<Option<Option<Sub>>> = const { RefCell::new(None) };
    }

    fn now_ms() -> Option<f64> {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
    }

    fn screen_angle() -> i32 {
        web_sys::window()
            .and_then(|w| w.screen().ok())
            .and_then(|s| s.orientation().angle().ok())
            .map(|a| a as i32)
            .unwrap_or(0)
    }

    fn with_live<R>(f: impl FnOnce(&mut Sub) -> R) -> Option<R> {
        SUB.with(|s| s.borrow_mut().as_mut()?.as_mut().map(f))
    }

    /// `deviceorientation` を付け、最初の値を待つ状態にする（冪等）。
    fn attach(s: &mut Sub) -> Result<(), ()> {
        if s.listening {
            return Ok(());
        }
        let w = web_sys::window().ok_or(())?;
        let now = now_ms().ok_or(())?;
        w.add_event_listener_with_callback(
            "deviceorientation",
            s.orientation.as_ref().unchecked_ref(),
        )
        .map_err(|_| ())?;
        s.listening = true;
        s.reading = Reading::Waiting(now);
        Ok(())
    }

    /// `deviceorientation` を外し、最後の値を捨てる（冪等）。
    fn detach(s: &mut Sub) {
        if std::mem::take(&mut s.listening)
            && let Some(w) = web_sys::window()
        {
            let _ = w.remove_event_listener_with_callback(
                "deviceorientation",
                s.orientation.as_ref().unchecked_ref(),
            );
        }
        s.reading = Reading::Unavailable;
    }

    fn hidden() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }

    /// 購読を作る。取れない環境は `None`。
    fn init() -> Option<Sub> {
        let w = web_sys::window()?;
        let has_api = Reflect::get(&w, &JsValue::from_str("DeviceOrientationEvent"))
            .is_ok_and(|v| v.is_function());
        if !w.is_secure_context() || !has_api {
            return None;
        }
        now_ms()?;
        let orientation = Closure::<dyn FnMut(web_sys::Event)>::new(|ev: web_sys::Event| {
            let ev: web_sys::DeviceOrientationEvent = ev.unchecked_into();
            let r = match tilt_from_orientation(ev.beta(), ev.gamma(), screen_angle()) {
                Some((x, y)) => Reading::Live(x, y),
                None => Reading::Unavailable,
            };
            with_live(|s| {
                if s.listening {
                    s.reading = r;
                }
            });
        });
        // 非表示で外す。付け直しは次の `tilt`（画面の rAF・アプリの呼び出し）が行う。
        let lifecycle = Closure::<dyn FnMut(web_sys::Event)>::new(|ev: web_sys::Event| {
            let kind = ev.type_();
            with_live(|s| {
                match kind.as_str() {
                    "pagehide" => s.page_hidden = true,
                    "pageshow" => s.page_hidden = false,
                    _ => {}
                }
                if s.page_hidden || hidden() {
                    detach(s);
                }
            });
        });
        let d = w.document()?;
        let f: js_sys::Function = lifecycle
            .as_ref()
            .unchecked_ref::<js_sys::Function>()
            .clone();
        let f = &f;
        let ok = d
            .add_event_listener_with_callback("visibilitychange", f)
            .is_ok()
            && w.add_event_listener_with_callback("pagehide", f).is_ok()
            && w.add_event_listener_with_callback("pageshow", f).is_ok();
        let s = Sub {
            reading: Reading::Unavailable,
            listening: false,
            page_hidden: false,
            orientation,
            _lifecycle: lifecycle,
        };
        if !ok {
            // 付けた分は外す（取れない環境として扱う。外せなかった登録が呼ばれても落ちないよう closure は保持する）。
            let _ = d.remove_event_listener_with_callback("visibilitychange", f);
            let _ = w.remove_event_listener_with_callback("pagehide", f);
            let _ = w.remove_event_listener_with_callback("pageshow", f);
            std::mem::forget(s);
            return None;
        }
        Some(s)
    }

    type FrameClosureHolder = std::rc::Rc<RefCell<Option<Closure<dyn FnMut(f64)>>>>;

    fn schedule_next(holder: &FrameClosureHolder) {
        if let (Some(w), Some(c)) = (web_sys::window(), holder.borrow().as_ref())
            && let Err(err) = w.request_animation_frame(c.as_ref().unchecked_ref())
        {
            web_sys::console::error_1(&err);
        }
    }

    /// `requestAnimationFrame` の自己再スケジュールで `tick(タイムスタンプ ms)` を呼び続ける。`tick` が `false` を返したら止める
    /// （`fandhe-cap-gamepad` の `web.rs` と同じ組み方）。
    // ponytail: 止めた後も closure 1 個（自己参照）がページ寿命ぶん残る。実行中の closure を drop できないため。
    // マウントの作り直しが多い画面で問題になったら、止めるときに `setTimeout(0)` で手放す形へ上げる。
    pub(crate) fn start_raf_loop(mut tick: impl FnMut(f64) -> bool + 'static) {
        let holder: FrameClosureHolder = std::rc::Rc::new(RefCell::new(None));
        let inner = holder.clone();
        *holder.borrow_mut() = Some(Closure::new(move |ts_ms: f64| {
            if tick(ts_ms) {
                schedule_next(&inner);
            }
        }));
        schedule_next(&holder);
    }

    /// 同期の入口の Web 実装。状態はページに 1 つの購読（`SUB`）が持つ（wasm32 は単一スレッドなので `Send + Sync`）。
    pub(crate) struct WebMotion;

    impl Motion for WebMotion {
        fn tilt(&self) -> Result<(f32, f32), TiltMotionError> {
            SUB.with(|cell| {
                let mut cell = cell.borrow_mut();
                let Some(s) = cell.get_or_insert_with(init) else {
                    return Err(TiltMotionError::Unsupported("motion"));
                };
                if !s.listening {
                    if s.page_hidden || hidden() {
                        return Err(TiltMotionError::NoReading);
                    }
                    attach(s).map_err(|()| TiltMotionError::Unsupported("motion"))?;
                }
                let now = now_ms().ok_or(TiltMotionError::Unsupported("motion"))?;
                resolve(&mut s.reading, now)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TiltMotionError;

    const EPS: f32 = 1e-4;

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < EPS, "{a} !~= {b}");
    }

    #[test]
    fn waiting_turns_unsupported_only_after_timeout() {
        let mut r = Reading::Waiting(1_000.0);
        assert_eq!(resolve(&mut r, 3_999.0), Err(TiltMotionError::NoReading));
        assert_eq!(
            resolve(&mut r, 4_000.0),
            Err(TiltMotionError::Unsupported("motion"))
        );
        assert_eq!(r, Reading::Unavailable);
        // 値が届いた後は途絶えても失敗にしない。
        let mut r = Reading::Live(0.5, -0.5);
        assert_eq!(resolve(&mut r, 1e9), Ok((0.5, -0.5)));
    }

    #[test]
    fn flat_is_zero_and_upright_tilts_down() {
        let (x, y) = tilt_from_orientation(Some(0.0), Some(0.0), 0).unwrap();
        approx(x, 0.0);
        approx(y, 0.0);
        let (x, y) = tilt_from_orientation(Some(90.0), Some(0.0), 0).unwrap();
        approx(x, 0.0);
        approx(y, 1.0);
    }

    #[test]
    fn gamma_tilts_horizontally() {
        let (x, _) = tilt_from_orientation(Some(0.0), Some(90.0), 0).unwrap();
        approx(x, 1.0);
        let (x, _) = tilt_from_orientation(Some(0.0), Some(-30.0), 0).unwrap();
        assert!(x < 0.0);
    }

    #[test]
    fn missing_or_non_finite_is_none() {
        assert_eq!(tilt_from_orientation(None, Some(0.0), 0), None);
        assert_eq!(tilt_from_orientation(Some(0.0), None, 0), None);
        assert_eq!(tilt_from_orientation(Some(f64::NAN), Some(0.0), 0), None);
        assert_eq!(
            tilt_from_orientation(Some(0.0), Some(f64::INFINITY), 0),
            None
        );
    }

    #[test]
    fn rotation_table_matches_gravity_to_tilt_signs() {
        // beta 90（立てた端末）: 回転なしは下、90° は右、180° は上、270° は左（`gravity_to_tilt` の表と同じ符号）。
        let at = |angle| tilt_from_orientation(Some(90.0), Some(0.0), angle).unwrap();
        let (x, y) = at(0);
        approx(x, 0.0);
        approx(y, 1.0);
        let (x, y) = at(90);
        approx(x, 1.0);
        approx(y, 0.0);
        let (x, y) = at(180);
        approx(x, 0.0);
        approx(y, -1.0);
        let (x, y) = at(270);
        approx(x, -1.0);
        approx(y, 0.0);
        // 未知の角度は 0 と同じ。
        assert_eq!(at(45), at(0));
    }

    #[test]
    fn output_is_always_clamped() {
        for b in [-180.0, -90.0, 0.0, 45.0, 90.0, 180.0] {
            for g in [-90.0, -45.0, 0.0, 45.0, 90.0] {
                let (x, y) = tilt_from_orientation(Some(b), Some(g), 0).unwrap();
                assert!((-1.0..=1.0).contains(&x) && (-1.0..=1.0).contains(&y));
            }
        }
    }
}

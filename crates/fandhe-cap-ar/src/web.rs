//! AR 表示の Web 実装（親 #90、Issue #309。#1520 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。WebXR のセッションはページに 1 本で、2 つの入口が同じものを読む。
//! - 同期の入口 `WebAr`: `driver::platform_ar()` の wasm32 分岐が返す。`#[fandhe::main]`（egui の canvas）のアプリが
//!   `start` / `read` / `stop` を呼ぶ。`dom-overlay` の root は `document.body`
//! - 画面側: `driver` の wasm32 版 `ar_show_effect`（DOM 出力の `mount_with_effect`）が `start_on` でマウント先を root にして
//!   始め、`setInterval(READ_INTERVAL)` で `WebAr` を読む。値なしの期限とブラウザ側の終了の反映は driver が行う
//!
//! `ar-camera-view` の Web も同じ実装（映像はブラウザが合成するので `read_frame` は既定の `None`）。
//! 期限の追跡（`WaitTracker`）は driver が `fandhe-device` から使う。
//!
//! # 方式（WebXR `immersive-ar`）
//!
//! - egui の canvas とは結ばない。`dom-overlay` の root をカメラ映像の上に重ねる。XR 用の WebGL は DOM に挿さない専用の
//!   `<canvas>` に作り、描画はしない（UA が透明な層として合成する）。要求する機能は `dom-overlay`（optional）だけ
//! - `requestSession` は利用者の操作の同期区間（transient activation）で呼ぶ
//! - XR の rAF は最新の姿勢と受信時刻（`performance.now()`）を書くだけ。`read` が受信から [`STALE_MS`] を超えた値と、
//!   非表示中の値を捨てる
//! - 水平面は数えない（`horizontal_planes` は常に `None`。0 枚と出さない）
//! - `NotSupportedError` は利用者の拒否でも起きるため `isSessionSupported` で分ける
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: `NotAvailable` の位置・0 枚という嘘の値を出さない、二重に開始しない、停止・失敗・マウント破棄の全経路で
//! セッション（カメラ）を終える、開始中に起きた停止で届いたセッションを即終える、古い世代の完了の破棄、
//! ブラウザ側の終了（戻る操作）は失敗でなく待機へ戻す。
//! 守らない: 許可ダイアログの応答待ちの期限、`NotSupportedError` が拒否か非対応かの判別の限界、`dom-overlay` が
//! 許されない環境（画面が映像の下に隠れる。戻る操作で待機へ戻る）、姿勢（回転）・平面検出・hit-test、複数タブ、
//! 同じページの複数の利用者（セッションは 1 本なので、片方の `stop` が他方も止める）、表示の遅れ
//! （最大 `READ_INTERVAL` + フレーム周期）。
//!
//! 位置・例外の message は DOM・ログへ出さない（security.md A09）。

use crate::contract::{ArFailure, ArReading, LimitedReason, Tracking, checked_reading};

/// 受信から経過してよい上限（ms）。超えた値は「途絶」として値なし扱いにする
/// （compass-heading の Web 実装と同じ値）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const STALE_MS: f64 = 2000.0;

/// `getViewerPose` の結果から状態を作る。`None`（姿勢なし）は追跡不能、`emulatedPosition` は制限付き。
/// 位置の検証は `checked_reading` に任せ、不正なら値なし。水平面は数えない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn reading_from_pose(pose: Option<([f64; 3], bool)>) -> Option<ArReading> {
    match pose {
        None => checked_reading(Tracking::NotAvailable, [0.0; 3], None),
        Some((p, true)) => checked_reading(Tracking::Limited(LimitedReason::Other), p, None),
        Some((p, false)) => checked_reading(Tracking::Normal, p, None),
    }
}

/// `requestSession` の reject を失敗種別へ。`supported` は `isSessionSupported('immersive-ar')`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn classify_request_error(name: &str, supported: Option<bool>) -> ArFailure {
    match (name, supported) {
        ("SecurityError", _) => ArFailure::PermissionDenied,
        // WebXR では利用者の拒否も NotSupportedError になる。判定不能は非対応側（偽の拒否にしない）。
        ("NotSupportedError", Some(true)) => ArFailure::PermissionDenied,
        ("NotSupportedError", _) => ArFailure::Unsupported,
        _ => ArFailure::Failed,
    }
}

/// 保持値（状態と受信時刻 ms）から、今 `read` が返す値を決める。非表示中・[`STALE_MS`] を超えた値は捨てる。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn fresh(latest: Option<(ArReading, f64)>, hidden: bool, now_ms: f64) -> Option<ArReading> {
    if hidden {
        return None;
    }
    latest
        .filter(|(_, at)| now_ms - at <= STALE_MS)
        .map(|(r, _)| r)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebAr, screen_signals, start_on};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{classify_request_error, fresh, reading_from_pose};
    use crate::contract::{ArFailure, ArReading, ArSample, ArTracking};

    #[derive(Clone, Copy, PartialEq)]
    enum Phase {
        Idle,
        /// `requestSession` の待ちから、XR 用の WebGL 層と基準空間の用意まで。
        Starting,
        Running,
        /// 開始の失敗。次の `start` か `stop` まで `read` が返す。
        Failed(ArFailure),
    }

    /// ページに 1 本のセッション。closure は 1 度だけ作り、開始・停止では add/remove だけを行う。
    struct Session {
        /// 開始・停止・ブラウザ側の終了のたびに進める。await の再開後に照合する。
        generation: u64,
        phase: Phase,
        /// `XRSession`。リスナーを登録済みのときだけ `Some`。
        xr: Option<JsValue>,
        ref_space: Option<JsValue>,
        raf: Option<f64>,
        latest: Option<(ArReading, f64)>,
        /// セッションが可視へ戻った回数（DOM 出力の画面が値なしの期限の起点を引き直す）。
        resumed: u64,
        /// ブラウザ側で終わった回数（DOM 出力の画面が待機へ戻す）。
        ended: u64,
        frame_cb: Closure<dyn FnMut(f64, JsValue)>,
        on_end: Closure<dyn FnMut()>,
        on_visibility: Closure<dyn FnMut()>,
    }

    thread_local! {
        static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    }

    fn key(s: &str) -> JsValue {
        JsValue::from_str(s)
    }

    fn get(o: &JsValue, k: &str) -> JsValue {
        Reflect::get(o, &key(k)).unwrap_or(JsValue::UNDEFINED)
    }

    fn call(o: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f: Function = get(o, method).dyn_into()?;
        f.apply(o, &args.iter().collect::<Array>())
    }

    fn name_of(e: &JsValue) -> String {
        get(e, "name").as_string().unwrap_or_default()
    }

    fn now_ms() -> Option<f64> {
        web_sys::window()?.performance().map(|p| p.now())
    }

    fn doc_hidden() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }

    /// ページが非表示か、セッションの `visibilityState` が `visible` でない。
    fn hidden_in(s: &Session) -> bool {
        doc_hidden()
            || s.xr.as_ref().is_some_and(|xr| {
                get(xr, "visibilityState").as_string().as_deref() != Some("visible")
            })
    }

    /// 終了の Promise の reject（終了済みの `InvalidStateError` 等）は握りつぶす。
    fn end_session(xr: &JsValue) {
        if let Ok(p) = call(xr, "end", &[])
            && let Ok(p) = p.dyn_into::<Promise>()
        {
            wasm_bindgen_futures::spawn_local(async move {
                let _ = JsFuture::from(p).await;
            });
        }
    }

    fn with_session<R>(f: impl FnOnce(&mut Session) -> R) -> R {
        SESSION.with(|s| f(s.borrow_mut().get_or_insert_with(new_session)))
    }

    /// 開始中で、同じ世代のままか（await の再開後に結果を採用してよいか）。
    fn current(s: &Session, generation: u64) -> bool {
        s.generation == generation && s.phase == Phase::Starting
    }

    /// 通知・rAF を外し、保持値を捨てる（冪等）。`end` が真ならセッションも終える。
    /// リスナーを先に外すので、自分の `end()` が終了の通知を起こさない。
    fn teardown(s: &mut Session, end: bool) {
        if let Some(xr) = s.xr.take() {
            let t: &web_sys::EventTarget = xr.unchecked_ref();
            let _ = t.remove_event_listener_with_callback("end", s.on_end.as_ref().unchecked_ref());
            let _ = t.remove_event_listener_with_callback(
                "visibilitychange",
                s.on_visibility.as_ref().unchecked_ref(),
            );
            if let Some(h) = s.raf {
                let _ = call(&xr, "cancelAnimationFrame", &[JsValue::from_f64(h)]);
            }
            if end {
                end_session(&xr);
            }
        }
        s.raf = None;
        s.ref_space = None;
        s.latest = None;
    }

    /// 止めて待機へ戻し、世代を進める（開始中の完了を捨てる）。
    fn reset(s: &mut Session, end: bool) {
        teardown(s, end);
        s.phase = Phase::Idle;
        s.generation += 1;
    }

    fn new_session() -> Session {
        let frame_cb = Closure::<dyn FnMut(f64, JsValue)>::new(move |_t: f64, frame: JsValue| {
            let at = now_ms();
            with_session(|s| {
                let (Some(xr), Some(rs)) = (s.xr.clone(), s.ref_space.clone()) else {
                    return;
                };
                let pose = call(&frame, "getViewerPose", &[rs]).unwrap_or(JsValue::NULL);
                let parsed = if pose.is_null() || pose.is_undefined() {
                    None
                } else {
                    let pos = get(&get(&pose, "transform"), "position");
                    let n = |k: &str| get(&pos, k).as_f64().unwrap_or(f64::NAN);
                    let emulated = get(&pose, "emulatedPosition").as_bool().unwrap_or(false);
                    Some(([n("x"), n("y"), n("z")], emulated))
                };
                s.latest = reading_from_pose(parsed).zip(at);
                s.raf = call(&xr, "requestAnimationFrame", &[s.frame_cb.as_ref().clone()])
                    .ok()
                    .and_then(|h| h.as_f64());
            });
        });
        let on_end = Closure::<dyn FnMut()>::new(move || {
            // セッションは既に終了済みなので end() は呼ばない。
            with_session(|s| {
                if s.xr.is_some() {
                    reset(s, false);
                    s.ended += 1;
                }
            });
        });
        let on_visibility = Closure::<dyn FnMut()>::new(move || {
            with_session(|s| {
                if hidden_in(s) {
                    s.latest = None;
                } else {
                    s.resumed += 1;
                }
            });
        });
        Session {
            generation: 0,
            phase: Phase::Idle,
            xr: None,
            ref_space: None,
            raf: None,
            latest: None,
            resumed: 0,
            ended: 0,
            frame_cb,
            on_end,
            on_visibility,
        }
    }

    /// `requestSession` を呼ぶ。同期区間で呼ぶこと。前提（secure context・`navigator.xr`）が
    /// 無ければ `Err(Unsupported)`。例外の送出は `Failed`。
    fn request_session(root: Option<JsValue>) -> Result<(Promise, JsValue), ArFailure> {
        let w = web_sys::window().ok_or(ArFailure::Unsupported)?;
        if !w.is_secure_context() {
            return Err(ArFailure::Unsupported);
        }
        let xr = get(&get(&w, "navigator"), "xr");
        if xr.is_undefined() || xr.is_null() {
            return Err(ArFailure::Unsupported);
        }
        let opts = Object::new();
        let _ = Reflect::set(
            &opts,
            &key("optionalFeatures"),
            &Array::of1(&key("dom-overlay")),
        );
        // root が取れなければ domOverlay を付けない（optional なので開始はできる）。
        if let Some(root) = root {
            let o = Object::new();
            let _ = Reflect::set(&o, &key("root"), &root);
            let _ = Reflect::set(&opts, &key("domOverlay"), &o);
        }
        let p = call(&xr, "requestSession", &[key("immersive-ar"), opts.into()])
            .map_err(|_| ArFailure::Failed)?;
        let p = p.dyn_into::<Promise>().map_err(|_| ArFailure::Failed)?;
        Ok((p, xr))
    }

    async fn is_supported(xr: &JsValue) -> Option<bool> {
        let p: Promise = call(xr, "isSessionSupported", &[key("immersive-ar")])
            .ok()?
            .dyn_into()
            .ok()?;
        JsFuture::from(p).await.ok()?.as_bool()
    }

    /// 登録済みのセッションに描画先・基準空間・rAF を用意する。
    /// 待ちの再開後に世代が外れていたら、後片付けは外した側が済ませているので何もせず `Ok`。
    async fn setup(xr_session: &JsValue, generation: u64) -> Result<(), ArFailure> {
        let w = web_sys::window().ok_or(ArFailure::Failed)?;
        // 単調時計が無ければ受信時刻を付けられない（値が届いても常に値なしになる）。
        w.performance().ok_or(ArFailure::Failed)?;
        // 描画はしない。XR の要件を満たすためだけの WebGL（DOM には挿さない）。
        let canvas = w
            .document()
            .and_then(|d| d.create_element("canvas").ok())
            .ok_or(ArFailure::Failed)?;
        let attrs = Object::new();
        let _ = Reflect::set(&attrs, &key("xrCompatible"), &JsValue::TRUE);
        let gl = call(&canvas, "getContext", &[key("webgl2"), attrs.into()])
            .map_err(|_| ArFailure::Failed)?;
        if gl.is_null() || gl.is_undefined() {
            return Err(ArFailure::Failed);
        }
        let ctor: Function = get(&w, "XRWebGLLayer")
            .dyn_into()
            .map_err(|_| ArFailure::Failed)?;
        let layer = Reflect::construct(&ctor, &Array::of2(xr_session, &gl))
            .map_err(|_| ArFailure::Failed)?;
        let state = Object::new();
        let _ = Reflect::set(&state, &key("baseLayer"), &layer);
        call(xr_session, "updateRenderState", &[state.into()]).map_err(|_| ArFailure::Failed)?;
        let rs_promise: Promise = call(xr_session, "requestReferenceSpace", &[key("local")])
            .map_err(|_| ArFailure::Failed)?
            .dyn_into()
            .map_err(|_| ArFailure::Failed)?;
        let rs = JsFuture::from(rs_promise)
            .await
            .map_err(|_| ArFailure::Failed)?;
        with_session(|s| {
            // 再開後: 停止・ブラウザ側の終了が先に来ていないか。
            if !current(s, generation) {
                return Ok(());
            }
            s.ref_space = Some(rs);
            s.raf = call(
                xr_session,
                "requestAnimationFrame",
                &[s.frame_cb.as_ref().clone()],
            )
            .map_err(|_| ArFailure::Failed)?
            .as_f64();
            s.phase = Phase::Running;
            Ok(())
        })
    }

    /// `requestSession` の完了を待ち、まだ同じ世代なら登録して用意する（停止済みなら受け取ったセッションを終える）。
    async fn finish_start(promise: Promise, xr: JsValue, generation: u64) {
        let xr_session = match JsFuture::from(promise).await {
            Ok(v) => v,
            Err(err) => {
                let name = name_of(&err);
                let supported = if name == "NotSupportedError" {
                    is_supported(&xr).await
                } else {
                    None
                };
                with_session(|s| {
                    if current(s, generation) {
                        s.phase = Phase::Failed(classify_request_error(&name, supported));
                    }
                });
                return;
            }
        };
        // 登録から保存までの間に届く通知を落とさないため、照合・登録・保存を同じ borrow の中で行う。
        let registered = with_session(|s| {
            if !current(s, generation) {
                return false;
            }
            let t: &web_sys::EventTarget = xr_session.unchecked_ref();
            let _ = t.add_event_listener_with_callback("end", s.on_end.as_ref().unchecked_ref());
            let _ = t.add_event_listener_with_callback(
                "visibilitychange",
                s.on_visibility.as_ref().unchecked_ref(),
            );
            s.xr = Some(xr_session.clone());
            true
        });
        if !registered {
            // 待ち中に停止が起きた。受け取ったセッション（カメラ）を残さない。
            end_session(&xr_session);
            return;
        }
        if let Err(f) = setup(&xr_session, generation).await {
            with_session(|s| {
                if current(s, generation) {
                    // 登録済みなので teardown がセッションを終える。
                    teardown(s, true);
                    s.phase = Phase::Failed(f);
                }
            });
        }
    }

    /// `root` を `dom-overlay` の root にして始める（`None` なら `dom-overlay` を付けない）。利用者の操作の
    /// 同期区間で呼ぶこと。動作中・開始中なら何もしない。前回の失敗はここで捨てる。
    pub(crate) fn start_on(root: Option<JsValue>) -> Result<(), ArFailure> {
        let generation = with_session(|s| {
            if matches!(s.phase, Phase::Starting | Phase::Running) {
                return None;
            }
            reset(s, true);
            Some(s.generation)
        });
        let Some(generation) = generation else {
            return Ok(());
        };
        let (promise, xr) = request_session(root)?;
        with_session(|s| s.phase = Phase::Starting);
        wasm_bindgen_futures::spawn_local(finish_start(promise, xr, generation));
        Ok(())
    }

    /// DOM 出力の画面の tick が使う値: 非表示か・可視へ戻った回数・ブラウザ側で終わった回数。
    pub(crate) fn screen_signals() -> (bool, u64, u64) {
        with_session(|s| (hidden_in(s), s.resumed, s.ended))
    }

    /// 同期の入口の Web 実装。状態はページに 1 本のセッション（`SESSION`）が持つ（wasm32 は単一スレッドなので `Send + Sync`）。
    pub(crate) struct WebAr;

    impl ArTracking for WebAr {
        fn start(&self) -> Result<(), ArFailure> {
            let body = web_sys::window()
                .map(|w| get(&get(&w, "document"), "body"))
                .filter(|b| !b.is_null() && !b.is_undefined());
            start_on(body)
        }

        fn read(&self) -> Result<ArSample, ArFailure> {
            let now = now_ms();
            with_session(|s| match s.phase {
                Phase::Idle => Ok(ArSample::Waiting),
                Phase::Starting => Ok(ArSample::AwaitingPermission),
                Phase::Failed(f) => Err(f),
                Phase::Running => {
                    let now = now.ok_or(ArFailure::Failed)?;
                    let v = fresh(s.latest, hidden_in(s), now);
                    if v.is_none() {
                        s.latest = None;
                    }
                    Ok(v.map_or(ArSample::Waiting, ArSample::Reading))
                }
            })
        }

        fn stop(&self) {
            with_session(|s| reset(s, true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> ArReading {
        reading_from_pose(Some(([0.0; 3], false))).unwrap()
    }

    #[test]
    fn pose_mapping() {
        let none = reading_from_pose(None).unwrap();
        assert_eq!(none.tracking, Tracking::NotAvailable);
        assert_eq!(none.position, None);
        let lim = reading_from_pose(Some(([1.0, 2.0, 3.0], true))).unwrap();
        assert_eq!(lim.tracking, Tracking::Limited(LimitedReason::Other));
        assert_eq!(lim.position, Some([1.0, 2.0, 3.0]));
        for p in [[f64::NAN, 0.0, 0.0], [0.0, 1001.0, 0.0]] {
            assert_eq!(reading_from_pose(Some((p, false))), None);
        }
        assert_eq!(r().horizontal_planes, None);
    }

    #[test]
    fn request_error_mapping() {
        use ArFailure::*;
        assert_eq!(
            classify_request_error("SecurityError", None),
            PermissionDenied
        );
        assert_eq!(
            classify_request_error("NotSupportedError", Some(false)),
            Unsupported
        );
        assert_eq!(
            classify_request_error("NotSupportedError", Some(true)),
            PermissionDenied
        );
        assert_eq!(
            classify_request_error("NotSupportedError", None),
            Unsupported
        );
        assert_eq!(classify_request_error("AbortError", Some(true)), Failed);
    }

    #[test]
    fn fresh_drops_hidden_and_stale_values() {
        let latest = Some((r(), 0.0));
        assert_eq!(fresh(latest, false, STALE_MS), Some(r()));
        // 途絶: 古い値は出さない。
        assert_eq!(fresh(latest, false, STALE_MS + 1.0), None);
        // 非表示中は値を出さない。
        assert_eq!(fresh(latest, true, 1.0), None);
        assert_eq!(fresh(None, false, 1.0), None);
    }
}

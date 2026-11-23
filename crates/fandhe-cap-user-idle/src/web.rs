//! 無操作時間の Web 実装（親 #125、Issue #632。#1507 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。検知 1 本（[`open`] / [`begin`] / [`stop`]）を
//! 2 つの入口が使う。
//! - 同期の入口 [`WebUserIdle`]: `driver::platform_web_user_idle()` が返す。購読はページに 1 本
//! - 画面側: `driver` の wasm32 版 `user_idle_show_effect`（DOM 出力の `mount_with_effect`）がマウントごとに 1 本持つ
//!
//! # 方式
//!
//! Idle Detection API を `js_sys::Reflect` で呼ぶ（web-sys に stable feature が無い）。
//!
//! - 押下に続く同期区間（transient activation の内）で `IdleDetector.requestPermission()`
//! - 許可後に `new IdleDetector()`、`change` の購読、`start({ threshold, signal })`
//! - bfcache 復帰では許可済みのため `start` だけをやり直す（`begin` の `request_permission` が偽）
//!
//! 経過秒は取れないので数えて代用しない（操作中 / 離席中と画面ロックだけを出す）。`start()` には呼び出しを
//! 起点に 10 秒の期限を置き、期限切れ・拒否・null や未知の状態は失敗にする（「操作中」に畳まない）。
//! 検知の id は開くたびに新しく振り、閉じた id へ後から届いた許可・開始の結果は捨てる（#1527 と同じ照合）。
//!
//! 在席状態・画面ロック・例外の `message` は console にも DOM にも出さない（security.md A09）。

use std::time::Duration;

use crate::contract::{ScreenLock, UserPresence, WebIdleReading};
use crate::error::UserIdleError;

/// `start()` の呼び出しを起点にした期限（ms）。許可ダイアログの待ちは含めない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const START_TIMEOUT_MS: i32 = 10_000;

/// 検知の失敗の種類。画面は種類ごとに固定文言を出し、同期の入口は [`UserIdleError`] へ畳む。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) enum Failure {
    /// 非 secure context・`IdleDetector` が無い。
    Unsupported,
    /// 許可されない（`denied`・`NotAllowedError`）。
    PermissionDenied,
    /// 開始の失敗（その他の拒否・例外）。
    Start,
    /// `start()` の期限切れ。
    Timeout,
    /// 状態が読めない（null・未知の値）。
    Read,
}

impl Failure {
    /// 同期の入口の失敗へ写す。
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn error(self) -> UserIdleError {
        match self {
            Failure::Unsupported => UserIdleError::Unsupported,
            Failure::PermissionDenied => UserIdleError::PermissionDenied,
            Failure::Start | Failure::Timeout | Failure::Read => UserIdleError::Internal,
        }
    }
}

/// 検知 1 本への通知。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) enum Notice {
    /// `start()` が解決し、状態を読めた。
    Started(WebIdleReading),
    /// `change` が届いた（`start()` の解決より先に届くこともある）。
    Changed(WebIdleReading),
    /// 失敗した。検知は閉じている。
    Failed(Failure),
}

/// 同期の入口 [`WebUserIdle`] が使うしきい値。Idle Detection の下限（60 秒）。
/// DOM 出力の画面は表示の文言と同じ値（画面の `IDLE_THRESHOLD`）を `driver.rs` から渡す（画面への参照は driver だけ、§8.1）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) const WEB_THRESHOLD: Duration = Duration::from_secs(60);

/// `start` に渡すしきい値（ms）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn threshold_ms(t: Duration) -> f64 {
    t.as_millis() as f64
}

/// `requestPermission()` の結果文字列を写す。granted 以外を成功に畳まない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn permission_outcome(v: Option<&str>) -> Result<(), Failure> {
    match v {
        Some("granted") => Ok(()),
        Some("denied") => Err(Failure::PermissionDenied),
        _ => Err(Failure::Start),
    }
}

/// DOM 例外の `name` を失敗へ写す（全呼び出し箇所で本関数に集約する）。`message` は受け取らない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn failure_from_error_name(name: &str) -> Failure {
    match name {
        "NotAllowedError" => Failure::PermissionDenied,
        _ => Failure::Start,
    }
}

/// `userState` / `screenState` を写す。null・未知値・片方欠けは `None`（呼び出し側で失敗にする）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn reading_from(user: Option<&str>, screen: Option<&str>) -> Option<WebIdleReading> {
    let user = match user? {
        "active" => UserPresence::Active,
        "idle" => UserPresence::Idle,
        _ => return None,
    };
    let screen = match screen? {
        "locked" => ScreenLock::Locked,
        "unlocked" => ScreenLock::Unlocked,
        _ => return None,
    };
    Some(WebIdleReading { user, screen })
}

#[cfg(target_arch = "wasm32")]
pub use browser::WebUserIdle;
#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin, open, stop};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::time::Duration;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{
        Failure, Notice, START_TIMEOUT_MS, WEB_THRESHOLD, failure_from_error_name,
        permission_outcome, reading_from, threshold_ms,
    };
    use crate::contract::WebIdleReading;
    use crate::error::UserIdleError;

    /// 通知先。第 1 引数は検知の id。
    pub(crate) type OnNotice = Rc<dyn Fn(u64, Notice)>;
    type PageListener = Closure<dyn FnMut(web_sys::Event)>;

    /// 検知 1 本の資源。閉じるとき abort・`change` 解除・`clearTimeout` を行う。
    struct Session {
        on: OnNotice,
        /// `start({ threshold })` に渡す値。
        threshold: Duration,
        detector: Option<JsValue>,
        controller: Option<web_sys::AbortController>,
        start_timer: Option<i32>,
        on_change: Closure<dyn FnMut()>,
        on_timeout: Closure<dyn FnMut()>,
    }

    thread_local! {
        static SESSIONS: RefCell<HashMap<u64, Session>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn error_name(e: &JsValue) -> String {
        get(e, "name").as_string().unwrap_or_default()
    }

    /// `IdleDetector` コンストラクタ。非 secure context・非対応では `None`。
    fn detector_ctor() -> Option<Function> {
        let w = web_sys::window()?;
        if !w.is_secure_context() {
            return None;
        }
        get(&w, "IdleDetector").dyn_into::<Function>().ok()
    }

    fn read_states(detector: &JsValue) -> Option<WebIdleReading> {
        reading_from(
            get(detector, "userState").as_string().as_deref(),
            get(detector, "screenState").as_string().as_deref(),
        )
    }

    fn clear_timer(handle: i32) {
        if let Some(w) = web_sys::window() {
            w.clear_timeout_with_handle(handle);
        }
    }

    fn with<R>(id: u64, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        SESSIONS.with(|m| m.borrow_mut().get_mut(&id).map(f))
    }

    fn alive(id: u64) -> bool {
        SESSIONS.with(|m| m.borrow().contains_key(&id))
    }

    /// 資源を外して登録表から消す。通知先を返す（呼び出し側が借用の外で呼ぶ）。
    fn close(id: u64) -> Option<OnNotice> {
        let mut s = SESSIONS.with(|m| m.borrow_mut().remove(&id))?;
        if let Some(c) = s.controller.take() {
            c.abort();
        }
        if let Some(d) = s.detector.take()
            && let Some(t) = d.dyn_ref::<web_sys::EventTarget>()
        {
            let _ = t.remove_event_listener_with_callback(
                "change",
                s.on_change.as_ref().unchecked_ref(),
            );
        }
        if let Some(h) = s.start_timer.take() {
            clear_timer(h);
        }
        Some(s.on)
    }

    /// 検知を閉じる（冪等）。通知はしない。
    pub(crate) fn stop(id: u64) {
        close(id);
    }

    /// 閉じてから失敗を 1 回届ける（状態の確定を通知より先に行う、契約表 2・3）。
    fn fail(id: u64, f: Failure) {
        if let Some(on) = close(id) {
            on(id, Notice::Failed(f));
        }
    }

    fn notify(id: u64, n: Notice) {
        if let Some(on) = with(id, |s| s.on.clone()) {
            on(id, n);
        }
    }

    /// 検知の枠を作って id を返す。資源はまだ確保しない（[`begin`] で始める）。`threshold` は Web の下限 60 秒以上。
    pub(crate) fn open(on: OnNotice, threshold: Duration) -> u64 {
        let id = NEXT_ID.with(|n| n.replace(n.get() + 1));
        let on_change = Closure::<dyn FnMut()>::new(move || {
            let Some((Some(detector), timer)) =
                with(id, |s| (s.detector.clone(), s.start_timer.take()))
            else {
                return;
            };
            if let Some(h) = timer {
                clear_timer(h);
            }
            match read_states(&detector) {
                Some(r) => notify(id, Notice::Changed(r)),
                None => fail(id, Failure::Read),
            }
        });
        let on_timeout = Closure::<dyn FnMut()>::new(move || {
            // 発火済みのハンドルは clear しない。未確定（タイマーが残っている）ときだけ失敗にする。
            if with(id, |s| s.start_timer.take().is_some()) == Some(true) {
                fail(id, Failure::Timeout);
            }
        });
        SESSIONS.with(|m| {
            m.borrow_mut().insert(
                id,
                Session {
                    on,
                    threshold,
                    detector: None,
                    controller: None,
                    start_timer: None,
                    on_change,
                    on_timeout,
                },
            )
        });
        id
    }

    /// 検知を始める。`request_permission` が真なら同期区間で `requestPermission()` を呼んでから開始する。
    /// 結果は [`open`] に渡した通知先へ届く（同期に届くこともある）。
    pub(crate) fn begin(id: u64, request_permission: bool) {
        if request_permission {
            request_permission_then_start(id);
        } else {
            begin_start(id);
        }
    }

    /// `new IdleDetector()`・`change` の購読・`start()`。確保した資源はすべて `Session` に置き、失敗時は `close` で外す。
    fn begin_start(id: u64) {
        let Some(ctor) = detector_ctor() else {
            return fail(id, Failure::Unsupported);
        };
        let detector = match Reflect::construct(&ctor, &Array::new()) {
            Ok(d) => d,
            Err(e) => return fail(id, failure_from_error_name(&error_name(&e))),
        };
        let Ok(controller) = web_sys::AbortController::new() else {
            return fail(id, Failure::Start);
        };
        let registered = with(id, |s| {
            let t = detector.dyn_ref::<web_sys::EventTarget>()?;
            if t.add_event_listener_with_callback("change", s.on_change.as_ref().unchecked_ref())
                .is_err()
            {
                return None;
            }
            s.detector = Some(detector.clone());
            s.controller = Some(controller.clone());
            Some(s.threshold)
        });
        let threshold = match registered {
            // 閉じられていた（停止済み）。何も確定しない。
            None => return,
            Some(None) => return fail(id, Failure::Start),
            Some(Some(t)) => t,
        };
        let opts = Object::new();
        let _ = Reflect::set(
            &opts,
            &JsValue::from_str("threshold"),
            &JsValue::from_f64(threshold_ms(threshold)),
        );
        let _ = Reflect::set(
            &opts,
            &JsValue::from_str("signal"),
            &controller.signal().into(),
        );
        let promise = match get(&detector, "start").dyn_into::<Function>() {
            Ok(f) => match f.call1(&detector, &opts) {
                Ok(p) => p.dyn_into::<Promise>().ok(),
                Err(e) => return fail(id, failure_from_error_name(&error_name(&e))),
            },
            Err(_) => None,
        };
        let Some(promise) = promise else {
            return fail(id, Failure::Start);
        };
        let timer = web_sys::window().and_then(|w| {
            with(id, |s| {
                w.set_timeout_with_callback_and_timeout_and_arguments_0(
                    s.on_timeout.as_ref().unchecked_ref(),
                    START_TIMEOUT_MS,
                )
                .ok()
            })
            .flatten()
        });
        match timer {
            Some(h) => {
                with(id, |s| s.start_timer = Some(h));
            }
            None => return fail(id, Failure::Start),
        }
        wasm_bindgen_futures::spawn_local(async move {
            let result = JsFuture::from(promise).await;
            // 閉じた検知の結果（abort 由来の AbortError を含む）は捨てる。
            if !alive(id) {
                return;
            }
            match result {
                Ok(_) => {
                    let detector = with(id, |s| {
                        if let Some(h) = s.start_timer.take() {
                            clear_timer(h);
                        }
                        s.detector.clone()
                    })
                    .flatten();
                    match detector.as_ref().and_then(read_states) {
                        Some(r) => notify(id, Notice::Started(r)),
                        None => fail(id, Failure::Read),
                    }
                }
                Err(e) => fail(id, failure_from_error_name(&error_name(&e))),
            }
        });
    }

    /// `requestPermission()` を同期区間で呼び、許可後に開始する。
    fn request_permission_then_start(id: u64) {
        let Some(ctor) = detector_ctor() else {
            return fail(id, Failure::Unsupported);
        };
        let Ok(f) = get(&ctor, "requestPermission").dyn_into::<Function>() else {
            return fail(id, Failure::Unsupported);
        };
        let promise = match f.call0(&ctor) {
            Ok(p) => p.dyn_into::<Promise>().ok(),
            Err(e) => return fail(id, failure_from_error_name(&error_name(&e))),
        };
        let Some(promise) = promise else {
            return fail(id, Failure::Start);
        };
        wasm_bindgen_futures::spawn_local(async move {
            let result = JsFuture::from(promise).await;
            if !alive(id) {
                return;
            }
            let outcome = match result {
                Ok(v) => permission_outcome(v.as_string().as_deref()),
                Err(e) => Err(failure_from_error_name(&error_name(&e))),
            };
            match outcome {
                Ok(()) => begin_start(id),
                Err(f) => fail(id, f),
            }
        });
    }

    // ---- 同期の入口（ページに 1 本）-------------------------------------------------------

    /// ページの値。
    #[derive(Clone, Copy)]
    enum Value {
        /// 開始前・開始待ち・最初の `change` の前・停止後・`pagehide` 後。
        None,
        Reading(WebIdleReading),
        /// `stop` までそのまま。
        Failed(UserIdleError),
    }

    struct Page {
        /// `start` を受け付けて `stop` されていない。
        active: bool,
        /// この `start` で検知の開始が一度でも確定した（許可済み）。確定前に `pagehide` が来たら `active` を外し、
        /// 復帰で許可を求めずに始めない（次の利用者操作で許可の要求からやり直す）。
        started: bool,
        sub: Option<u64>,
        value: Value,
        /// ページに 1 組の `pagehide` / `pageshow`（ページの寿命の間だけ持つ）。
        listeners: Option<[PageListener; 2]>,
    }

    thread_local! {
        static PAGE: RefCell<Page> = const {
            RefCell::new(Page { active: false, started: false, sub: None, value: Value::None, listeners: None })
        };
    }

    fn page_notice(id: u64, n: Notice) {
        PAGE.with(|p| {
            let mut p = p.borrow_mut();
            if p.sub != Some(id) {
                return;
            }
            match n {
                Notice::Started(r) => {
                    p.started = true;
                    p.value = Value::Reading(r);
                }
                Notice::Changed(r) => p.value = Value::Reading(r),
                Notice::Failed(f) => {
                    p.sub = None;
                    p.value = Value::Failed(f.error());
                }
            }
        });
        // `#[fandhe::main]` の画面は入力が無いと描画しない。値を書いた後に次フレームを起こす（契約表 4）。
        fandhe_runtime::request_repaint();
    }

    /// 検知を開いてから id を記録し、その後で始める（同期に届く失敗も照合できるように）。
    fn page_begin(request_permission: bool) {
        let id = open(Rc::new(page_notice), WEB_THRESHOLD);
        PAGE.with(|p| p.borrow_mut().sub = Some(id));
        begin(id, request_permission);
    }

    fn on_page_event(ev: web_sys::Event) {
        if !ev.is_trusted() {
            return;
        }
        if ev.type_() == "pagehide" {
            let sub = PAGE.with(|p| {
                let mut p = p.borrow_mut();
                let sub = p.sub.take();
                if sub.is_some() {
                    p.value = Value::None;
                    // 開始の確定前（許可待ちを含む）に離れた。許可済みとして再開しない。
                    if !p.started {
                        p.active = false;
                    }
                }
                sub
            });
            if let Some(id) = sub {
                stop(id);
            }
            return;
        }
        let persisted = ev
            .dyn_ref::<web_sys::PageTransitionEvent>()
            .is_some_and(|e| e.persisted());
        let resume = persisted
            && PAGE.with(|p| {
                let p = p.borrow();
                p.active && p.started && p.sub.is_none() && !matches!(p.value, Value::Failed(_))
            });
        if resume {
            page_begin(false);
        }
    }

    /// `pagehide` / `pageshow` を 1 回だけ付ける。付けられなければ bfcache の扱いは諦める（検知は続く）。
    fn ensure_page_listeners() {
        if PAGE.with(|p| p.borrow().listeners.is_some()) {
            return;
        }
        let Some(win) = web_sys::window() else {
            return;
        };
        let closures = [(); 2].map(|()| PageListener::new(on_page_event));
        for (c, ty) in closures.iter().zip(["pagehide", "pageshow"]) {
            let _ = win.add_event_listener_with_callback(ty, c.as_ref().unchecked_ref());
        }
        PAGE.with(|p| p.borrow_mut().listeners = Some(closures));
    }

    /// wasm32 の無操作検知の同期の入口（`contract` の「Web（wasm32）」）。購読はページに 1 本。
    #[derive(Debug, Clone, Copy, Default)]
    pub struct WebUserIdle;

    impl WebUserIdle {
        /// 検知を始める。押下に続く同期区間で呼ぶ（`requestPermission()` に transient activation が要る）。
        /// 非対応は `Err(Unsupported)`。開始済み・開始中・失敗後（`stop` まで）は何もしない。
        pub fn start(&self) -> Result<(), UserIdleError> {
            if detector_ctor().is_none() {
                return Err(UserIdleError::Unsupported);
            }
            let first = PAGE.with(|p| {
                let mut p = p.borrow_mut();
                let first = !std::mem::replace(&mut p.active, true);
                if first {
                    p.started = false;
                }
                first
            });
            if first {
                ensure_page_listeners();
                page_begin(true);
            }
            Ok(())
        }

        /// 今の値。開始前・開始待ち・最初の `change` の前・停止後は `Ok(None)`。失敗は `stop` までそのまま。
        pub fn read(&self) -> Result<Option<WebIdleReading>, UserIdleError> {
            PAGE.with(|p| match p.borrow().value {
                Value::None => Ok(None),
                Value::Reading(r) => Ok(Some(r)),
                Value::Failed(e) => Err(e),
            })
        }

        /// 検知を止める（abort・リスナー解除・`clearTimeout`）。以後の `read` は `Ok(None)`。
        pub fn stop(&self) {
            let sub = PAGE.with(|p| {
                let mut p = p.borrow_mut();
                p.active = false;
                p.value = Value::None;
                p.sub.take()
            });
            if let Some(id) = sub {
                stop(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_is_web_minimum_or_more() {
        assert_eq!(threshold_ms(WEB_THRESHOLD), 60_000.0);
    }

    #[test]
    fn permission_outcome_never_fakes_success() {
        assert_eq!(permission_outcome(Some("granted")), Ok(()));
        assert_eq!(
            permission_outcome(Some("denied")),
            Err(Failure::PermissionDenied)
        );
        for v in [None, Some("prompt"), Some("")] {
            assert_eq!(permission_outcome(v), Err(Failure::Start));
        }
    }

    #[test]
    fn error_name_mapping() {
        assert_eq!(
            failure_from_error_name("NotAllowedError"),
            Failure::PermissionDenied
        );
        for n in ["TypeError", "AbortError", "SecurityError", ""] {
            assert_eq!(failure_from_error_name(n), Failure::Start);
        }
    }

    #[test]
    fn failure_to_error() {
        assert_eq!(Failure::Unsupported.error(), UserIdleError::Unsupported);
        assert_eq!(
            Failure::PermissionDenied.error(),
            UserIdleError::PermissionDenied
        );
        for f in [Failure::Start, Failure::Timeout, Failure::Read] {
            assert_eq!(f.error(), UserIdleError::Internal);
        }
    }

    #[test]
    fn reading_maps_known_values_only() {
        let r = |u, s| reading_from(Some(u), Some(s));
        assert_eq!(
            r("active", "unlocked"),
            Some(WebIdleReading {
                user: UserPresence::Active,
                screen: ScreenLock::Unlocked
            })
        );
        assert_eq!(
            r("idle", "locked"),
            Some(WebIdleReading {
                user: UserPresence::Idle,
                screen: ScreenLock::Locked
            })
        );
        assert_eq!(reading_from(None, Some("locked")), None);
        assert_eq!(reading_from(Some("active"), None), None);
        assert_eq!(r("away", "locked"), None);
        assert_eq!(r("active", "dim"), None);
    }
}

//! スリープ・ロックの通知の Web 実装（親 #167、Issue #1063。#1507 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。検知 1 本（[`open`] / [`begin`] / [`stop`]）を
//! 2 つの入口が使う。
//! - [`WebSleepLockEvents`]: `driver::platform_sleep_lock_events()` の wasm32 分岐が返す [`SleepLockEvents`] の実装。
//!   `#[fandhe::main]`（egui の canvas）のアプリが使う。購読ごとに検知を 1 本持つ
//! - 画面側: `driver` の wasm32 版 `sleep_lock_events_show_effect`（DOM 出力の `mount_with_effect`）がマウントごとに 1 本持つ
//!
//! # 方式
//!
//! Idle Detection API を `js_sys::Reflect` で呼ぶ（web-sys に stable feature が無い）。`screenState`（`locked` /
//! `unlocked`）を `change` ごとに読み直し、同じ検知で直前に読んだ値との違いだけをロック・解除とする（`change` は
//! `userState` の変化でも届くため。`contract` の「方式」）。
//!
//! - 押下に続く同期区間（transient activation の内）で `IdleDetector.requestPermission()`
//! - 許可後に `new IdleDetector()`、`change` の購読、`start({ threshold, signal })`
//! - [`WebSleepLockEvents`] の購読は `pagehide` で検知を閉じ、bfcache 復帰（`persisted`）で許可を求めずに `start` だけを
//!   やり直す（直前の値は捨てる）。DOM 出力の画面は `pagehide` で止め、自動で再開しない（`driver` 側）
//!
//! `start()` には呼び出しを起点に 10 秒の期限を置く。検知の id は開くたびに新しく振り、閉じた id へ後から届いた
//! 許可・開始の結果と `change` は捨てる（#1527 と同じ照合）。
//!
//! ロック状態・例外の `message` は console にも DOM にも出さない（security.md A09）。

use crate::contract::{EventSupport, LockState, SleepLockEvent};

/// `start()` の呼び出しを起点にした期限（ms）。許可ダイアログの待ちは含めない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const START_TIMEOUT_MS: i32 = 10_000;

/// 検知の失敗の種類。DOM 出力の画面は種類ごとに出し分け、[`SleepLockEvents`] の購読は区別せず `Failed` にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) enum Failure {
    /// 非 secure context・`IdleDetector` が無い。
    Unsupported,
    /// 許可されない（`denied`・`NotAllowedError`）。
    PermissionDenied,
    /// その他の拒否・例外・期限切れ・開始時に状態が読めない。
    Failed,
}

/// 検知 1 本への通知。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) enum Notice {
    /// `start()` が解決し、ロック状態を読めた（以後の差の基準になる）。
    Started(LockState),
    /// 開始後に `change` が届いた。`lock` は読み直した値（`None` は読めない）、`event` は直前の値との差。
    Changed {
        lock: Option<LockState>,
        event: Option<SleepLockEvent>,
    },
    /// 開始できなかった。検知は閉じている。
    Failed(Failure),
}

/// 使える環境（secure context かつ `IdleDetector` あり）から対応を作る。ロック・解除とロック状態だけ。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn support_from(available: bool) -> EventSupport {
    if !available {
        return EventSupport::NONE;
    }
    let mut events = [false; 6];
    events[SleepLockEvent::Locked.index()] = true;
    events[SleepLockEvent::Unlocked.index()] = true;
    EventSupport {
        events,
        lock: true,
        screen: false,
    }
}

/// `start` に渡すしきい値（ms）。Idle Detection の下限。使うのは `screenState` だけで、在席の判定には使わない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const THRESHOLD_MS: f64 = 60_000.0;

/// `requestPermission()` の結果文字列を写す。granted 以外を成功に畳まない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn permission_outcome(v: Option<&str>) -> Result<(), Failure> {
    match v {
        Some("granted") => Ok(()),
        Some("denied") => Err(Failure::PermissionDenied),
        _ => Err(Failure::Failed),
    }
}

/// DOM 例外の `name` を失敗へ写す（全呼び出し箇所で本関数に集約する）。`message` は受け取らない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn failure_from_error_name(name: &str) -> Failure {
    match name {
        "NotAllowedError" => Failure::PermissionDenied,
        _ => Failure::Failed,
    }
}

#[cfg(target_arch = "wasm32")]
pub use browser::WebSleepLockEvents;
#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin, open, stop};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{
        Failure, Notice, START_TIMEOUT_MS, THRESHOLD_MS, failure_from_error_name,
        permission_outcome, support_from,
    };
    use crate::contract::{
        CurrentState, EventSupport, LockState, OnSignal, Signal, SleepLockEvents,
        SubscriptionGuard, event_from_lock_transition, lock_state_from_idle_screen_state,
    };
    use crate::error::SleepLockEventsError;

    /// 通知先。第 1 引数は検知の id。
    pub(crate) type OnNotice = Rc<dyn Fn(u64, Notice)>;
    type PageListener = Closure<dyn FnMut(web_sys::Event)>;

    /// 検知 1 本の資源。閉じるとき abort・`change` 解除・`clearTimeout` を行う。
    struct Session {
        on: OnNotice,
        detector: Option<JsValue>,
        controller: Option<web_sys::AbortController>,
        start_timer: Option<i32>,
        /// `start()` が解決した。解決前の `change` は基準を置くだけで出来事にしない。
        started: bool,
        /// 同じ検知で最後に読んだ `screenState`。出来事の判定にだけ使う。
        prev: Option<LockState>,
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

    fn read_lock(detector: &JsValue) -> Option<LockState> {
        lock_state_from_idle_screen_state(get(detector, "screenState").as_string().as_deref())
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

    /// 開始済みの検知の今のロック状態。開始前・閉じた・null や未知の値は `None`。
    fn current_lock(id: u64) -> Option<LockState> {
        with(id, |s| s.started.then(|| s.detector.clone()).flatten())
            .flatten()
            .as_ref()
            .and_then(read_lock)
    }

    /// 検知の枠を作って id を返す。資源はまだ確保しない（[`begin`] で始める）。
    pub(crate) fn open(on: OnNotice) -> u64 {
        let id = NEXT_ID.with(|n| n.replace(n.get() + 1));
        let on_change = Closure::<dyn FnMut()>::new(move || {
            let Some(Some((detector, started))) =
                with(id, |s| s.detector.clone().map(|d| (d, s.started)))
            else {
                return;
            };
            let now = read_lock(&detector);
            let event = with(id, |s| {
                let event = now.and_then(|n| event_from_lock_transition(s.prev, n));
                // None（読めない）は基準を捨てる。次に読めた値は基準になるだけ。
                s.prev = now;
                event
            })
            .flatten();
            // 開始の解決前は基準を置くだけで、出来事にも表示にもしない。
            if started {
                notify(id, Notice::Changed { lock: now, event });
            }
        });
        let on_timeout = Closure::<dyn FnMut()>::new(move || {
            // 発火済みのハンドルは clear しない。未確定（タイマーが残っている）ときだけ失敗にする。
            if with(id, |s| s.start_timer.take().is_some()) == Some(true) {
                fail(id, Failure::Failed);
            }
        });
        SESSIONS.with(|m| {
            m.borrow_mut().insert(
                id,
                Session {
                    on,
                    detector: None,
                    controller: None,
                    start_timer: None,
                    started: false,
                    prev: None,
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
            return fail(id, Failure::Failed);
        };
        // `change` は `start()` より前に登録する。
        let registered = with(id, |s| {
            let Some(t) = detector.dyn_ref::<web_sys::EventTarget>() else {
                return false;
            };
            if t.add_event_listener_with_callback("change", s.on_change.as_ref().unchecked_ref())
                .is_err()
            {
                return false;
            }
            s.detector = Some(detector.clone());
            s.controller = Some(controller.clone());
            true
        });
        match registered {
            // 閉じられていた（停止済み）。何も確定しない。
            None => return,
            Some(false) => return fail(id, Failure::Failed),
            Some(true) => {}
        }
        let opts = Object::new();
        let _ = Reflect::set(
            &opts,
            &JsValue::from_str("threshold"),
            &JsValue::from_f64(THRESHOLD_MS),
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
            return fail(id, Failure::Failed);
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
            None => return fail(id, Failure::Failed),
        }
        wasm_bindgen_futures::spawn_local(async move {
            let result = JsFuture::from(promise).await;
            // 閉じた検知の結果（abort 由来の AbortError・期限切れの後の解決を含む）は捨てる。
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
                    let Some(now) = detector.as_ref().and_then(read_lock) else {
                        return fail(id, Failure::Failed);
                    };
                    with(id, |s| {
                        s.started = true;
                        s.prev = Some(now);
                    });
                    notify(id, Notice::Started(now));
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
            return fail(id, Failure::Failed);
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

    // ---- SleepLockEvents の購読（`#[fandhe::main]` の Web）-------------------------------------

    /// 購読 1 件。検知は `pagehide` で閉じ、bfcache 復帰で開き直すため、購読より短く生きる。
    struct Sub {
        on: OnSignal,
        /// 今の検知の id。`pagehide` の後・失敗の後は `None`。
        session: Option<u64>,
        /// 失敗を届けた。以後は開き直さない（guard の drop まで）。
        failed: bool,
        /// 開始が一度でも確定した（許可済み）。確定前（許可待ちを含む）に `pagehide` が来たら、許可を求めずに
        /// 再開できないため失敗で閉じる。
        started: bool,
    }

    thread_local! {
        static SUBS: RefCell<HashMap<u64, Sub>> = RefCell::new(HashMap::new());
        static NEXT_SUB: Cell<u64> = const { Cell::new(1) };
        /// ページに 1 組の `pagehide` / `pageshow`（ページの寿命の間だけ持つ）。
        static PAGE: RefCell<Option<[PageListener; 2]>> = const { RefCell::new(None) };
    }

    fn sub_notice(sub: u64, session: u64, n: Notice) {
        // 外: 今の購読に届いたか。内: 通知先へ渡す合図（開始の確定・出来事を伴わない変化は無い）。
        let matched = SUBS.with(|m| {
            let mut m = m.borrow_mut();
            let s = m.get_mut(&sub).filter(|s| s.session == Some(session))?;
            let signal = match n {
                Notice::Started(_) => {
                    s.started = true;
                    None
                }
                Notice::Changed { event: None, .. } => None,
                Notice::Changed { event: Some(e), .. } => Some(Signal::Event(e)),
                Notice::Failed(_) => {
                    s.session = None;
                    s.failed = true;
                    Some(Signal::Failed)
                }
            };
            Some(signal.map(|sig| (s.on.clone(), sig)))
        });
        let Some(deliver) = matched else {
            return;
        };
        if let Some((on, signal)) = deliver {
            on(signal);
        }
        // `#[fandhe::main]` の画面は入力が無いと描画しない。合図が無くても `read_current` の値は変わるため、
        // 今の購読に届いた通知ではすべて次フレームを起こす（契約表 4）。
        fandhe_runtime::request_repaint();
    }

    /// 検知を開いてから id を記録し、その後で始める（同期に届く失敗も照合できるように）。
    fn sub_begin(sub: u64, request_permission: bool) {
        let session = open(Rc::new(move |id, n| sub_notice(sub, id, n)));
        let recorded = SUBS.with(|m| {
            m.borrow_mut()
                .get_mut(&sub)
                .map(|s| s.session = Some(session))
                .is_some()
        });
        if recorded {
            begin(session, request_permission);
        } else {
            stop(session);
        }
    }

    fn on_page_event(ev: web_sys::Event) {
        if !ev.is_trusted() {
            return;
        }
        if ev.type_() == "pagehide" {
            let (sessions, unstarted): (Vec<u64>, Vec<OnSignal>) = SUBS.with(|m| {
                let mut sessions = Vec::new();
                let mut unstarted = Vec::new();
                for s in m.borrow_mut().values_mut() {
                    let Some(id) = s.session.take() else {
                        continue;
                    };
                    sessions.push(id);
                    // 開始の確定前に離れた。復帰で許可を求めずに始めず、失敗を 1 回届けて閉じる。
                    if !s.started {
                        s.failed = true;
                        unstarted.push(s.on.clone());
                    }
                }
                (sessions, unstarted)
            });
            sessions.into_iter().for_each(stop);
            if !unstarted.is_empty() {
                unstarted.iter().for_each(|on| on(Signal::Failed));
                fandhe_runtime::request_repaint();
            }
            return;
        }
        let persisted = ev
            .dyn_ref::<web_sys::PageTransitionEvent>()
            .is_some_and(|e| e.persisted());
        if !persisted {
            return;
        }
        let resume: Vec<u64> = SUBS.with(|m| {
            m.borrow()
                .iter()
                .filter(|(_, s)| s.session.is_none() && !s.failed)
                .map(|(id, _)| *id)
                .collect()
        });
        for sub in resume {
            sub_begin(sub, false);
        }
    }

    /// `pagehide` / `pageshow` を 1 回だけ付ける。付けられなければ bfcache の扱いは諦める（検知は続く）。
    fn ensure_page_listeners() {
        if PAGE.with(|p| p.borrow().is_some()) {
            return;
        }
        let Some(win) = web_sys::window() else {
            return;
        };
        let closures = [(); 2].map(|()| PageListener::new(on_page_event));
        for (c, ty) in closures.iter().zip(["pagehide", "pageshow"]) {
            let _ = win.add_event_listener_with_callback(ty, c.as_ref().unchecked_ref());
        }
        PAGE.with(|p| *p.borrow_mut() = Some(closures));
    }

    /// 購読の id だけを持つ guard（`Send`）。drop で検知を閉じ、以後の通知を捨てる。
    struct WebGuard(u64);

    impl SubscriptionGuard for WebGuard {}

    impl Drop for WebGuard {
        fn drop(&mut self) {
            let session = SUBS
                .with(|m| m.borrow_mut().remove(&self.0))
                .and_then(|s| s.session);
            if let Some(id) = session {
                stop(id);
            }
        }
    }

    /// wasm32 の [`SleepLockEvents`] 実装（`contract` の「Web（wasm32）」）。
    pub struct WebSleepLockEvents;

    impl SleepLockEvents for WebSleepLockEvents {
        fn support(&self) -> EventSupport {
            support_from(detector_ctor().is_some())
        }

        /// 呼び出しの同期区間で `requestPermission()` を呼ぶ（押下に続く区間で呼ぶこと）。`Ok` は開始の受付で、
        /// 許可されない・拒否・期限切れは [`Signal::Failed`] で 1 回届く。
        fn start(
            &self,
            on_signal: OnSignal,
        ) -> Result<Box<dyn SubscriptionGuard>, SleepLockEventsError> {
            if detector_ctor().is_none() {
                return Err(SleepLockEventsError::Unsupported("sleep_lock_events"));
            }
            ensure_page_listeners();
            let sub = NEXT_SUB.with(|n| n.replace(n.get() + 1));
            SUBS.with(|m| {
                m.borrow_mut().insert(
                    sub,
                    Sub {
                        on: on_signal,
                        session: None,
                        failed: false,
                        started: false,
                    },
                )
            });
            // guard を先に作り、同期に届く失敗の後でも drop で片付くようにする。
            let guard = Box::new(WebGuard(sub));
            sub_begin(sub, true);
            Ok(guard)
        }

        fn read_current(&self) -> Result<CurrentState, SleepLockEventsError> {
            if detector_ctor().is_none() {
                return Err(SleepLockEventsError::Unsupported("sleep_lock_events"));
            }
            let sessions: Vec<u64> =
                SUBS.with(|m| m.borrow().values().filter_map(|s| s.session).collect());
            let lock = sessions
                .into_iter()
                .find_map(current_lock)
                .unwrap_or(LockState::Unknown);
            Ok(CurrentState {
                lock: Some(lock),
                screen: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_only_lock_when_available() {
        let s = support_from(true);
        assert_eq!(s.events, [false, false, false, false, true, true]);
        assert!(s.lock && !s.screen);
        assert_eq!(support_from(false), EventSupport::NONE);
    }

    #[test]
    fn permission_outcome_never_fakes_success() {
        assert_eq!(permission_outcome(Some("granted")), Ok(()));
        assert_eq!(
            permission_outcome(Some("denied")),
            Err(Failure::PermissionDenied)
        );
        for v in [None, Some("prompt"), Some("")] {
            assert_eq!(permission_outcome(v), Err(Failure::Failed));
        }
    }

    #[test]
    fn error_name_mapping() {
        assert_eq!(
            failure_from_error_name("NotAllowedError"),
            Failure::PermissionDenied
        );
        for n in ["TypeError", "AbortError", "SecurityError", ""] {
            assert_eq!(failure_from_error_name(n), Failure::Failed);
        }
    }
}

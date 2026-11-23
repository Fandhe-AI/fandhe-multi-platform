//! アプリの前面・背面・凍結の Web 実装（親 #178、Issue #896。#1507 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ購読の仕組み（[`subscribe`]）を使う。
//! - 同期の入口 [`WebAppLifecycle`]: `driver::platform_app_lifecycle()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが `start` / `read_current` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `app_lifecycle_show_effect`（DOM 出力の `mount_with_effect`）がマウントごとに 1 本購読する
//!
//! # 方式
//!
//! | 出来事 | 通知 | 受け口 | 対応 |
//! |---|---|---|---|
//! | 操作の対象になった / 外れた | `focus` / `blur` | window | 常に |
//! | 見えなくなった / 見えるようになった | `visibilitychange`（届いた時点の `visibilityState` で分ける） | document | 常に |
//! | 凍結 / 凍結から戻った | `freeze` / `resume` | document | `onfreeze` があるとき（Chromium 系）だけ |
//! | キャッシュから戻った | `pageshow`（`persisted` が真のとき） | window | 常に |
//!
//! 今の状態は `document.hasFocus()` と `visibilityState` から読み直し、読めない値を「前面」「見えている」へ畳まない。
//! `isTrusted` が偽の出来事（ページ内スクリプトの偽装）は数えない。bfcache 中もリスナーを保つ（`pagehide` で外さない）。
//!
//! 購読は id で持ち、`OnSignal`（`Send + Sync`）は wasm32 の単一スレッドの登録表（`SUBS`）に置く。リスナーの
//! クロージャは発火のたびに登録表を見直し、外した後に届いた通知は捨てる。通知先は登録表を借りていない状態で呼ぶ。
//! 守る範囲 / 守らない範囲は `contract.rs` の「Web（wasm32）」を参照。例外・ブラウザの値は console にも DOM にも
//! 出さない（security.md A09）。

use crate::contract::{ActiveState, CurrentState, EventSupport, LifecycleEvent, VisibilityState};
use crate::error::AppLifecycleError;

/// 出来事を取れる環境か（DOM の有無と freeze の有無）から対応を作る。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn support_from(has_dom: bool, has_freeze: bool) -> EventSupport {
    let mut events = [has_dom; 7];
    events[LifecycleEvent::Frozen.index()] = has_dom && has_freeze;
    events[LifecycleEvent::Unfrozen.index()] = has_dom && has_freeze;
    EventSupport {
        events,
        active: has_dom,
        visible: has_dom,
    }
}

/// DOM の通知を出来事へ写す。`trusted` が偽、未知の種類、出来事にならない値は `None`。
/// `window_target` は `focus` / `blur` の対象が window かどうか。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn event_from_dom(
    kind: &str,
    trusted: bool,
    window_target: bool,
    persisted: Option<bool>,
    visibility: Option<&str>,
) -> Option<LifecycleEvent> {
    if !trusted {
        return None;
    }
    match kind {
        "focus" if window_target => Some(LifecycleEvent::Activated),
        "blur" if window_target => Some(LifecycleEvent::Deactivated),
        "freeze" => Some(LifecycleEvent::Frozen),
        "resume" => Some(LifecycleEvent::Unfrozen),
        "pageshow" if persisted == Some(true) => Some(LifecycleEvent::RestoredFromCache),
        "visibilitychange" => match visibility {
            Some("hidden") => Some(LifecycleEvent::Hidden),
            Some("visible") => Some(LifecycleEvent::Shown),
            _ => None,
        },
        _ => None,
    }
}

/// 今の状態へ写す。`hasFocus` の例外（`Err`）・`visibility` が文字列でない（`None`）は読み取りの失敗。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn current_from_dom(
    has_focus: Result<bool, ()>,
    visibility: Option<&str>,
) -> Result<CurrentState, AppLifecycleError> {
    let fail = AppLifecycleError::Internal("app_lifecycle read");
    let active = match has_focus.map_err(|()| fail)? {
        true => ActiveState::Active,
        false => ActiveState::Inactive,
    };
    let visible = match visibility.ok_or(fail)? {
        "visible" => VisibilityState::Visible,
        "hidden" => VisibilityState::Hidden,
        _ => VisibilityState::Unknown,
    };
    Ok(CurrentState {
        active: Some(active),
        visible: Some(visible),
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebAppLifecycle, read_current, subscribe, support, unsubscribe};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::Reflect;
    use wasm_bindgen::prelude::*;

    use super::{current_from_dom, event_from_dom, support_from};
    use crate::contract::{
        AppLifecycle, CurrentState, EventSupport, LifecycleEvent, OnSignal, Signal,
        SubscriptionGuard,
    };
    use crate::error::AppLifecycleError;

    /// 購読 1 本。`registered` の全リスナーが同じ `closure` を指す。
    struct Sub {
        closure: Closure<dyn FnMut(web_sys::Event)>,
        registered: Vec<(web_sys::EventTarget, &'static str)>,
    }

    thread_local! {
        static SUBS: RefCell<HashMap<u64, Sub>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    fn document() -> Option<web_sys::Document> {
        web_sys::window().and_then(|w| w.document())
    }

    fn visibility_state(doc: &web_sys::Document) -> Option<String> {
        Reflect::get(doc, &JsValue::from_str("visibilityState"))
            .ok()
            .and_then(|v| v.as_string())
    }

    fn has_freeze(doc: &web_sys::Document) -> bool {
        Reflect::has(doc, &JsValue::from_str("onfreeze")).unwrap_or(false)
    }

    fn remove_listeners(sub: &Sub) {
        for (t, ty) in &sub.registered {
            let _ = t.remove_event_listener_with_callback(ty, sub.closure.as_ref().unchecked_ref());
        }
    }

    pub(crate) fn support() -> EventSupport {
        let doc = document();
        support_from(doc.is_some(), doc.as_ref().is_some_and(has_freeze))
    }

    pub(crate) fn read_current() -> Result<CurrentState, AppLifecycleError> {
        let doc = document().ok_or(AppLifecycleError::Unsupported("app_lifecycle"))?;
        current_from_dom(
            doc.has_focus().map_err(|_| ()),
            visibility_state(&doc).as_deref(),
        )
    }

    /// リスナーを付けて購読の id を返す（同期で完了する）。`on_event` は購読中に届いた出来事ごとに呼ぶ。
    /// 途中で失敗したら付けた分を外して `Err`（契約表 9）。
    pub(crate) fn subscribe(
        on_event: Rc<dyn Fn(LifecycleEvent)>,
    ) -> Result<u64, AppLifecycleError> {
        let (Some(win), Some(doc)) = (web_sys::window(), document()) else {
            return Err(AppLifecycleError::Unsupported("app_lifecycle"));
        };
        let id = NEXT_ID.with(|n| n.replace(n.get() + 1));
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            // 外した後・別の購読へ差し替えた後に届いた通知は捨てる（契約表 2）。
            if !SUBS.with(|m| m.borrow().contains_key(&id)) {
                return;
            }
            let visibility = document().as_ref().and_then(visibility_state);
            let mapped = event_from_dom(
                &ev.type_(),
                ev.is_trusted(),
                ev.target()
                    .is_some_and(|t| t.dyn_ref::<web_sys::Window>().is_some()),
                ev.dyn_ref::<web_sys::PageTransitionEvent>()
                    .map(|e| e.persisted()),
                visibility.as_deref(),
            );
            if let Some(e) = mapped {
                on_event(e);
            }
        });
        let mut targets: Vec<(web_sys::EventTarget, &'static str)> = vec![
            (win.clone().into(), "focus"),
            (win.clone().into(), "blur"),
            (win.into(), "pageshow"),
            (doc.clone().into(), "visibilitychange"),
        ];
        if has_freeze(&doc) {
            targets.push((doc.clone().into(), "freeze"));
            targets.push((doc.into(), "resume"));
        }
        let mut sub = Sub {
            closure,
            registered: Vec::new(),
        };
        for (t, ty) in targets {
            if t.add_event_listener_with_callback(ty, sub.closure.as_ref().unchecked_ref())
                .is_err()
            {
                remove_listeners(&sub);
                return Err(AppLifecycleError::Internal("app_lifecycle start"));
            }
            sub.registered.push((t, ty));
        }
        SUBS.with(|m| m.borrow_mut().insert(id, sub));
        Ok(id)
    }

    /// 購読を外す（冪等）。クロージャは発火中でも wasm-bindgen が呼び終わるまで解放を遅らせる。
    pub(crate) fn unsubscribe(id: u64) {
        if let Some(sub) = SUBS.with(|m| m.borrow_mut().remove(&id)) {
            remove_listeners(&sub);
        }
    }

    /// 購読の id だけを持つ guard。drop でリスナーを外す。
    struct WebGuard(u64);

    impl SubscriptionGuard for WebGuard {}

    impl Drop for WebGuard {
        fn drop(&mut self) {
            unsubscribe(self.0);
        }
    }

    /// wasm32 の [`AppLifecycle`] 実装（購読はページに 1 つの登録表に置く）。
    pub(crate) struct WebAppLifecycle;

    impl AppLifecycle for WebAppLifecycle {
        fn support(&self) -> EventSupport {
            support()
        }

        fn start(
            &self,
            on_signal: OnSignal,
        ) -> Result<Box<dyn SubscriptionGuard>, AppLifecycleError> {
            let id = subscribe(Rc::new(move |e| {
                on_signal(Signal::Event(e));
                // `#[fandhe::main]` の画面は入力が無いと描画しない。通知の後に次フレームを起こす（契約表 4）。
                fandhe_runtime::request_repaint();
            }))?;
            Ok(Box::new(WebGuard(id)))
        }

        fn read_current(&self) -> Result<CurrentState, AppLifecycleError> {
            read_current()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LifecycleEvent::*;

    #[test]
    fn maps_basic_events() {
        assert_eq!(
            event_from_dom("focus", true, true, None, None),
            Some(Activated)
        );
        assert_eq!(
            event_from_dom("blur", true, true, None, None),
            Some(Deactivated)
        );
        assert_eq!(
            event_from_dom("freeze", true, false, None, None),
            Some(Frozen)
        );
        assert_eq!(
            event_from_dom("resume", true, false, None, None),
            Some(Unfrozen)
        );
    }

    #[test]
    fn pageshow_only_when_persisted() {
        assert_eq!(
            event_from_dom("pageshow", true, true, Some(true), None),
            Some(RestoredFromCache)
        );
        assert_eq!(
            event_from_dom("pageshow", true, true, Some(false), None),
            None
        );
        assert_eq!(event_from_dom("pageshow", true, true, None, None), None);
    }

    #[test]
    fn visibility_split_and_unknown() {
        let f = |v| event_from_dom("visibilitychange", true, false, None, v);
        assert_eq!(f(Some("hidden")), Some(Hidden));
        assert_eq!(f(Some("visible")), Some(Shown));
        assert_eq!(f(Some("prerender")), None);
        assert_eq!(f(None), None);
    }

    #[test]
    fn untrusted_and_non_window_dropped() {
        assert_eq!(event_from_dom("focus", false, true, None, None), None);
        assert_eq!(event_from_dom("focus", true, false, None, None), None);
        assert_eq!(event_from_dom("unknown", true, true, None, None), None);
    }

    #[test]
    fn support_cases() {
        assert_eq!(support_from(false, true), EventSupport::NONE);
        let s = support_from(true, false);
        assert!(s.active && s.visible);
        assert_eq!(s.events, [true, true, true, true, false, false, true]);
        assert!(support_from(true, true).events.iter().all(|e| *e));
    }

    #[test]
    fn current_does_not_fold_unreadable() {
        let fail = Err(AppLifecycleError::Internal("app_lifecycle read"));
        assert_eq!(current_from_dom(Err(()), Some("visible")), fail);
        assert_eq!(current_from_dom(Ok(true), None), fail);
        let c = current_from_dom(Ok(false), Some("prerender")).unwrap();
        assert_eq!(c.active, Some(ActiveState::Inactive));
        assert_eq!(c.visible, Some(VisibilityState::Unknown));
        let c = current_from_dom(Ok(true), Some("visible")).unwrap();
        assert_eq!(
            (c.active, c.visible),
            (Some(ActiveState::Active), Some(VisibilityState::Visible))
        );
    }
}

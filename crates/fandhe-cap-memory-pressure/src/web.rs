//! メモリ逼迫・負荷の Web 実装（親 #179、Issue #914。#1507 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ購読の仕組み（[`subscribe`]）を使う。
//! - 同期の入口 [`WebMemoryPressure`]: `driver::platform_memory_pressure()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが `start` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `memory_pressure_show_effect`（DOM 出力の `mount_with_effect`）がマウントごとに 1 本購読する
//!
//! # 方式
//!
//! Web にメモリ逼迫の標準通知は無い。Compute Pressure API の `PressureObserver.observe("cpu")` で CPU の負荷段階
//! （nominal / fair / serious / critical）を受ける。`PressureObserver` には web-sys の安定した feature が無いため
//! `js_sys::Reflect` で呼ぶ。今の状態は読めない。未知の source・state、欠けた値の記録は捨てる（捏造しない）。
//!
//! `observe()` は Promise を返す。解決で [`Notice::Started`]、拒否で購読を外して [`Notice::Failed`]（例外名で
//! 非対応・許可なし・失敗に分ける）を 1 回届ける。許可ダイアログは無く、期限は置かない。
//!
//! bfcache 復帰後に observer が配信を続けるかは仕様上確かめられないため、ページに 1 組の `pagehide` / `pageshow`
//! で全購読を `disconnect` し、`persisted` の復帰で `observe` し直す。`observe` の呼び出しごとに番号を振り、
//! 古い呼び出しの Promise の結果は捨てる（#1527 と同じ照合）。
//!
//! 守る範囲 / 守らない範囲は `contract.rs` の「Web（wasm32）」を参照。例外・記録の生値は console にも DOM にも
//! 出さない（security.md A09）。

use crate::contract::{EventSupport, PressureEvent};
use crate::error::MemoryPressureError;

/// 対応を作る。CPU の 4 枠だけを、observer があり `knownSources` が `cpu` を含む（または取得できない）ときに
/// 有効にする。メモリの枠と今の状態は常に「取れない」。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn support_from(has_observer: bool, known_sources: Option<&[String]>) -> EventSupport {
    let cpu = has_observer && cpu_known(known_sources);
    let mut support = EventSupport::NONE;
    for e in [
        PressureEvent::CpuNominal,
        PressureEvent::CpuFair,
        PressureEvent::CpuSerious,
        PressureEvent::CpuCritical,
    ] {
        support.events[e.index()] = cpu;
    }
    support
}

/// `knownSources` が `cpu` を含む（または読めない）か。対応の宣言と `subscribe` の事前判定が共用する。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn cpu_known(known_sources: Option<&[String]>) -> bool {
    known_sources.is_none_or(|s| s.iter().any(|x| x == "cpu"))
}

/// `PressureRecord` を合図へ写す。`cpu` 以外の source、未知・欠けた state は `None`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn event_from_record(source: Option<&str>, state: Option<&str>) -> Option<PressureEvent> {
    if source != Some("cpu") {
        return None;
    }
    match state? {
        "nominal" => Some(PressureEvent::CpuNominal),
        "fair" => Some(PressureEvent::CpuFair),
        "serious" => Some(PressureEvent::CpuSerious),
        "critical" => Some(PressureEvent::CpuCritical),
        _ => None,
    }
}

/// `observe` の拒否（例外名）を失敗の種類へ写す。写像はここ 1 か所に集める。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn error_from_name(name: Option<&str>) -> MemoryPressureError {
    match name {
        Some("NotSupportedError") => MemoryPressureError::Unsupported("memory_pressure"),
        Some("NotAllowedError") => MemoryPressureError::PermissionDenied("memory_pressure"),
        _ => MemoryPressureError::Internal("memory_pressure start"),
    }
}

/// 購読 1 本への通知。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) enum Notice {
    /// 記録が 1 件届いた（写せた合図だけ）。1 回の配信に複数あっても 1 件ずつ、購読が生きている間だけ届ける。
    Record(PressureEvent),
    /// 最初の `observe()` が解決した。
    Started,
    /// `observe()` が拒否された。購読は外れている。
    Failed(MemoryPressureError),
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebMemoryPressure, subscribe, support, unsubscribe};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{Notice, cpu_known, error_from_name, event_from_record, support_from};
    use crate::contract::{
        EventSupport, MemoryLevel, MemoryPressure, OnSignal, Signal, SubscriptionGuard,
    };
    use crate::error::MemoryPressureError;

    type OnNotice = Rc<dyn Fn(Notice)>;
    type PageListener = Closure<dyn FnMut(web_sys::Event)>;

    struct Sub {
        observer: JsValue,
        on: OnNotice,
        /// `observe` を呼んだ回数。古い呼び出しの Promise の結果を捨てる照合に使う。
        attempt: u64,
        /// 最初の `observe()` が解決したか。
        started: bool,
        _callback: Closure<dyn FnMut(JsValue, JsValue)>,
    }

    thread_local! {
        static SUBS: RefCell<HashMap<u64, Sub>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
        /// ページに 1 組の `pagehide` / `pageshow`（ページの寿命の間だけ持つ）。
        static PAGE: RefCell<Option<[PageListener; 2]>> =
            const { RefCell::new(None) };
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn observer_ctor() -> Option<Function> {
        get(web_sys::window()?.as_ref(), "PressureObserver")
            .dyn_into::<Function>()
            .ok()
    }

    fn known_sources(ctor: &Function) -> Option<Vec<String>> {
        let v = get(ctor.as_ref(), "knownSources");
        if v.is_undefined() || v.is_null() {
            return None;
        }
        Some(
            Array::from(&v)
                .iter()
                .filter_map(|x| x.as_string())
                .collect(),
        )
    }

    fn disconnect(observer: &JsValue) {
        if let Ok(f) = get(observer, "disconnect").dyn_into::<Function>() {
            let _ = f.call0(observer);
        }
    }

    fn alive(id: u64) -> bool {
        SUBS.with(|m| m.borrow().contains_key(&id))
    }

    pub(crate) fn support() -> EventSupport {
        let ctor = observer_ctor();
        let sources = ctor.as_ref().and_then(known_sources);
        support_from(ctor.is_some(), sources.as_deref())
    }

    /// 購読を外す（冪等）。`disconnect` してから closure を drop する。
    pub(crate) fn unsubscribe(id: u64) {
        if let Some(sub) = SUBS.with(|m| m.borrow_mut().remove(&id)) {
            disconnect(&sub.observer);
        }
    }

    /// 購読を外して失敗を届ける。通知先は登録表を借りていない状態で呼ぶ。
    fn fail(id: u64, e: MemoryPressureError) {
        if let Some(sub) = SUBS.with(|m| m.borrow_mut().remove(&id)) {
            disconnect(&sub.observer);
            (sub.on)(Notice::Failed(e));
        }
    }

    /// `observe("cpu")` を呼び、Promise の結果を番号で照合して届ける。同期の失敗は `Err`。
    fn observe(id: u64, observer: &JsValue) -> Result<(), ()> {
        let promise = get(observer, "observe")
            .dyn_into::<Function>()
            .map_err(|_| ())?
            .call1(observer, &JsValue::from_str("cpu"))
            .map_err(|_| ())?;
        let attempt = SUBS.with(|m| {
            m.borrow_mut().get_mut(&id).map(|s| {
                s.attempt += 1;
                s.attempt
            })
        });
        let Some(attempt) = attempt else {
            return Ok(());
        };
        wasm_bindgen_futures::spawn_local(async move {
            let result = JsFuture::from(js_sys::Promise::from(promise)).await;
            let current = SUBS.with(|m| m.borrow().get(&id).is_some_and(|s| s.attempt == attempt));
            if !current {
                return;
            }
            match result {
                Ok(_) => {
                    let first = SUBS.with(|m| {
                        m.borrow_mut().get_mut(&id).filter(|s| !s.started).map(|s| {
                            s.started = true;
                            s.on.clone()
                        })
                    });
                    if let Some(on) = first {
                        on(Notice::Started);
                    }
                }
                Err(e) => fail(id, error_from_name(get(&e, "name").as_string().as_deref())),
            }
        });
        Ok(())
    }

    fn on_page_event(ev: web_sys::Event) {
        if !ev.is_trusted() {
            return;
        }
        let ids: Vec<(u64, JsValue)> = SUBS.with(|m| {
            m.borrow()
                .iter()
                .map(|(id, s)| (*id, s.observer.clone()))
                .collect()
        });
        let restored = ev.type_() == "pageshow"
            && ev
                .dyn_ref::<web_sys::PageTransitionEvent>()
                .is_some_and(|e| e.persisted());
        for (id, observer) in ids {
            if ev.type_() == "pagehide" {
                disconnect(&observer);
                // 解除前に呼んだ observe の結果も捨てる。
                SUBS.with(|m| {
                    if let Some(s) = m.borrow_mut().get_mut(&id) {
                        s.attempt += 1;
                    }
                });
            } else if restored && alive(id) && observe(id, &observer).is_err() {
                fail(id, MemoryPressureError::Internal("memory_pressure start"));
            }
        }
    }

    /// ページに 1 組の `pagehide` / `pageshow` を付ける（1 回だけ）。付けられなければ bfcache の扱いは諦める。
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

    /// observer を作って `observe("cpu")` を呼び、購読の id を返す。非対応は `Unsupported`、構築・呼び出しの
    /// 同期の失敗は `Internal`（OS 資源を残さない）。結果は `on` へ届く。
    pub(crate) fn subscribe(on: OnNotice) -> Result<u64, MemoryPressureError> {
        // 対応の宣言（`support`）と同じ判定。`cpu` を知らないと分かっている環境では `observe` を呼ばない。
        let Some(ctor) = observer_ctor().filter(|c| cpu_known(known_sources(c).as_deref())) else {
            return Err(MemoryPressureError::Unsupported("memory_pressure"));
        };
        let id = NEXT_ID.with(|n| n.replace(n.get() + 1));
        let callback =
            Closure::<dyn FnMut(JsValue, JsValue)>::new(move |records: JsValue, _: JsValue| {
                let events: Vec<_> = Array::from(&records)
                    .iter()
                    .filter_map(|r| {
                        event_from_record(
                            get(&r, "source").as_string().as_deref(),
                            get(&r, "state").as_string().as_deref(),
                        )
                    })
                    .collect();
                // 外した後に届いた記録は捨てる。通知先の中で購読が外れうるため、1 件ごとに確かめ直す。
                for e in events {
                    let Some(on) = SUBS.with(|m| m.borrow().get(&id).map(|s| s.on.clone())) else {
                        break;
                    };
                    on(Notice::Record(e));
                }
            });
        let failed = MemoryPressureError::Internal("memory_pressure start");
        let observer =
            Reflect::construct(&ctor, &Array::of1(callback.as_ref())).map_err(|_| failed)?;
        SUBS.with(|m| {
            m.borrow_mut().insert(
                id,
                Sub {
                    observer: observer.clone(),
                    on,
                    attempt: 0,
                    started: false,
                    _callback: callback,
                },
            )
        });
        if observe(id, &observer).is_err() {
            unsubscribe(id);
            return Err(failed);
        }
        ensure_page_listeners();
        Ok(id)
    }

    /// 購読の id だけを持つ guard。drop で `disconnect` する。
    struct WebGuard(u64);

    impl SubscriptionGuard for WebGuard {}

    impl Drop for WebGuard {
        fn drop(&mut self) {
            unsubscribe(self.0);
        }
    }

    /// wasm32 の [`MemoryPressure`] 実装（購読はページに 1 つの登録表に置く）。
    pub(crate) struct WebMemoryPressure;

    impl MemoryPressure for WebMemoryPressure {
        fn support(&self) -> EventSupport {
            support()
        }

        /// `Ok` は開始を受け付けた。後から届いた拒否は種類を区別せず [`Signal::Failed`] を 1 回届ける。
        fn start(
            &self,
            on_signal: OnSignal,
        ) -> Result<Box<dyn SubscriptionGuard>, MemoryPressureError> {
            let id = subscribe(Rc::new(move |n| {
                match n {
                    Notice::Record(e) => on_signal(Signal::Event(e)),
                    Notice::Started => return,
                    Notice::Failed(_) => on_signal(Signal::Failed),
                }
                // `#[fandhe::main]` の画面は入力が無いと描画しない。通知の後に次フレームを起こす（契約表 4）。
                fandhe_runtime::request_repaint();
            }))?;
            Ok(Box::new(WebGuard(id)))
        }

        fn read_current(&self) -> Result<Option<MemoryLevel>, MemoryPressureError> {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu_slots(s: &EventSupport) -> Vec<bool> {
        (7..=10).map(|i| s.events[i]).collect()
    }

    #[test]
    fn support_cases() {
        assert_eq!(support_from(false, None), EventSupport::NONE);
        assert_eq!(
            support_from(true, Some(&["thermals".to_string()])),
            EventSupport::NONE
        );
        assert_eq!(cpu_slots(&support_from(true, None)), [true; 4]);
        let ok = support_from(true, Some(&["cpu".to_string()]));
        assert_eq!(cpu_slots(&ok), [true; 4]);
        assert!(ok.events[..7].iter().all(|e| !e) && !ok.current);
        // `subscribe` の事前判定も同じ: 空の `knownSources` は非対応。
        assert!(!cpu_known(Some(&[])));
        assert!(cpu_known(None));
    }

    #[test]
    fn record_mapping() {
        use PressureEvent::*;
        let f = |s| event_from_record(Some("cpu"), Some(s));
        assert_eq!(f("nominal"), Some(CpuNominal));
        assert_eq!(f("fair"), Some(CpuFair));
        assert_eq!(f("serious"), Some(CpuSerious));
        assert_eq!(f("critical"), Some(CpuCritical));
        assert_eq!(f("bogus"), None);
        assert_eq!(event_from_record(Some("thermals"), Some("nominal")), None);
        assert_eq!(event_from_record(None, Some("fair")), None);
        assert_eq!(event_from_record(Some("cpu"), None), None);
    }

    #[test]
    fn failure_mapping() {
        use MemoryPressureError::*;
        assert_eq!(
            error_from_name(Some("NotSupportedError")),
            Unsupported("memory_pressure")
        );
        assert_eq!(
            error_from_name(Some("NotAllowedError")),
            PermissionDenied("memory_pressure")
        );
        assert_eq!(
            error_from_name(Some("InvalidStateError")),
            Internal("memory_pressure start")
        );
        assert_eq!(error_from_name(None), Internal("memory_pressure start"));
    }
}

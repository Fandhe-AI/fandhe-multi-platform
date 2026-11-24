//! screen-wake-lock の Web 経路（Screen Wake Lock API。旧 #1281、#1512 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。sentinel・抑止の希望・世代・購読を **key ごと**に持ち、
//! 2 つの入口が別の key で使う（資源を共有しない。`contract` の「Web（wasm32）」）。
//! - 公開入口: `driver` の `begin_screen_wake_lock` 系が [`PUBLIC_KEY`] で使う
//! - 画面 effect: `driver` の wasm32 版 `wake_lock_toggle_effect`（DOM 出力の画面）がマウントの id で使う。
//!   マウント破棄で [`forget`]（`fandhe_platform_web::on_mount_release`）
//!
//! # Reflect を使う理由
//!
//! web-sys の `WakeLock` / `WakeLockSentinel` は `web_sys_unstable_apis` が必須の不安定 API。
//! ビルド設定を変えないため `js_sys::Reflect` で呼ぶ。
//!
//! # 方式
//!
//! - 取得: `request("screen")` を同期区間で呼び、resolve 後に `released` を読み戻して効いているかを決める
//! - 解除: 保持中の sentinel の `release()`
//! - sentinel の `release` イベント（タブ非表示・bfcache 等でブラウザが解放）: 即 `notify(false)` し、取り直しを試す
//! - `visibilitychange`: 可視に戻り、抑止を望んでいて、保持していなければ取り直す（結果は `notify` にだけ出す）
//! - 非同期の再開後は世代（epoch）と key の生存を確かめ直し、古い結果で取れた sentinel は即解放する
//!
//! 例外の `message` は保持・出力しない（security.md A09）。

use crate::error::ScreenWakeLockError;

/// 取得・解除の結果と、そのときに効いているか。取得の `Ok` で効いていない（resolve 時点で解放済み・世代が古い）ことがあり、
/// 失敗へ畳むのは呼び出し側（画面は `finish`、公開入口は `driver` の `public_outcome`）。
pub(crate) type Outcome = (Result<(), ScreenWakeLockError>, bool);

/// 可視復帰時に取り直すか。
pub(crate) fn should_reacquire(hidden: bool, desired: bool, holding: bool, busy: bool) -> bool {
    !hidden && desired && !holding && !busy
}

/// 処理中（busy）に届いた可視復帰を、完了後に再評価するため記録するか。
pub(crate) fn defer_visible(hidden: bool, busy: bool) -> bool {
    !hidden && busy
}

/// 非同期の再開後に結果を採用してよいか（世代一致・まだ望まれている）。key の生存は呼び出し側が記録の有無で見る。
pub(crate) fn is_current(entry_epoch: u64, started_epoch: u64, desired: bool) -> bool {
    entry_epoch == started_epoch && desired
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::*;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::rc::Rc;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{Outcome, defer_visible, is_current, should_reacquire};
    use crate::error::ScreenWakeLockError;

    /// 公開入口の key。マウントの id（0 から採番）と重ならない。
    pub(crate) const PUBLIC_KEY: u64 = u64::MAX;

    /// 同期区間で API を呼んだ後の続き。
    pub(crate) enum Step {
        /// API を呼ばずに確定した（保持済みの取得・保持していない解除・破棄済みの key）。
        Done(Outcome),
        /// Promise の確定を待つ（`spawn_local` で待つ）。
        Wait(Pin<Box<dyn Future<Output = Outcome>>>),
    }

    #[derive(Default)]
    struct Entry {
        /// 保持中の `WakeLockSentinel`。
        sentinel: Option<JsValue>,
        /// 抑止を望んでいるか（可視復帰で取り直すかの判断に使う）。
        desired: bool,
        /// 取得・解除のたびに進める世代。
        epoch: u64,
        /// 入口の要求の途中（取得 = `Some(true)`・解除 = `Some(false)`）。
        request: Option<bool>,
        /// 可視復帰の取り直しの途中。
        retrying: bool,
        /// 途中に可視復帰が届いた。終わったときに一度だけ再評価する。
        revisit: bool,
        /// `release` イベント購読（購読先の sentinel とクロージャ）。
        listener: Option<(JsValue, Closure<dyn FnMut()>)>,
        /// `document` の `visibilitychange` 購読。
        on_visible: Option<Closure<dyn FnMut()>>,
        /// 入口の要求の外で効いているかが変わったとき（`release` イベント・取り直しの結果）に呼ぶ。
        notify: Option<Rc<dyn Fn(bool)>>,
    }

    thread_local! {
        /// key ごとの状態（wasm32 は単一スレッド）。
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 既存の記録にだけ作用する。破棄済みの key では `None`（再生成して漏らさない）。
    fn with<R>(key: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|m| m.borrow_mut().get_mut(&key).map(f))
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn document() -> Option<web_sys::Document> {
        web_sys::window()?.document()
    }

    /// `obj.method(arg)` を呼んで Promise を得る。例外・非 Promise は `Err`。
    fn call_promise(obj: &JsValue, method: &str, arg: Option<&str>) -> Result<Promise, JsValue> {
        let f: Function = get(obj, method).dyn_into()?;
        let ret = match arg {
            Some(a) => f.call1(obj, &JsValue::from_str(a))?,
            None => f.call0(obj)?,
        };
        ret.dyn_into()
    }

    /// `navigator.wakeLock`。secure context 外・非対応では `None`（型に現れない実態を検証する、A03）。
    fn wake_lock_api() -> Option<JsValue> {
        let nav = web_sys::window()?.navigator();
        let wl = get(&nav, "wakeLock");
        (wl.is_object() && get(&wl, "request").is_function()).then_some(wl)
    }

    fn released(sentinel: &JsValue) -> bool {
        get(sentinel, "released").as_bool().unwrap_or(true)
    }

    /// 保持中の sentinel が効いているか。解放済み（`release` 通知が未着）は数えない。
    fn holding(e: &Entry) -> bool {
        e.sentinel.as_ref().is_some_and(|s| !released(s))
    }

    /// 旧 `release` 購読を外して破棄する（破棄済みクロージャが呼ばれないよう先に remove）。
    fn detach_listener(entry: &mut Entry) {
        if let Some((target, cb)) = entry.listener.take()
            && let Some(t) = target.dyn_ref::<web_sys::EventTarget>()
        {
            let _ = t.remove_event_listener_with_callback("release", cb.as_ref().unchecked_ref());
        }
    }

    /// API があるか（公開入口の begin の非対応判定）。
    pub(crate) fn has_api() -> bool {
        wake_lock_api().is_some()
    }

    /// key の記録を作り、`visibilitychange` を 1 度だけ購読する。既にあれば何もしない（`notify` も置き換えない）。
    pub(crate) fn ensure(key: u64, notify: Rc<dyn Fn(bool)>) {
        let created = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            if m.contains_key(&key) {
                return false;
            }
            let entry = Entry {
                notify: Some(notify),
                ..Entry::default()
            };
            m.insert(key, entry);
            true
        });
        let Some(doc) = document().filter(|_| created) else {
            return;
        };
        let cb = Closure::<dyn FnMut()>::new(move || try_reacquire(key));
        let _ =
            doc.add_event_listener_with_callback("visibilitychange", cb.as_ref().unchecked_ref());
        with(key, |e| e.on_visible = Some(cb));
    }

    /// いま効いているか（[`crate::ScreenWakeLock::is_held`] の Web 版）。
    pub(crate) fn held(key: u64) -> bool {
        with(key, |e| holding(e)).unwrap_or(false)
    }

    /// 入口の要求を予約する。要求の途中（`wait_retry` なら取り直しの途中も）・記録が無いときは `false`。
    /// 予約したら [`start`] を呼び、確定したら [`end`] を呼ぶ。
    pub(crate) fn reserve(key: u64, keep: bool, wait_retry: bool) -> bool {
        with(key, |e| {
            let busy = e.request.is_some() || (wait_retry && e.retrying);
            if !busy {
                e.request = Some(keep);
            }
            !busy
        })
        .unwrap_or(false)
    }

    /// 予約した要求を始める。API は同期区間で呼ぶ。`Err` は依頼自体の失敗（非対応・同期例外。結果は届かない）。
    pub(crate) fn start(key: u64, keep: bool) -> Result<Step, ScreenWakeLockError> {
        if keep {
            acquire(key, false)
        } else {
            release(key)
        }
    }

    /// 入口の要求の終わり。途中に可視復帰が届いていれば取り直しをマイクロタスクへ予約する（結果を届けた後に走る）。
    pub(crate) fn end(key: u64) {
        let again = with(key, |e| {
            e.request = None;
            std::mem::take(&mut e.revisit)
        })
        .unwrap_or(false);
        if again {
            wasm_bindgen_futures::spawn_local(async move { try_reacquire(key) });
        }
    }

    /// 途中の取得を取り消す（Promise は取り消せないので、resolve した sentinel を保持せずすぐ解放する）。
    /// 途中の解除・済んだ取得には触れない（抑止を外すのは解除の要求だけ）。
    pub(crate) fn abandon(key: u64) {
        with(key, |e| {
            if e.request == Some(true) {
                e.desired = false;
                e.epoch += 1;
            }
        });
    }

    /// key の記録を捨て、購読と sentinel を解放する（画面のマウント破棄、`on_mount_release` から呼ばれる）。
    /// 途中の取得は記録が無いため、resolve した sentinel をすぐ解放する。
    pub(crate) fn forget(key: u64) {
        let Some(mut entry) = ENTRIES.with(|m| m.borrow_mut().remove(&key)) else {
            return;
        };
        detach_listener(&mut entry);
        if let (Some(cb), Some(doc)) = (entry.on_visible.take(), document()) {
            let _ = doc.remove_event_listener_with_callback(
                "visibilitychange",
                cb.as_ref().unchecked_ref(),
            );
        }
        if let Some(s) = entry.sentinel.take() {
            let _ = call_promise(&s, "release", None);
        }
    }

    /// 取得する。保持済みなら新規要求しない（冪等）。
    ///
    /// `retry` は可視復帰の自動取り直し。拒否されても抑止の希望（`desired`）は残し、次の可視復帰で再試行する
    /// （入口の要求の失敗だけが `desired` を落とす）。
    fn acquire(key: u64, retry: bool) -> Result<Step, ScreenWakeLockError> {
        let Some(wl) = wake_lock_api() else {
            return Err(ScreenWakeLockError::Unsupported);
        };
        let Some(start) = with(key, |e| {
            e.desired = true;
            if holding(e) {
                return None;
            }
            e.epoch += 1;
            Some(e.epoch)
        }) else {
            return Ok(Step::Done((Ok(()), false)));
        };
        let Some(epoch) = start else {
            return Ok(Step::Done((Ok(()), true)));
        };
        let give_up = move || {
            if !retry {
                with(key, |e| e.desired = false);
            }
        };
        let Ok(promise) = call_promise(&wl, "request", Some("screen")) else {
            give_up();
            return Err(ScreenWakeLockError::Internal);
        };
        Ok(Step::Wait(Box::pin(async move {
            let Ok(sentinel) = JsFuture::from(promise).await else {
                give_up();
                return (Err(ScreenWakeLockError::Internal), false);
            };
            // await 再開後の再確認。古い結果で取れた sentinel は即解放する（契約表 2・9）。
            let current = with(key, |e| is_current(e.epoch, epoch, e.desired)).unwrap_or(false);
            if !current {
                let _ = call_promise(&sentinel, "release", None);
                return (Ok(()), false);
            }
            // 取得時点で解放済みの sentinel は保持しない（保持中扱いで取り直しが止まるため）。
            if released(&sentinel) {
                give_up();
                return (Ok(()), false);
            }
            let target = sentinel.clone();
            let on_release = Closure::<dyn FnMut()>::new(move || on_released(key, &target));
            if let Some(t) = sentinel.dyn_ref::<web_sys::EventTarget>() {
                let _ = t.add_event_listener_with_callback(
                    "release",
                    on_release.as_ref().unchecked_ref(),
                );
            }
            // 記録があることは上の `current` で確かめた（同期区間のため、ここまでに消えない）。
            with(key, |e| {
                detach_listener(e);
                e.listener = Some((sentinel.clone(), on_release));
                e.sentinel = Some(sentinel);
            });
            (Ok(()), true)
        })))
    }

    /// 解除する。失敗時はまだ効いている sentinel を戻し、効いているものを効いていないと見せない。
    fn release(key: u64) -> Result<Step, ScreenWakeLockError> {
        let taken = with(key, |e| {
            e.desired = false;
            e.epoch += 1;
            e.sentinel.take()
        })
        .flatten();
        let Some(sentinel) = taken else {
            return Ok(Step::Done((Ok(()), false)));
        };
        let Ok(promise) = call_promise(&sentinel, "release", None) else {
            restore(key, sentinel);
            return Err(ScreenWakeLockError::Internal);
        };
        Ok(Step::Wait(Box::pin(async move {
            if JsFuture::from(promise).await.is_ok() {
                return (Ok(()), false);
            }
            let held = restore(key, sentinel);
            (Err(ScreenWakeLockError::Internal), held)
        })))
    }

    /// 解除に失敗した sentinel がまだ効いていれば保持し直す（`release` 購読は付いたまま）。効いているかを返す。
    fn restore(key: u64, sentinel: JsValue) -> bool {
        let held = !released(&sentinel);
        if held {
            with(key, |e| {
                e.sentinel = Some(sentinel);
                e.desired = true;
            });
        }
        held
    }

    /// sentinel の `release` イベント。自分で外した sentinel は記録から取り除き済みなので無視する。
    fn on_released(key: u64, target: &JsValue) {
        let notify = with(key, |e| {
            let ours = e
                .sentinel
                .as_ref()
                .is_some_and(|s| js_sys::Object::is(s, target));
            if ours {
                e.sentinel = None;
            }
            e.notify.clone().filter(|_| ours)
        })
        .flatten();
        if let Some(notify) = notify {
            notify(false);
            // 可視復帰が release 通知より先に処理された場合の取り直し。
            try_reacquire(key);
        }
    }

    /// 可視復帰時の取り直し。途中なら記録だけし、終わった側が呼び直す。
    fn try_reacquire(key: u64) {
        let hidden = document().is_none_or(|d| d.hidden());
        let go = with(key, |e| {
            let busy = e.request.is_some() || e.retrying;
            if defer_visible(hidden, busy) {
                e.revisit = true;
            }
            let go = should_reacquire(hidden, e.desired, holding(e), busy);
            if go {
                e.retrying = true;
            }
            go
        })
        .unwrap_or(false);
        if !go {
            return;
        }
        match acquire(key, true) {
            Ok(Step::Wait(wait)) => wasm_bindgen_futures::spawn_local(async move {
                let outcome = wait.await;
                finish_retry(key, outcome);
            }),
            Ok(Step::Done(outcome)) => finish_retry(key, outcome),
            Err(e) => finish_retry(key, (Err(e), false)),
        }
    }

    /// 取り直しの終わり。失敗しても `desired` は残し（取り直し待ちの表示のまま、嘘の成功にしない）、結果を `notify` へ出す。
    fn finish_retry(key: u64, (result, held): Outcome) {
        let Some((again, notify)) = with(key, |e| {
            e.retrying = false;
            (std::mem::take(&mut e.revisit), e.notify.clone())
        }) else {
            return;
        };
        if let Some(notify) = notify {
            notify(result.is_ok() && held);
        }
        if again {
            try_reacquire(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reacquire_only_when_visible_wanted_and_idle() {
        assert!(should_reacquire(false, true, false, false));
        assert!(!should_reacquire(true, true, false, false));
        assert!(!should_reacquire(false, false, false, false));
        assert!(!should_reacquire(false, true, true, false));
        assert!(!should_reacquire(false, true, false, true));
    }

    #[test]
    fn released_sentinel_does_not_block_reacquire() {
        // visibilitychange が release 通知より先に届いた順序: 解放済みなら holding=false で取り直す。
        let holding = |released: bool| !released;
        assert!(should_reacquire(false, true, holding(true), false));
        assert!(!should_reacquire(false, true, holding(false), false));
    }

    #[test]
    fn visible_during_busy_is_deferred() {
        assert!(defer_visible(false, true));
        assert!(!defer_visible(true, true));
        assert!(!defer_visible(false, false));
    }

    #[test]
    fn stale_results_are_dropped() {
        assert!(is_current(3, 3, true));
        assert!(!is_current(4, 3, true));
        assert!(!is_current(3, 3, false));
    }
}

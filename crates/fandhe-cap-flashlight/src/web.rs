//! flashlight の Web 経路（`MediaStreamTrack` の `torch`。旧 #462、#1512 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。トラック・世代・点灯の希望・購読を **key ごと**に持ち、
//! 2 つの入口が別の key で使う（トラックを共有しない。`contract` の「Web（wasm32）」）。
//! - 公開入口: `driver` の `begin_flashlight` 系が [`PUBLIC_KEY`] で使う。記録はページの寿命まで持つ
//! - 画面 effect: `driver` の wasm32 版 `flashlight_toggle_effect`（DOM 出力の画面）がマウントの id で使う。
//!   マウント破棄で [`forget`]（`fandhe_platform_web::on_mount_release`）
//!
//! # Reflect を使う理由
//!
//! web-sys には `torch` を持つ型が無く、`getCapabilities` / `getSettings` / `applyConstraints` の
//! feature も未導入。依存と feature を増やさないため `js_sys::Reflect` で呼ぶ。
//!
//! # 方式
//!
//! - 点灯: `getUserMedia`（背面カメラ）→ `getCapabilities().torch` 確認 → `applyConstraints({ advanced: [{ torch: true }] })`。
//!   トラックを保持している間だけライトが点く。消灯は `track.stop()`（カメラも解放される）
//! - 表示: `getSettings().torch` を読み戻した値で決める。要求後は `CONFIRM_POLL` ごとに読み、
//!   `CONFIRM_TIMEOUT`（`performance.now()` の単調時計）までに一致しなければ失敗にする
//! - 外からの消灯（トラックの `ended`）への追従: 画面は `READ_INTERVAL` の `setInterval` が `readyState` を読む。
//!   公開入口は `flashlight_is_on()` の呼び出しごとに読む
//! - 背景遷移（`visibilitychange` で hidden・`pagehide`）・破棄: 自分から消灯し、戻っても点け直さない
//! - 非同期の再開後は世代（epoch）と記録の生存を再確認し、古い結果で取れたストリームは即停止する
//!
//! 例外は `name` だけで写し、`message`・デバイス ID・ラベルは保持・出力しない（security.md A09）。

use crate::contract::CONFIRM_TIMEOUT;
use crate::error::FlashlightError;

/// 点灯の失敗（使用中・過熱・例外）。`Internal` の識別子で、`driver` が画面の文言へ写す。
pub(crate) const SET_FAILED: &str = "flashlight";
/// 状態の読み取り失敗。
pub(crate) const READ_FAILED: &str = "flashlight read";
/// 点灯の途中で背景へ回った・破棄された・消灯が先に来た。
pub(crate) const ABORTED: &str = "flashlight aborted";
/// 期限までに点灯を確かめられなかった。
pub(crate) const NOT_CONFIRMED: &str = "flashlight not confirmed";
/// 対応を確かめないまま消灯を求められた（点灯に成功したことがない）。
pub(crate) const SUPPORT_UNKNOWN: &str = "flashlight support unknown";

/// 反映の確認を待つ上限（ミリ秒）。契約の `CONFIRM_TIMEOUT` と同じ値。
pub(crate) const CONFIRM_TIMEOUT_MS: f64 = CONFIRM_TIMEOUT.as_millis() as f64;

/// 読み取りの結果（`Flashlight::is_on` と同じ型）。
pub(crate) type Read = Result<Option<bool>, FlashlightError>;

/// 点灯・消灯の結果と、読み戻した点灯状態。
pub(crate) type Confirmed = (Result<(), FlashlightError>, Option<bool>);

/// `getUserMedia` の reject の `name` を契約のエラー種別へ写す（camera-capture の Web と同じ表を写した。
/// 機能 crate 同士で共有しない）。
pub(crate) fn failure_from_error_name(name: Option<&str>) -> FlashlightError {
    match name {
        Some("NotAllowedError" | "PermissionDeniedError") => FlashlightError::PermissionDenied,
        Some("NotFoundError" | "OverconstrainedError" | "NotSupportedError" | "SecurityError") => {
            FlashlightError::Unsupported
        }
        _ => FlashlightError::Internal(SET_FAILED),
    }
}

/// 非同期の再開後に結果を採用してよいか（記録の生存・世代一致・まだ望まれている）。
/// screen-wake-lock を機能 crate へ移したとき（#1512）に写した。機能 crate 同士で共有しない。
pub(crate) fn is_current(live: bool, entry_epoch: u64, started_epoch: u64, desired: bool) -> bool {
    live && entry_epoch == started_epoch && desired
}

/// `getCapabilities().torch` の判定。`Some(true)` のときだけ点灯を試す。
pub(crate) fn capability_outcome(torch: Option<bool>) -> Result<(), FlashlightError> {
    if torch == Some(true) {
        Ok(())
    } else {
        Err(FlashlightError::Unsupported)
    }
}

/// 読み戻した点灯状態。トラックが無い・`ended` なら消灯、`torch` が読めなければ失敗（前回の値は返さない）。
pub(crate) fn read_state(holding: bool, ended: bool, torch: Option<bool>) -> Read {
    if !holding || ended {
        return Ok(Some(false));
    }
    torch
        .map(Some)
        .ok_or(FlashlightError::Internal(READ_FAILED))
}

/// 確認ループの 1 歩。`Some` で確定、`None` で続行。読み取り失敗 → 期限 → 一致の順
/// （期限を過ぎてから届いた点灯は成功にしない）。
pub(crate) fn confirm_step(elapsed_ms: f64, read: Read, want: bool) -> Option<Confirmed> {
    let read = match read {
        Ok(v) => v,
        Err(e) => return Some((Err(e), None)),
    };
    if elapsed_ms >= CONFIRM_TIMEOUT_MS {
        return Some((Err(FlashlightError::Internal(NOT_CONFIRMED)), read));
    }
    (read == Some(want)).then_some((Ok(()), read))
}

/// 消灯要求の結果。非対応は `Unsupported`、torch 対応が未確認（点灯に成功した実績なし）なら
/// 失敗にして、正常な消灯と見せない（契約表 6 の嘘の成功の禁止）。
pub(crate) fn turn_off_outcome(unsupported: bool, verified: bool) -> Confirmed {
    if unsupported {
        (Err(FlashlightError::Unsupported), None)
    } else if !verified {
        (Err(FlashlightError::Internal(SUPPORT_UNKNOWN)), Some(false))
    } else {
        (Ok(()), Some(false))
    }
}

/// 確認ループが失敗で終わり、トラックを停止した後の結果。実際に消灯しているので読み戻し値を
/// `Some(false)` に揃える（古い `Some(true)` を渡さない。契約表 2）。
pub(crate) fn settle_stopped(outcome: Confirmed) -> Confirmed {
    (outcome.0, Some(false))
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

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{MediaStream, MediaStreamTrack};

    use super::{
        ABORTED, CONFIRM_TIMEOUT_MS, Confirmed, Read, SET_FAILED, capability_outcome, confirm_step,
        failure_from_error_name, is_current, read_state, settle_stopped, turn_off_outcome,
    };
    use crate::contract::{CONFIRM_POLL, READ_INTERVAL};
    use crate::error::FlashlightError;

    /// 公開入口の key。マウントの id（0 から採番）と重ならない。
    pub(crate) const PUBLIC_KEY: u64 = u64::MAX;

    /// カメラ取得（許可ダイアログ込み）を待つ上限（ミリ秒）。超えたら `Internal` で終える。
    const GET_USER_MEDIA_TIMEOUT_MS: i32 = 30_000;

    /// 同期区間で API を呼んだ後の続き。
    pub(crate) enum Step {
        /// API を呼ばずに確定した（点灯中の再点灯・破棄済みの key）。
        Done(Confirmed),
        /// Promise の確定を待つ（`spawn_local` で待つ）。
        Wait(Pin<Box<dyn Future<Output = Confirmed>>>),
    }

    #[derive(Default)]
    struct Entry {
        /// 点灯中のトラックとそのストリーム（停止用）。
        track: Option<MediaStreamTrack>,
        stream: Option<MediaStream>,
        /// 要求・背景遷移のたびに進める世代。
        epoch: u64,
        /// 点灯を望んでいるか。
        desired: bool,
        /// 画面 effect の処理中（二重起動防止）。公開入口は slot が直列にするため使わない。
        busy: bool,
        /// 非対応と判明している。読み取りが `Unsupported` を返し続ける。
        unsupported: bool,
        /// torch 対応を確認できた（capabilities で true を見た）。未確認のまま消灯成功を返さない。
        verified: bool,
        /// 最後に知らせた読み取り結果（同じ値を知らせ続けて再描画しないため）。
        last: Option<Read>,
        interval: Option<(i32, Closure<dyn FnMut()>)>,
        on_visible: Option<Closure<dyn FnMut()>>,
        on_pagehide: Option<Closure<dyn FnMut()>>,
        /// 背景遷移で消灯した後に呼ぶ。
        on_background: Option<Rc<dyn Fn()>>,
    }

    thread_local! {
        /// key ごとの状態（wasm32 は単一スレッド）。
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 既存の記録にだけ作用する。破棄済みの key では `None`（再生成して漏らさない）。
    fn with<R>(key: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|m| m.borrow_mut().get_mut(&key).map(f))
    }

    /// 公開入口の記録はページの寿命まで、画面の記録はマウントが生きている間だけ有効。
    fn live(key: u64) -> bool {
        key == PUBLIC_KEY || fandhe_platform_web::is_live(key)
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn set(o: &JsValue, key: &str, v: &JsValue) {
        let _ = Reflect::set(o, &JsValue::from_str(key), v);
    }

    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    /// 例外の `name` だけを読む（`message` は使わない）。
    fn err_name(e: &JsValue) -> Option<String> {
        get(e, "name").as_string()
    }

    async fn sleep_ms(ms: i32) {
        let promise = Promise::new(&mut |resolve, _reject| match web_sys::window() {
            Some(w) => {
                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
            }
            None => {
                let _ = resolve.call0(&JsValue::NULL);
            }
        });
        let _ = JsFuture::from(promise).await;
    }

    /// `ms` 後に reject する Promise。`Promise.race` で保留の Promise に期限を付ける。
    fn timeout_promise(ms: i32) -> Promise {
        Promise::new(&mut |_resolve, reject| {
            if let Some(w) = web_sys::window() {
                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&reject, ms);
            }
        })
    }

    /// `navigator.mediaDevices`。secure context 外・非対応では `None`（型に現れない実態を検証する、A03）。
    fn media_devices() -> Option<JsValue> {
        let w = web_sys::window()?;
        if get(&w, "isSecureContext").as_bool() != Some(true) {
            return None;
        }
        let md = get(&w.navigator(), "mediaDevices");
        (md.is_object() && get(&md, "getUserMedia").is_function()).then_some(md)
    }

    /// API があるか（公開入口の begin と、記録の無い `flashlight_is_on` の非対応判定）。
    pub(crate) fn has_api() -> bool {
        media_devices().is_some()
    }

    /// `obj.method(arg)` を呼んで Promise を得る。例外・非 Promise は `Err`。
    fn call_promise(obj: &JsValue, method: &str, arg: &JsValue) -> Result<Promise, JsValue> {
        let f: Function = get(obj, method).dyn_into()?;
        f.call1(obj, arg)?.dyn_into()
    }

    fn call0(obj: &JsValue, method: &str) -> Option<JsValue> {
        let f: Function = get(obj, method).dyn_into().ok()?;
        f.call0(obj).ok()
    }

    /// ストリームの全トラックを止める（ライトが消え、カメラ使用中の表示も消える）。
    fn stop_stream(stream: &MediaStream) {
        for t in stream.get_tracks().iter() {
            if let Ok(t) = t.dyn_into::<MediaStreamTrack>() {
                t.stop();
            }
        }
    }

    /// 記録が持つトラックを取り出して止める。持っていなくても何もしない。
    fn drop_track(key: u64) {
        let stream = with(key, |e| {
            e.track = None;
            e.stream.take()
        })
        .flatten();
        if let Some(s) = stream {
            stop_stream(&s);
        }
    }

    fn still_current(key: u64, start: u64) -> bool {
        with(key, |e| is_current(live(key), e.epoch, start, e.desired)).unwrap_or(false)
    }

    /// 現在のトラックから読み戻す。
    fn read_current(key: u64) -> Read {
        with(key, |e| match &e.track {
            None => read_state(false, false, None),
            Some(t) => {
                let ended = get(t, "readyState").as_string().as_deref() == Some("ended");
                let torch = call0(t, "getSettings").and_then(|s| get(&s, "torch").as_bool());
                read_state(true, ended, torch)
            }
        })
        .unwrap_or(Ok(Some(false)))
    }

    fn video_constraints() -> JsValue {
        let facing = Object::new();
        set(&facing, "ideal", &JsValue::from_str("environment"));
        let video = Object::new();
        set(&video, "facingMode", &facing);
        let c = Object::new();
        set(&c, "video", &video);
        c.into()
    }

    fn torch_constraints() -> JsValue {
        let torch = Object::new();
        set(&torch, "torch", &JsValue::TRUE);
        let advanced = Array::of1(&torch);
        let c = Object::new();
        set(&c, "advanced", &advanced);
        c.into()
    }

    fn mark_unsupported(key: u64) {
        with(key, |e| e.unsupported = true);
    }

    fn aborted() -> Confirmed {
        (Err(FlashlightError::Internal(ABORTED)), Some(false))
    }

    fn failed_set() -> Confirmed {
        (Err(FlashlightError::Internal(SET_FAILED)), Some(false))
    }

    /// いまの点灯状態。非対応と分かっていれば `Unsupported`。外から消された（ended）トラックは捨てる。
    /// 記録が無ければ API の有無で答える（`flashlight_is_on` が begin の前に呼ばれたとき）。
    pub(crate) fn state(key: u64) -> Read {
        let Some(unsupported) = with(key, |e| e.unsupported) else {
            return if has_api() {
                Ok(Some(false))
            } else {
                Err(FlashlightError::Unsupported)
            };
        };
        if unsupported {
            return Err(FlashlightError::Unsupported);
        }
        // 捨てるのは実際に ended のトラックだけ。点灯の途中（トラック未登録・確認中で torch が偽）のストリームを
        // 読み取りで止めない（公開入口は busy を立てないため、画面の tick のように読み取りを止められない）。
        let ended = with(key, |e| {
            e.track
                .as_ref()
                .is_some_and(|t| get(t, "readyState").as_string().as_deref() == Some("ended"))
        })
        .unwrap_or(false);
        if ended {
            drop_track(key);
        }
        read_current(key)
    }

    /// key の記録を作り、背景遷移の購読を 1 度だけ登録する。`on_read` があれば `READ_INTERVAL` ごとに読み直し、
    /// 結果が変わったときだけ呼ぶ（画面 effect）。新しく作ったときだけ最初の読み取りを返す。既にあれば何もしない。
    pub(crate) fn ensure(
        key: u64,
        on_background: Rc<dyn Fn()>,
        on_read: Option<Rc<dyn Fn(Read)>>,
    ) -> Option<Read> {
        let created = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            if m.contains_key(&key) {
                return false;
            }
            let entry = Entry {
                on_background: Some(on_background),
                ..Entry::default()
            };
            m.insert(key, entry);
            true
        });
        if !created {
            return None;
        }
        let Some(window) = web_sys::window() else {
            return Some(Err(FlashlightError::Unsupported));
        };

        let interval = on_read.map(|on_read| {
            let cb = Closure::<dyn FnMut()>::new(move || tick(key, &on_read));
            let handle = window.set_interval_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                READ_INTERVAL.as_millis() as i32,
            );
            (handle, cb)
        });

        let on_visible = Closure::<dyn FnMut()>::new(move || {
            if web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.hidden())
            {
                go_background(key);
            }
        });
        if let Some(doc) = window.document() {
            let _ = doc.add_event_listener_with_callback(
                "visibilitychange",
                on_visible.as_ref().unchecked_ref(),
            );
        }
        let on_pagehide = Closure::<dyn FnMut()>::new(move || go_background(key));
        let _ = window
            .add_event_listener_with_callback("pagehide", on_pagehide.as_ref().unchecked_ref());

        let first = if has_api() {
            Ok(Some(false))
        } else {
            Err(FlashlightError::Unsupported)
        };
        with(key, |e| {
            e.unsupported = first.is_err();
            e.last = Some(first);
            e.interval = interval.and_then(|(h, cb)| h.ok().map(|h| (h, cb)));
            e.on_visible = Some(on_visible);
            e.on_pagehide = Some(on_pagehide);
        });
        Some(first)
    }

    /// 背景へ回った・ページを離れる。消灯して戻っても点け直さない。途中の点灯は世代切れで `ABORTED` に終わる。
    fn go_background(key: u64) {
        let Some(notify) = with(key, |e| {
            e.desired = false;
            e.epoch += 1;
            e.on_background.clone()
        }) else {
            return;
        };
        drop_track(key);
        with(key, |e| e.last = Some(Ok(Some(false))));
        if let Some(notify) = notify {
            notify();
        }
    }

    /// 画面の定期読み取り。処理中は読まない（確定で結果が届く）。
    fn tick(key: u64, on_read: &Rc<dyn Fn(Read)>) {
        if !live(key) || with(key, |e| e.busy).unwrap_or(true) {
            return;
        }
        let r = state(key);
        let changed = with(key, |e| {
            if e.last.as_ref() == Some(&r) {
                return false;
            }
            e.last = Some(r);
            true
        })
        .unwrap_or(false);
        if changed {
            on_read(r);
        }
    }

    /// 画面 effect の要求を予約する。処理中・記録が無いときは `false`。予約したら確定後に [`end`] を呼ぶ。
    pub(crate) fn reserve(key: u64) -> bool {
        with(key, |e| !std::mem::replace(&mut e.busy, true)).unwrap_or(false)
    }

    /// 画面 effect の要求の終わり。状態を確定させてから結果を届ける（契約表 2）。
    pub(crate) fn end(key: u64, read: Option<bool>) {
        with(key, |e| {
            e.busy = false;
            e.last = Some(if e.unsupported {
                Err(FlashlightError::Unsupported)
            } else {
                Ok(read)
            });
        });
    }

    /// 点灯を始める。`getUserMedia` は同期区間で呼ぶ。`Err` は依頼自体の失敗（非対応・同期例外。結果は届かない）。
    /// `on_confirming` は `applyConstraints` が済み、読み戻しの確認に入るときに呼ぶ。
    pub(crate) fn start_on(
        key: u64,
        on_confirming: impl FnOnce() + 'static,
    ) -> Result<Step, FlashlightError> {
        let Some(md) = media_devices() else {
            mark_unsupported(key);
            return Err(FlashlightError::Unsupported);
        };
        // 生きているトラックが既に点灯中なら何もしない（冪等）。
        if read_current(key) == Ok(Some(true)) {
            return Ok(Step::Done((Ok(()), Some(true))));
        }
        let Some(start) = with(key, |e| {
            e.desired = true;
            e.epoch += 1;
            e.epoch
        }) else {
            return Ok(Step::Done(aborted()));
        };
        // 再点灯時に旧ストリームを残さない（getSettings 失敗・torch 喪失後の上書きリーク防止）。
        drop_track(key);
        let Ok(promise) = call_promise(&md, "getUserMedia", &video_constraints()) else {
            return Err(FlashlightError::Internal(SET_FAILED));
        };
        Ok(Step::Wait(Box::pin(turn_on(
            key,
            start,
            promise,
            on_confirming,
        ))))
    }

    async fn turn_on(key: u64, start: u64, p: Promise, on_confirming: impl FnOnce()) -> Confirmed {
        let fail = |e: Option<&JsValue>| {
            let name = e.and_then(err_name);
            let f = failure_from_error_name(name.as_deref());
            if f == FlashlightError::Unsupported {
                mark_unsupported(key);
            }
            (Err(f), Some(false))
        };

        // 許可ダイアログが保留のままでも終わらせるため期限を付ける。期限後に届いたストリームは停止する（契約表 3）。
        let limit = timeout_promise(GET_USER_MEDIA_TIMEOUT_MS);
        let stream: MediaStream = match JsFuture::from(Promise::race(&Array::of2(&p, &limit))).await
        {
            Ok(v) => match v.dyn_into() {
                Ok(s) => s,
                Err(_) => return fail(None),
            },
            // 期限切れは reject 値が undefined（DOMException ではない）。
            Err(e) if e.is_undefined() => {
                wasm_bindgen_futures::spawn_local(async move {
                    if let Ok(v) = JsFuture::from(p).await
                        && let Ok(s) = v.dyn_into::<MediaStream>()
                    {
                        stop_stream(&s);
                    }
                });
                return failed_set();
            }
            Err(e) => return fail(Some(&e)),
        };
        // await 再開後の再確認。古い結果で取れたストリームは即停止する（契約表 2・9）。
        if !still_current(key, start) {
            stop_stream(&stream);
            return aborted();
        }
        // applyConstraints の await 前に登録し、背景遷移・破棄の停止対象に入れる（契約表 1・9）。
        // `stream.clone()` は JS の `MediaStream.clone()`（トラックを複製する web-sys の固有メソッド）に解決され、
        // 複製を止めても元のトラックが残る（ライトとカメラが点いたまま）。JS 参照の複製は `Clone::clone` で明示する。
        if with(key, |e| e.stream = Some(Clone::clone(&stream))).is_none() {
            stop_stream(&stream);
            return aborted();
        }
        let Ok(track) = stream
            .get_video_tracks()
            .get(0)
            .dyn_into::<MediaStreamTrack>()
        else {
            stop_stream(&stream);
            drop_track(key);
            mark_unsupported(key);
            return (Err(FlashlightError::Unsupported), Some(false));
        };
        let torch = call0(&track, "getCapabilities").and_then(|c| get(&c, "torch").as_bool());
        if let Err(f) = capability_outcome(torch) {
            stop_stream(&stream);
            drop_track(key);
            mark_unsupported(key);
            return (Err(f), Some(false));
        }
        // 対応を確認できたので、前の試行で立てた非対応を解く（読み取り・消灯結果と揃える。契約表 2）。
        with(key, |e| {
            e.verified = true;
            e.unsupported = false;
        });
        // 期限の起点は適用の開始前。Promise の待機も期限に含め、保留のままでも終わらせる（契約表 3）。
        let began = now();
        let applied = match call_promise(&track, "applyConstraints", &torch_constraints()) {
            Ok(p) => {
                let limit = timeout_promise(CONFIRM_TIMEOUT_MS as i32);
                JsFuture::from(Promise::race(&Array::of2(&p, &limit)))
                    .await
                    .is_ok()
            }
            Err(_) => false,
        };
        if !applied {
            stop_stream(&stream);
            drop_track(key);
            return failed_set();
        }
        if !still_current(key, start) {
            stop_stream(&stream);
            drop_track(key);
            return aborted();
        }
        with(key, |e| e.track = Some(track));

        on_confirming();
        // 読み取り→判定→sleep の順。点灯済みなら遅い apply でも待たずに確定する。
        let outcome = loop {
            if !still_current(key, start) {
                break aborted();
            }
            if let Some(done) = confirm_step((now() - began).max(0.0), read_current(key), true) {
                break done;
            }
            sleep_ms(CONFIRM_POLL.as_millis() as i32).await;
        };
        if outcome.0.is_err() {
            drop_track(key);
            return settle_stopped(outcome);
        }
        outcome
    }

    /// 消灯。何も持っていなくても `Ok`（冪等）。非対応と判明済みなら `Unsupported`（嘘の成功の禁止）。
    /// 途中の点灯は世代切れで `ABORTED` に終わる。
    pub(crate) fn turn_off(key: u64) -> Confirmed {
        let (unsupported, verified) = with(key, |e| {
            e.desired = false;
            e.epoch += 1;
            (e.unsupported, e.verified)
        })
        .unwrap_or((false, false));
        drop_track(key);
        turn_off_outcome(unsupported, verified)
    }

    /// 途中の点灯を取り消す（公開入口の discard）。届いたストリームは点けずに止める。
    /// 済んだ点灯は世代と希望を見ないため、ライトは消えない（消灯は `begin_flashlight(false)`）。
    pub(crate) fn abandon(key: u64) {
        with(key, |e| {
            e.desired = false;
            e.epoch += 1;
        });
    }

    /// key の記録を捨て、トラックとリスナー・タイマーを解放する（画面のマウント破棄、`on_mount_release` から呼ばれる）。
    /// 途中の点灯は記録が無いため、届いたストリームをすぐ止める。
    pub(crate) fn forget(key: u64) {
        let Some(mut entry) = ENTRIES.with(|m| m.borrow_mut().remove(&key)) else {
            return;
        };
        if let Some(w) = web_sys::window() {
            if let Some((h, _cb)) = entry.interval.take() {
                w.clear_interval_with_handle(h);
            }
            if let Some(cb) = entry.on_pagehide.take() {
                let _ =
                    w.remove_event_listener_with_callback("pagehide", cb.as_ref().unchecked_ref());
            }
            if let (Some(cb), Some(doc)) = (entry.on_visible.take(), w.document()) {
                let _ = doc.remove_event_listener_with_callback(
                    "visibilitychange",
                    cb.as_ref().unchecked_ref(),
                );
            }
        }
        if let Some(s) = entry.stream.take() {
            stop_stream(&s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_name_maps_without_message() {
        for n in ["NotAllowedError", "PermissionDeniedError"] {
            assert_eq!(
                failure_from_error_name(Some(n)),
                FlashlightError::PermissionDenied
            );
        }
        for n in [
            "NotFoundError",
            "OverconstrainedError",
            "NotSupportedError",
            "SecurityError",
        ] {
            assert_eq!(
                failure_from_error_name(Some(n)),
                FlashlightError::Unsupported
            );
        }
        for n in [Some("AbortError"), Some("NotReadableError"), None] {
            assert_eq!(
                failure_from_error_name(n),
                FlashlightError::Internal(SET_FAILED)
            );
        }
    }

    #[test]
    fn stale_results_are_dropped() {
        assert!(is_current(true, 3, 3, true));
        assert!(!is_current(false, 3, 3, true));
        assert!(!is_current(true, 4, 3, true));
        assert!(!is_current(true, 3, 3, false));
    }

    #[test]
    fn only_torch_true_is_supported() {
        assert!(capability_outcome(Some(true)).is_ok());
        for t in [Some(false), None] {
            assert_eq!(capability_outcome(t), Err(FlashlightError::Unsupported));
        }
    }

    #[test]
    fn read_state_never_reuses_previous_value() {
        assert_eq!(read_state(false, false, Some(true)), Ok(Some(false)));
        assert_eq!(read_state(true, true, Some(true)), Ok(Some(false)));
        assert_eq!(read_state(true, false, Some(true)), Ok(Some(true)));
        assert_eq!(read_state(true, false, Some(false)), Ok(Some(false)));
        assert_eq!(
            read_state(true, false, None),
            Err(FlashlightError::Internal(READ_FAILED))
        );
    }

    #[test]
    fn turn_off_never_fakes_success() {
        assert_eq!(
            turn_off_outcome(true, false).0,
            Err(FlashlightError::Unsupported)
        );
        assert_eq!(
            turn_off_outcome(false, false).0,
            Err(FlashlightError::Internal(SUPPORT_UNKNOWN))
        );
        assert_eq!(turn_off_outcome(false, true), (Ok(()), Some(false)));
    }

    #[test]
    fn stopped_failure_reads_off() {
        let late = (Err(FlashlightError::Internal(NOT_CONFIRMED)), Some(true));
        assert_eq!(settle_stopped(late).1, Some(false));
    }

    #[test]
    fn confirm_step_orders_error_deadline_match() {
        assert_eq!(confirm_step(0.0, Ok(Some(false)), true), None);
        assert_eq!(
            confirm_step(100.0, Ok(Some(true)), true),
            Some((Ok(()), Some(true)))
        );
        // 期限を過ぎてから届いた点灯は成功にしない。
        let late = confirm_step(CONFIRM_TIMEOUT_MS, Ok(Some(true)), true).unwrap();
        assert_eq!(late.0, Err(FlashlightError::Internal(NOT_CONFIRMED)));
        let err = confirm_step(0.0, Err(FlashlightError::Internal(READ_FAILED)), true).unwrap();
        assert_eq!(err, (Err(FlashlightError::Internal(READ_FAILED)), None));
    }
}

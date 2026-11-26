//! picture-in-picture の Web 実装（Picture-in-Picture API。#1517 で `fandhe-web-dom` の `picture_in_picture.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。[`PictureInPicture`](crate::PictureInPicture) をそのまま実装し、`driver` の
//! `platform_picture_in_picture()` の wasm32 分岐（外のアプリ）と、DOM 出力の画面（`driver` の wasm32 版 `pip_show_effect`。
//! マウントごとに 1 つ）が使う。画面の状態型には依存しない（§8.1）。
//!
//! | 事象 | ブラウザの観測点 | snapshot |
//! |------|------------------|----------|
//! | 準備の確定 | `<video>` の `play()` の resolve・reject | `Ready`・`Failed(Internal)` |
//! | 開始の確定 | `enterpictureinpicture`・`requestPictureInPicture()` の resolve・reject | `Active`。reject は [`failure_from_name`] |
//! | 終了・小窓側で閉じた | `leavepictureinpicture`・`exitPictureInPicture()` の resolve | `Exited`（失敗ではない） |
//! | ページを離れる | `pagehide`（bfcache を含む）だけ | 自分の小窓を閉じて `Stopping`（期限は呼び出し側）。`visibilitychange` では閉じない |
//!
//! PiP API は web-sys では unstable のため `Reflect` + `Function` で呼ぶ。`requestPictureInPicture()` は呼ばれた中で、表の借用の外から
//! 同期に呼ぶ（transient activation を保つ）。状態が変わったら借用を外してから持ち主の `on_change` を呼ぶ。期限は呼び出し側が測る。
//! 準備・開始・終了の確定は [`settle`] を通し、`Failed` なら資源をその場で解放する（公開入口には driver の解放が無いため）。
//! 例外は `name` だけを読み、`message` は読まない。

use std::time::Duration;

#[cfg(any(target_arch = "wasm32", test))]
use crate::contract::PipPhase;
use crate::contract::{PipFailure, frame_color};

/// `DOMException.name` → 失敗の種別。
fn failure_from_name(name: &str) -> PipFailure {
    match name {
        "NotAllowedError" => PipFailure::NotAllowed,
        "NotSupportedError" => PipFailure::Unsupported,
        _ => PipFailure::Internal,
    }
}

/// 準備できるか。`pictureInPictureEnabled`・`requestPictureInPicture`・`captureStream` がすべて揃ったときだけ。
fn can_prepare(enabled: bool, has_request: bool, has_capture: bool) -> bool {
    enabled && has_request && has_capture
}

/// 準備からの経過ミリ秒（`performance.now()` の差）に対する色。負・NaN は 0 とみなす。
pub(crate) fn color_at(elapsed_ms: f64) -> [u8; 3] {
    let ms = if elapsed_ms.is_finite() && elapsed_ms > 0.0 {
        elapsed_ms as u64
    } else {
        0
    };
    frame_color(Duration::from_millis(ms))
}

/// 確定待ちの `from` を `to` で確定する。`to` が `Failed` なら資源を取り出して返す（呼び出し側が表の借用の外で解放する。
/// snapshot の `Failed` は残す）。`from` でなければ何もせず `None`（遅れた確定・解放済み）。
#[cfg(any(target_arch = "wasm32", test))]
fn settle<R>(
    phase: &mut PipPhase,
    res: &mut Option<R>,
    from: PipPhase,
    to: PipPhase,
) -> Option<Option<R>> {
    if *phase != from {
        return None;
    }
    *phase = to;
    Some(if matches!(to, PipPhase::Failed(_)) {
        res.take()
    } else {
        None
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::WebPictureInPicture;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::{
        CanvasRenderingContext2d, EventTarget, HtmlCanvasElement, HtmlVideoElement, MediaStream,
        MediaStreamTrack,
    };

    use super::{can_prepare, color_at, failure_from_name, settle};
    use crate::contract::{
        FRAME_HEIGHT, FRAME_WIDTH, POLL_INTERVAL, PictureInPicture, PipFailure, PipPhase,
        PipSnapshot,
    };
    use crate::error::PictureInPictureError;

    /// 不可視 `<video>` の style。1px・透明・クリックを奪わない。
    const VIDEO_STYLE: &str =
        "position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none";
    const INTERNAL: PictureInPictureError = PictureInPictureError::Internal("picture_in_picture");
    const STALE: PictureInPictureError = PictureInPictureError::InvalidInput("picture_in_picture");

    type Listener = (EventTarget, &'static str, Closure<dyn FnMut()>);

    /// 1 世代ぶんの資源。[`free`] で解放する。
    struct Res {
        video: HtmlVideoElement,
        stream: MediaStream,
        /// 色の巡回（`setInterval`）。
        interval: Option<(i32, Closure<dyn FnMut()>)>,
        /// `<video>` の enter・leave と window の `pagehide`。
        listeners: Vec<Listener>,
    }

    struct Pip {
        generation: u64,
        phase: PipPhase,
        res: Option<Res>,
        /// `Starting` 中に届いた終了。開始の確定後に閉じる（契約表 2）。
        stop_after_start: bool,
        on_change: Rc<dyn Fn()>,
    }

    thread_local! {
        static PIPS: RefCell<HashMap<u64, Pip>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    /// Web の実装。`Send + Sync` のため id だけを持ち、JS の値は `PIPS` に置く。drop で資源を解放する。
    pub(crate) struct WebPictureInPicture {
        id: u64,
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn call(obj: &JsValue, method: &str) -> Result<JsValue, JsValue> {
        get(obj, method).dyn_into::<Function>()?.call0(obj)
    }

    fn document() -> JsValue {
        web_sys::window()
            .and_then(|w| w.document())
            .map_or(JsValue::UNDEFINED, JsValue::from)
    }

    fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    /// 今の小窓が `video` か（小窓はページに 1 つなので要素の一致で見る）。
    fn is_ours(video: &HtmlVideoElement) -> bool {
        get(&document(), "pictureInPictureElement") == JsValue::from(video.clone())
    }

    /// 自分の小窓を閉じる → タイマーを解く → 購読を外す → トラックを止める → `<video>` を除く。表の借用の外で呼ぶ。
    fn free(r: Res) {
        if is_ours(&r.video) {
            let _ = call(&document(), "exitPictureInPicture");
        }
        if let Some((h, cb)) = r.interval {
            if let Some(w) = web_sys::window() {
                w.clear_interval_with_handle(h);
            }
            spawn_local(async move { drop(cb) });
        }
        for (target, name, cb) in r.listeners {
            let _ = target.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
            // 実行中のコールバックの中から呼ばれうるため、`Closure` の drop は次のタスクへ延ばす。
            spawn_local(async move { drop(cb) });
        }
        for t in r.stream.get_tracks().iter() {
            if let Ok(t) = t.dyn_into::<MediaStreamTrack>() {
                t.stop();
            }
        }
        r.video.set_src_object(None);
        r.video.remove();
    }

    /// 今の世代なら `f` で書き換え、`true` を返したら借用の外で `on_change` を呼ぶ。
    fn on_event(id: u64, generation: u64, f: impl FnOnce(&mut Pip) -> bool) {
        let notify = PIPS.with(|t| {
            let mut t = t.borrow_mut();
            let p = t.get_mut(&id).filter(|p| p.generation == generation)?;
            f(p).then(|| Rc::clone(&p.on_change))
        });
        if let Some(f) = notify {
            f();
        }
    }

    /// 今の世代の確定待ち `from` を `to` で確定する。失敗なら資源を借用の外で解放してから `on_change` を呼ぶ（失敗の確定はすべてここ）。
    fn finish(id: u64, generation: u64, from: PipPhase, to: PipPhase) {
        let done = PIPS.with(|t| {
            let mut t = t.borrow_mut();
            let p = t.get_mut(&id).filter(|p| p.generation == generation)?;
            let taken = settle(&mut p.phase, &mut p.res, from, to)?;
            Some((taken, Rc::clone(&p.on_change)))
        });
        let Some((taken, notify)) = done else { return };
        if let Some(r) = taken {
            free(r);
        }
        notify();
    }

    /// Promise の結果を `done` へ流す。同期の例外も同じ写し方。Promise でなければイベントの確定を待つ。
    fn watch(ret: Result<JsValue, JsValue>, done: impl FnOnce(Result<(), PipFailure>) + 'static) {
        let name = |e: JsValue| failure_from_name(&get(&e, "name").as_string().unwrap_or_default());
        match ret.map(|v| v.dyn_into::<Promise>()) {
            Ok(Ok(p)) => {
                spawn_local(async move { done(JsFuture::from(p).await.map(drop).map_err(name)) })
            }
            Ok(Err(_)) => {}
            Err(e) => done(Err(name(e))),
        }
    }

    /// 開始の確定（enter・resolve・reject）。先に来た 1 つだけを反映し、飛行中に届いた終了はここで行う。
    fn started(id: u64, generation: u64, r: Result<(), PipFailure>) {
        let stop = PIPS.with(|t| {
            let mut t = t.borrow_mut();
            let p = t
                .get_mut(&id)
                .filter(|p| p.generation == generation && p.phase == PipPhase::Starting)?;
            Some(std::mem::take(&mut p.stop_after_start))
        });
        match (stop, r) {
            (None, _) => {}
            (Some(true), Ok(())) => close(id, generation, true),
            (Some(_), r) => finish(
                id,
                generation,
                PipPhase::Starting,
                r.map_or_else(PipPhase::Failed, |()| PipPhase::Active),
            ),
        }
    }

    /// 小窓をやめる（`stop`・`pagehide`・飛行中の終了）。`Starting` なら確定後へ延ばす。
    /// 自分の小窓なら閉じて `Stopping`、出ていなければ `Exited`。`after_start` は開始の確定直後（`Starting` でも延ばさない）。
    fn close(id: u64, generation: u64, after_start: bool) {
        let video = PIPS.with(|t| {
            let mut t = t.borrow_mut();
            let p = t.get_mut(&id).filter(|p| p.generation == generation)?;
            if p.phase == PipPhase::Starting && !after_start {
                p.stop_after_start = true;
                return None;
            }
            // 閉じる要求は出済み（`pagehide` の後に持ち主が `stop` で追う等）。確定は出済みの要求の側で待つ。
            if p.phase == PipPhase::Stopping {
                return None;
            }
            p.res.as_ref().map(|r| r.video.clone())
        });
        let Some(video) = video else { return };
        if !is_ours(&video) {
            return on_event(id, generation, |p| {
                // 小窓が出ていなければすぐ `Exited`（`Starting` は上で延ばした。開始の確定直後だけここへ来る）。
                let live = matches!(
                    p.phase,
                    PipPhase::Ready | PipPhase::Starting | PipPhase::Active | PipPhase::Stopping
                );
                if live {
                    p.phase = PipPhase::Exited;
                }
                live
            });
        }
        on_event(id, generation, |p| {
            p.phase = PipPhase::Stopping;
            true
        });
        watch(call(&document(), "exitPictureInPicture"), move |r| {
            let to = r.map_or_else(PipPhase::Failed, |()| PipPhase::Exited);
            finish(id, generation, PipPhase::Stopping, to)
        });
    }

    fn listen(
        out: &mut Vec<Listener>,
        target: EventTarget,
        name: &'static str,
        f: impl FnMut() + 'static,
    ) {
        let cb: Closure<dyn FnMut()> = Closure::new(f);
        if target
            .add_event_listener_with_callback(name, cb.as_ref().unchecked_ref())
            .is_ok()
        {
            out.push((target, name, cb));
        }
    }

    fn paint(ctx: &CanvasRenderingContext2d, c: [u8; 3]) {
        ctx.set_fill_style_str(&format!("rgb({},{},{})", c[0], c[1], c[2]));
        ctx.fill_rect(0.0, 0.0, FRAME_WIDTH as f64, FRAME_HEIGHT as f64);
    }

    /// `<canvas>` の `captureStream` を `<video>` に入れて body に置き、購読と色の巡回を付ける。失敗しても作りかけを残さない。
    fn open(id: u64, generation: u64) -> Result<Res, PictureInPictureError> {
        let doc = web_sys::window()
            .and_then(|w| w.document())
            .ok_or(PictureInPictureError::Unsupported)?;
        let make = |tag| doc.create_element(tag).ok();
        let canvas = make("canvas").and_then(|e| e.dyn_into::<HtmlCanvasElement>().ok());
        let video = make("video").and_then(|e| e.dyn_into::<HtmlVideoElement>().ok());
        let (Some(canvas), Some(video)) = (canvas, video) else {
            return Err(PictureInPictureError::Unsupported);
        };
        let enabled = get(&doc.clone().into(), "pictureInPictureEnabled").as_bool() == Some(true);
        let has_request = get(&video, "requestPictureInPicture").is_function();
        if !can_prepare(
            enabled,
            has_request,
            get(&canvas, "captureStream").is_function(),
        ) {
            return Err(PictureInPictureError::Unsupported);
        }
        canvas.set_width(FRAME_WIDTH);
        canvas.set_height(FRAME_HEIGHT);
        let ctx = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|c| c.dyn_into::<CanvasRenderingContext2d>().ok())
            .ok_or(INTERNAL)?;
        let stream = canvas.capture_stream().map_err(|_| INTERNAL)?;
        paint(&ctx, color_at(0.0));
        video.set_muted(true);
        let _ = video.set_attribute("playsinline", "");
        let _ = video.set_attribute("aria-hidden", "true");
        let _ = video.set_attribute("style", VIDEO_STYLE);
        video.set_src_object(Some(&stream));
        let mut res = Res {
            video,
            stream,
            interval: None,
            listeners: Vec::new(),
        };
        if doc
            .body()
            .is_none_or(|b| b.append_child(&res.video).is_err())
        {
            free(res);
            return Err(INTERNAL);
        }
        let et: EventTarget = res.video.clone().into();
        listen(
            &mut res.listeners,
            et.clone(),
            "enterpictureinpicture",
            move || started(id, generation, Ok(())),
        );
        listen(&mut res.listeners, et, "leavepictureinpicture", move || {
            on_event(id, generation, |p| {
                p.stop_after_start = false;
                let live = matches!(
                    p.phase,
                    PipPhase::Starting | PipPhase::Active | PipPhase::Stopping
                );
                if live {
                    p.phase = PipPhase::Exited;
                }
                live
            })
        });
        if let Some(w) = web_sys::window() {
            listen(&mut res.listeners, w.into(), "pagehide", move || {
                close(id, generation, false)
            });
        }
        // 色が変わったときだけ塗り直し、持ち主に知らせる（画面内プレビューの取り直し）。
        let t0 = now_ms();
        let mut last = color_at(0.0);
        let tick: Closure<dyn FnMut()> = Closure::new(move || {
            let c = color_at(now_ms() - t0);
            if c != last {
                last = c;
                paint(&ctx, c);
                on_event(id, generation, |_| true);
            }
        });
        let handle = web_sys::window().and_then(|w| {
            w.set_interval_with_callback_and_timeout_and_arguments_0(
                tick.as_ref().unchecked_ref(),
                POLL_INTERVAL.as_millis() as i32,
            )
            .ok()
        });
        let Some(h) = handle else {
            free(res);
            return Err(INTERNAL);
        };
        res.interval = Some((h, tick));
        Ok(res)
    }

    impl WebPictureInPicture {
        /// `on_change` は状態・映像の色が変わったときに呼ぶ。
        pub(crate) fn new(on_change: Rc<dyn Fn()>) -> Self {
            let id = NEXT_ID.with(|c| {
                let id = c.get();
                c.set(id + 1);
                id
            });
            let pip = Pip {
                generation: 0,
                phase: PipPhase::Idle,
                res: None,
                stop_after_start: false,
                on_change,
            };
            PIPS.with(|t| t.borrow_mut().insert(id, pip));
            Self { id }
        }

        /// 資源を表から取り出して借用の外で解放する。`remove` は表の行ごと外す。
        fn free_row(&self, remove: bool) {
            let taken = PIPS.with(|t| {
                let mut t = t.borrow_mut();
                if remove {
                    return t.remove(&self.id).and_then(|p| p.res);
                }
                let p = t.get_mut(&self.id)?;
                p.phase = PipPhase::Idle;
                p.stop_after_start = false;
                p.res.take()
            });
            if let Some(r) = taken {
                free(r);
            }
        }
    }

    impl Drop for WebPictureInPicture {
        fn drop(&mut self) {
            self.free_row(true);
        }
    }

    impl PictureInPicture for WebPictureInPicture {
        fn prepare(&self) -> Result<u64, PictureInPictureError> {
            let id = self.id;
            let generation = PIPS
                .with(|t| {
                    let mut t = t.borrow_mut();
                    let p = t.get_mut(&id)?;
                    p.generation += 1;
                    Some(p.generation)
                })
                .ok_or(INTERNAL)?;
            self.free_row(false);
            let res = open(id, generation)?;
            let video = res.video.clone();
            let stale = PIPS.with(|t| {
                let mut t = t.borrow_mut();
                let Some(p) = t.get_mut(&id).filter(|p| p.generation == generation) else {
                    return Some(res);
                };
                p.res = Some(res);
                p.phase = PipPhase::Preparing;
                None
            });
            if let Some(r) = stale {
                free(r);
                return Err(INTERNAL);
            }
            // 準備完了は `play()` の成功で確定する（`loadedmetadata` では確定しない）。
            let Ok(played) = video.play() else {
                self.free_row(false);
                return Err(INTERNAL);
            };
            spawn_local(async move {
                let to = match JsFuture::from(played).await {
                    Ok(_) => PipPhase::Ready,
                    Err(_) => PipPhase::Failed(PipFailure::Internal),
                };
                finish(id, generation, PipPhase::Preparing, to);
            });
            Ok(generation)
        }

        fn start(&self, generation: u64) -> Result<(), PictureInPictureError> {
            let id = self.id;
            let video = PIPS
                .with(|t| {
                    let mut t = t.borrow_mut();
                    let p = t.get_mut(&id).filter(|p| {
                        p.generation == generation
                            && matches!(p.phase, PipPhase::Ready | PipPhase::Exited)
                    })?;
                    let v = p.res.as_ref()?.video.clone();
                    p.phase = PipPhase::Starting;
                    p.stop_after_start = false;
                    Some(v)
                })
                .ok_or(STALE)?;
            // transient activation を保つため、呼ばれた中で同期に呼ぶ。
            watch(call(&video, "requestPictureInPicture"), move |r| {
                started(id, generation, r)
            });
            Ok(())
        }

        fn stop(&self, generation: u64) -> Result<(), PictureInPictureError> {
            let ok = PIPS.with(|t| {
                t.borrow()
                    .get(&self.id)
                    .is_some_and(|p| p.generation == generation && p.res.is_some())
            });
            if !ok {
                return Err(STALE);
            }
            close(self.id, generation, false);
            Ok(())
        }

        fn snapshot(&self) -> PipSnapshot {
            PIPS.with(|t| {
                let t = t.borrow();
                let p = t.get(&self.id);
                PipSnapshot {
                    generation: p.map_or(0, |p| p.generation),
                    phase: p.map_or(PipPhase::Idle, |p| p.phase),
                }
            })
        }

        /// 自分の小窓を閉じ、資源をすべて解放して `Idle` に戻す。冪等。
        fn shutdown(&self) {
            self.free_row(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::FRAME_COLORS;

    #[test]
    fn failure_mapping() {
        assert_eq!(failure_from_name("NotAllowedError"), PipFailure::NotAllowed);
        assert_eq!(
            failure_from_name("NotSupportedError"),
            PipFailure::Unsupported
        );
        assert_eq!(failure_from_name("InvalidStateError"), PipFailure::Internal);
        assert_eq!(failure_from_name(""), PipFailure::Internal);
    }

    #[test]
    fn prepare_needs_all_three() {
        assert!(can_prepare(true, true, true));
        assert!(!can_prepare(false, true, true));
        assert!(!can_prepare(true, false, true));
        assert!(!can_prepare(true, true, false));
    }

    /// 準備（`play()`）・開始・終了の拒否は `Failed` を残して資源を取り出す（公開入口でも解放される）。成功・遅れた確定は取り出さない。
    #[test]
    fn failure_takes_resources_and_keeps_failed() {
        for from in [PipPhase::Preparing, PipPhase::Starting, PipPhase::Stopping] {
            let failed = PipPhase::Failed(PipFailure::Internal);
            let (mut phase, mut res) = (from, Some(()));
            assert_eq!(settle(&mut phase, &mut res, from, failed), Some(Some(())));
            assert_eq!((phase, res), (failed, None));
            // 2 回目（解放済み・遅れた確定）は何もしない。
            assert_eq!(settle(&mut phase, &mut res, from, failed), None);
            assert_eq!(phase, failed);
        }
        let (mut phase, mut res) = (PipPhase::Preparing, Some(()));
        assert_eq!(
            settle(&mut phase, &mut res, PipPhase::Preparing, PipPhase::Ready),
            Some(None)
        );
        assert_eq!((phase, res), (PipPhase::Ready, Some(())));
    }

    #[test]
    fn color_follows_interval_and_survives_bad_clock() {
        assert_eq!(color_at(0.0), FRAME_COLORS[0]);
        assert_eq!(color_at(999.0), FRAME_COLORS[0]);
        assert_eq!(color_at(1000.0), FRAME_COLORS[1]);
        assert_eq!(color_at(5000.0), FRAME_COLORS[0]);
        assert_eq!(color_at(-5.0), FRAME_COLORS[0]);
        assert_eq!(color_at(f64::NAN), FRAME_COLORS[0]);
    }
}

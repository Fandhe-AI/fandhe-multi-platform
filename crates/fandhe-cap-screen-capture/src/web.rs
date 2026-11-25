//! 画面の録画の Web 実装（`getDisplayMedia` + `MediaRecorder`、旧 #1338。#1513 で `fandhe-web-dom` から移した）。
//!
//! `driver` の `platform_screen_capture()` の wasm32 分岐が返すエンジン（[`WebScreenCapturer`]）と、DOM 出力の画面
//! （`driver` の wasm32 版 `screen_capture_effect`）が [`start`] で要求 1 件を始める。結果は `driver` の slot へ 1 度だけ
//! 届け（`bridge::deliver`）、届けたことを渡した `notify` へ知らせる。画面の状態型には依存しない（画面への写像は `driver`）。
//! 契約（入口・写像・中断・資源）の正は `contract` の「Web（wasm32）」節。
//!
//! # 記録
//!
//! 画面共有のストリームと録画器はページに 1 つだけ持つ（記録 1 件）。確定（成功・失敗・キャンセル・`pagehide`・マウントの破棄）で
//! タイマーを解き、録画器と `ended` のハンドラを外し、トラックを止める（ブラウザの共有中の表示が消える）。共有の選択はページから
//! 閉じられないため、選択中に確定した要求は選択の応答が届くまで記録だけ残し、その間の [`start`] は busy で断る。
//!
//! # ログ（security.md A09）
//!
//! 例外は `name` だけを読む。`message`・トラックのラベル（共有した画面やタブの名前）・映像の中身は出力も保存もしない。

use std::time::Duration;

use crate::contract::{CaptureResult, build_capture_result};
use crate::error::ScreenCaptureError;
use fandhe_core::screens::screen_capture::MAX_CAPTURE_MS;

/// 写像表の「それ以外」。
pub(crate) const FAILED: &str = "screen_capture";
/// `start` の中の同期例外（`getDisplayMedia` の呼び出し・`pagehide` の登録）。
pub(crate) const START: &str = "screen_capture start";
/// 利用者の操作の直後でない（`InvalidStateError`）。
pub(crate) const NEEDS_GESTURE: &str = "screen_capture needs gesture";
/// `pagehide` で止めた（ネイティブの中断と同じ）。
pub(crate) const INTERRUPTED: &str = "screen_capture interrupted";

/// `max_duration` → `setTimeout` へ渡すミリ秒。1 ms 未満は `InvalidInput`、10 秒（`MAX_CAPTURE_MS`）で丸める（桁あふれを防ぐ）。
pub(crate) fn max_ms(max_duration: Duration) -> Result<u32, ScreenCaptureError> {
    match max_duration.as_millis().min(u128::from(MAX_CAPTURE_MS)) {
        0 => Err(ScreenCaptureError::InvalidInput),
        ms => Ok(ms as u32),
    }
}

/// `getDisplayMedia` の reject の `name` → 失敗。選択中に止めた要求（`cancel_requested`）は種類によらずキャンセル。
pub(crate) fn error_from_name(name: Option<&str>, cancel_requested: bool) -> ScreenCaptureError {
    if cancel_requested {
        return ScreenCaptureError::Cancelled;
    }
    match name {
        Some("NotAllowedError" | "PermissionDeniedError") => ScreenCaptureError::Cancelled,
        Some("InvalidStateError") => ScreenCaptureError::Internal(NEEDS_GESTURE),
        Some("NotSupportedError" | "TypeError") => ScreenCaptureError::Unsupported,
        _ => ScreenCaptureError::Internal(FAILED),
    }
}

/// `Blob.size`・mime・長さ → 結果。NaN・負値・非有限のサイズは 0 扱いで、0 バイト・0 ミリ秒は失敗（[`build_capture_result`]）。
pub(crate) fn result_from_blob(
    size: f64,
    mime: String,
    duration_ms: u64,
) -> Result<CaptureResult, ScreenCaptureError> {
    let size_bytes = if size.is_finite() && size > 0.0 {
        size as u64
    } else {
        0
    };
    build_capture_result(size_bytes, mime, duration_ms)
}

/// 録画器の mime → `Blob.type` → `application/octet-stream` の順で決める。
pub(crate) fn resolve_mime(recorder_mime: &str, blob_type: &str) -> String {
    [recorder_mime, blob_type]
        .into_iter()
        .find(|m| !m.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string()
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{Event, Owner, WebScreenCapturer, current, release_mount, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Duration;

    use js_sys::{Array, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::{MediaRecorder, MediaStream, MediaStreamTrack, RecordingState};

    use super::{
        FAILED, INTERRUPTED, START, error_from_name, max_ms, resolve_mime, result_from_blob,
    };
    use crate::contract::ScreenCapturer;
    use crate::driver::bridge;
    use crate::error::ScreenCaptureError as E;

    /// 要求の持ち主。マウントの破棄は自分のマウントの要求だけを止める（公開入口の要求には触れない）。
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Owner {
        Mount { mount: u64, generation: u64 },
        Public,
    }

    /// 持ち主への知らせ。`Elapsed` は録画の開始からのミリ秒（画面だけ、1 秒ごと）、`Settled` は slot へ結果を届けた。
    pub(crate) enum Event {
        Elapsed(u64),
        Settled,
    }

    type Notify = Rc<dyn Fn(Event)>;

    /// 要求 1 件。資源は [`release`] がまとめて放す。
    struct Session {
        id: u64,
        owner: Owner,
        /// 確定済み（資源は解放済み）。以後の通知はすべて捨てる。
        settled: bool,
        /// `getDisplayMedia` の応答待ち。確定済みでも応答が届くまで記録を残す（busy）。
        selecting: bool,
        /// 選択中に止められた。ストリームが届いたら録画せずにキャンセルで確定する。
        cancel_requested: bool,
        max_ms: u32,
        stream: Option<MediaStream>,
        recorder: Option<MediaRecorder>,
        chunks: Array,
        /// `start()` の直前の `performance.now()`。
        started_ms: f64,
        timeout_id: Option<i32>,
        interval_id: Option<i32>,
        // 記録を外すまで JS から呼べる状態を保つ（`forget()` はしない）。
        handlers_keep: Vec<Closure<dyn FnMut(JsValue)>>,
        timers_keep: Vec<Closure<dyn FnMut()>>,
        notify: Notify,
    }

    thread_local! {
        static CURRENT: RefCell<Option<Session>> = const { RefCell::new(None) };
        static PAGEHIDE: Cell<bool> = const { Cell::new(false) };
    }

    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    fn has_function(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name)).is_ok_and(|v| v.is_function())
    }

    fn error_name(err: &JsValue) -> Option<String> {
        Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    fn stop_tracks(stream: &MediaStream) {
        for track in stream.get_tracks().iter() {
            if let Ok(track) = track.dyn_into::<MediaStreamTrack>() {
                track.set_onended(None);
                track.stop();
            }
        }
    }

    /// タイマーを解き、録画器のハンドラを外し（`Blob` は集めない）、トラックを止める。
    fn release(s: &mut Session) {
        if let Some(w) = web_sys::window() {
            if let Some(id) = s.timeout_id.take() {
                w.clear_timeout_with_handle(id);
            }
            if let Some(id) = s.interval_id.take() {
                w.clear_interval_with_handle(id);
            }
        }
        if let Some(r) = s.recorder.take() {
            r.set_ondataavailable(None);
            r.set_onstop(None);
            r.set_onerror(None);
        }
        if let Some(stream) = s.stream.take() {
            stop_tracks(&stream);
        }
        s.handlers_keep.clear();
        s.timers_keep.clear();
    }

    /// 未確定の `id` を確定して資源を放す。`result` があれば slot へ届けて持ち主へ知らせる（借用の外で）。
    /// `None` はマウントの破棄で、何も届けない（slot は `driver` が空ける）。確定したら `true`。
    fn settle(id: u64, result: Option<bridge::Outcome>) -> bool {
        let notify = CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            let s = c.as_mut().filter(|s| s.id == id && !s.settled)?;
            s.settled = true;
            release(s);
            let notify = s.notify.clone();
            if !s.selecting {
                *c = None;
            }
            Some(notify)
        });
        let Some(notify) = notify else {
            return false;
        };
        if let Some(r) = result {
            bridge::deliver(id, r);
            notify(Event::Settled);
        }
        true
    }

    /// 持ち主 `owner` の未確定の要求の id。
    pub(crate) fn current(owner: Owner) -> Option<u64> {
        CURRENT.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|s| s.owner == owner && !s.settled)
                .map(|s| s.id)
        })
    }

    /// マウント破棄時に、そのマウントの要求を止めて捨てる。捨てた要求の id を返す（`driver` が slot を空ける）。
    pub(crate) fn release_mount(mount: u64) -> Option<u64> {
        let id = CURRENT.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|s| {
                    !s.settled && matches!(s.owner, Owner::Mount { mount: m, .. } if m == mount)
                })
                .map(|s| s.id)
        })?;
        settle(id, None).then_some(id)
    }

    /// 録画中なら `MediaRecorder.stop()`（結果は `onstop` で集める）。選択中なら印を付ける。id が違えば何もしない。
    fn stop(id: u64) {
        let recorder = CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            let s = c.as_mut().filter(|s| s.id == id && !s.settled)?;
            if s.recorder.is_none() {
                s.cancel_requested = true;
            }
            s.recorder.clone()
        });
        if let Some(r) = recorder
            && r.state() == RecordingState::Recording
        {
            let _ = r.stop();
        }
    }

    /// `pagehide` で途中の要求を中断として確定する。リスナーは初回の開始で付け、ページの寿命まで持つ。
    fn listen_pagehide(w: &web_sys::Window) -> bool {
        if PAGEHIDE.with(Cell::get) {
            return true;
        }
        let cb: Closure<dyn FnMut()> = Closure::new(|| {
            let open = CURRENT.with(|c| c.borrow().as_ref().filter(|s| !s.settled).map(|s| s.id));
            if let Some(id) = open {
                settle(id, Some(Err(E::Internal(INTERRUPTED))));
            }
        });
        if w.add_event_listener_with_callback("pagehide", cb.as_ref().unchecked_ref())
            .is_err()
        {
            return false;
        }
        cb.forget();
        PAGEHIDE.with(|p| p.set(true));
        true
    }

    /// 要求を始める。検査と `getDisplayMedia()` の呼び出しは同期で行い（transient activation の内側）、失敗は `Err`
    /// （結果は届かない）。成功したら結果は slot へ 1 度だけ届き、`notify` に `Settled` が来る。
    pub(crate) fn start(
        id: u64,
        max_duration: Duration,
        owner: Owner,
        notify: Notify,
    ) -> Result<(), E> {
        let max_ms = max_ms(max_duration)?;
        if CURRENT.with(|c| c.borrow().is_some()) {
            return Err(E::Internal("busy"));
        }
        let w = web_sys::window().ok_or(E::Unsupported)?;
        if !w.is_secure_context() {
            return Err(E::Unsupported);
        }
        let media = w.navigator().media_devices().map_err(|_| E::Unsupported)?;
        // 型に現れない JS 側の実態を境界で確かめる（security.md A03）。
        if !has_function(media.as_ref(), "getDisplayMedia")
            || !has_function(&js_sys::global(), "MediaRecorder")
        {
            return Err(E::Unsupported);
        }
        // 登録できなければ離脱後の録画を止められないため、始めない。
        if !listen_pagehide(&w) {
            return Err(E::Internal(START));
        }
        let promise = media.get_display_media().map_err(|_| E::Internal(START))?;
        CURRENT.with(|c| {
            *c.borrow_mut() = Some(Session {
                id,
                owner,
                settled: false,
                selecting: true,
                cancel_requested: false,
                max_ms,
                stream: None,
                recorder: None,
                chunks: Array::new(),
                started_ms: 0.0,
                timeout_id: None,
                interval_id: None,
                handlers_keep: Vec::new(),
                timers_keep: Vec::new(),
                notify,
            });
        });
        spawn_local(async move {
            let answer = JsFuture::from(promise).await;
            // 選択の応答が届いた。確定済み（キャンセル以外の停止・中断・マウントの破棄）なら記録を外すだけ。
            let (gone, cancel) = CURRENT.with(|c| {
                let mut c = c.borrow_mut();
                match c.as_mut() {
                    Some(s) if s.id == id => {
                        s.selecting = false;
                        if s.settled {
                            *c = None;
                            (true, false)
                        } else {
                            (false, s.cancel_requested)
                        }
                    }
                    _ => (true, false),
                }
            });
            match answer {
                Ok(v) => {
                    let stream = v.dyn_into::<MediaStream>().ok();
                    match stream {
                        // 共有表示を残さない。
                        Some(s) if gone || cancel => {
                            stop_tracks(&s);
                            if !gone {
                                settle(id, Some(Err(E::Cancelled)));
                            }
                        }
                        Some(s) => start_recorder(id, s),
                        None if !gone => {
                            settle(id, Some(Err(E::Internal(FAILED))));
                        }
                        None => {}
                    }
                }
                Err(e) if !gone => {
                    settle(
                        id,
                        Some(Err(error_from_name(error_name(&e).as_deref(), cancel))),
                    );
                }
                Err(_) => {}
            }
        });
        Ok(())
    }

    /// 共有が許可された後の続き（録画器の構築・配線・`start()`・タイマー）。
    fn start_recorder(id: u64, stream: MediaStream) {
        let Ok(recorder) = MediaRecorder::new_with_media_stream(&stream) else {
            stop_tracks(&stream);
            settle(id, Some(Err(E::Unsupported)));
            return;
        };
        let Some((max_ms, notify, is_screen)) = CURRENT.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|s| s.id == id && !s.settled)
                .map(|s| {
                    (
                        s.max_ms,
                        s.notify.clone(),
                        matches!(s.owner, Owner::Mount { .. }),
                    )
                })
        }) else {
            stop_tracks(&stream);
            return;
        };

        let chunks = Array::new();
        let sink = chunks.clone();
        let on_data = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            if let Some(blob) = e
                .dyn_into::<web_sys::BlobEvent>()
                .ok()
                .and_then(|e| e.data())
            {
                sink.push(&blob);
            }
        });
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        // 確定は Closure の外で記録を落とすため `spawn_local` へ逃がす。
        let on_stop = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            spawn_local(async move { finish_recording(id) });
        });
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            spawn_local(async move {
                settle(id, Some(Err(E::Internal(FAILED))));
            });
        });
        recorder.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        let mut handlers = vec![on_data, on_stop, on_error];
        // ブラウザの「共有を停止」。契約上は成功なので通常の停止へつなぐ。
        for track in stream.get_video_tracks().iter() {
            if let Ok(track) = track.dyn_into::<MediaStreamTrack>() {
                let on_ended = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| stop(id));
                track.set_onended(Some(on_ended.as_ref().unchecked_ref()));
                handlers.push(on_ended);
            }
        }

        let started_ms = now();
        if recorder.start().is_err() {
            recorder.set_ondataavailable(None);
            recorder.set_onstop(None);
            recorder.set_onerror(None);
            stop_tracks(&stream);
            settle(id, Some(Err(E::Internal(FAILED))));
            return;
        }

        let w = web_sys::window();
        let on_timeout = Closure::<dyn FnMut()>::new(move || stop(id));
        let timeout_id = w.as_ref().and_then(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_0(
                on_timeout.as_ref().unchecked_ref(),
                max_ms as i32,
            )
            .ok()
        });
        let mut timers = vec![on_timeout];
        // 経過の表示は画面だけ。同意の選択中は進めない（録画の開始から測る）。
        let interval_id = if is_screen {
            let on_tick = Closure::<dyn FnMut()>::new(move || {
                let elapsed = (now() - started_ms).max(0.0) as u64;
                notify(Event::Elapsed(elapsed));
            });
            let id = w.as_ref().and_then(|w| {
                w.set_interval_with_callback_and_timeout_and_arguments_0(
                    on_tick.as_ref().unchecked_ref(),
                    1_000,
                )
                .ok()
            });
            timers.push(on_tick);
            id
        } else {
            None
        };

        CURRENT.with(|c| {
            if let Some(s) = c.borrow_mut().as_mut().filter(|s| s.id == id) {
                s.stream = Some(stream);
                s.recorder = Some(recorder);
                s.chunks = chunks;
                s.started_ms = started_ms;
                s.timeout_id = timeout_id;
                s.interval_id = interval_id;
                s.handlers_keep = handlers;
                s.timers_keep = timers;
            }
        });
    }

    /// `onstop` の続き。集めた `Blob` のサイズと mime と長さを結果にする（映像の中身は読まない）。
    fn finish_recording(id: u64) {
        let Some((chunks, recorder_mime, started_ms)) = CURRENT.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|s| s.id == id && !s.settled)
                .map(|s| {
                    (
                        s.chunks.clone(),
                        s.recorder
                            .as_ref()
                            .map(|r| r.mime_type())
                            .unwrap_or_default(),
                        s.started_ms,
                    )
                })
        }) else {
            return;
        };
        let duration_ms = (now() - started_ms).max(0.0) as u64;
        let result = match web_sys::Blob::new_with_blob_sequence(&chunks) {
            Ok(blob) => result_from_blob(
                blob.size(),
                resolve_mime(&recorder_mime, &blob.type_()),
                duration_ms,
            ),
            Err(_) => Err(E::Internal(FAILED)),
        };
        settle(id, Some(result));
    }

    /// `platform_screen_capture()` の wasm32 分岐が返すエンジン（公開入口 `begin_capture` が使う）。状態はページの
    /// スレッドの `thread_local` に置くため、型そのものは何も持たない。
    pub(crate) struct WebScreenCapturer;

    impl ScreenCapturer for WebScreenCapturer {
        fn start(&self, request_id: u64, max_duration: Duration) -> Result<(), E> {
            start(
                request_id,
                max_duration,
                Owner::Public,
                Rc::new(|e| {
                    if matches!(e, Event::Settled) {
                        fandhe_runtime::request_repaint();
                    }
                }),
            )
        }

        fn stop(&self, request_id: u64) -> Result<(), E> {
            stop(request_id);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_ms_rejects_sub_millisecond_and_clamps() {
        assert_eq!(
            max_ms(Duration::from_micros(999)),
            Err(ScreenCaptureError::InvalidInput)
        );
        assert_eq!(max_ms(Duration::from_millis(1)), Ok(1));
        assert_eq!(max_ms(Duration::from_secs(3)), Ok(3_000));
        assert_eq!(max_ms(Duration::MAX), Ok(MAX_CAPTURE_MS as u32));
    }

    #[test]
    fn error_names_map_to_contract() {
        type E = ScreenCaptureError;
        assert_eq!(error_from_name(Some("AbortError"), true), E::Cancelled);
        for n in ["NotAllowedError", "PermissionDeniedError"] {
            assert_eq!(error_from_name(Some(n), false), E::Cancelled);
        }
        assert_eq!(
            error_from_name(Some("InvalidStateError"), false),
            E::Internal(NEEDS_GESTURE)
        );
        for n in ["NotSupportedError", "TypeError"] {
            assert_eq!(error_from_name(Some(n), false), E::Unsupported);
        }
        assert_eq!(error_from_name(Some("X"), false), E::Internal(FAILED));
        assert_eq!(error_from_name(None, false), E::Internal(FAILED));
    }

    #[test]
    fn blob_zero_nan_negative_and_zero_duration_fail() {
        for size in [0.0, f64::NAN, -1.0, f64::INFINITY] {
            assert!(result_from_blob(size, "video/webm".into(), 1_000).is_err());
        }
        assert!(result_from_blob(10.0, "video/webm".into(), 0).is_err());
        let r = result_from_blob(1234.0, "video/webm".into(), 5_000).expect("成功");
        assert_eq!((r.size_bytes, r.duration_ms), (1234, 5_000));
    }

    #[test]
    fn mime_falls_back_in_order() {
        assert_eq!(resolve_mime("video/webm", "video/mp4"), "video/webm");
        assert_eq!(resolve_mime("", "video/mp4"), "video/mp4");
        assert_eq!(resolve_mime("", ""), "application/octet-stream");
    }
}

//! マイク録音の Web 実装（`getUserMedia` + `MediaRecorder`、旧 #958。#1513 で `fandhe-web-dom` から移した）。
//!
//! 公開入口（`driver` の `begin_mic_record` 系の wasm32 分岐）と DOM 出力の画面（`driver` の wasm32 版 `mic_record_effect`）が
//! [`start`] で要求 1 件を始める。結果は `driver` の slot へ 1 度だけ届け（`bridge::deliver`）、届けたことを渡した `notify` へ知らせる。
//! 画面の状態型には依存しない（画面への写像は `driver`）。契約（入口・写像・中断・資源）の正は `contract` の「Web（wasm32）」節。
//!
//! # 記録
//!
//! マイクのストリームと録音器はページに 1 つだけ持つ（記録 1 件）。確定（成功・失敗・キャンセル・discard・`pagehide`・マウントの破棄）で
//! タイマーを解き、録音器のハンドラを外して止め、トラックを止める（マイクの使用中の表示が消える）。許可ダイアログはページから閉じられない
//! ため、応答待ちの間に確定した要求は応答が届くまで記録だけ残し、その間の [`start`] は busy で断る。届いたストリームはすぐ止める。
//!
//! # ログ（security.md A09）
//!
//! 例外は `name` だけを読む。`message`・デバイス名・録音のバイト列は出力も保存もしない。バイト列は slot へ届けるまでの間だけ持つ。

use crate::contract::MAX_RECORDING_BYTES;
use crate::error::MicRecordError;

/// 写像表の「それ以外」（`onerror`・`arrayBuffer()` の reject・`start()` の失敗）。
pub(crate) const FAILED: &str = "mic_record";
/// `start` の中の同期例外（`getUserMedia` の呼び出し・`pagehide` の登録）。
pub(crate) const START: &str = "mic_record start";
/// 進行中・応答待ちの要求がある（ネイティブの busy と同じ識別子）。
pub(crate) const BUSY: &str = "mic_record busy";
/// `pagehide` で止めた（ネイティブの中断と同じ識別子）。
pub(crate) const INTERRUPTED: &str = "mic_record interrupted";

/// `getUserMedia` の reject の `name` → 失敗。応答待ちに止めた要求（`cancel_requested`）は種類によらずキャンセル。
pub(crate) fn error_from_name(name: Option<&str>, cancel_requested: bool) -> MicRecordError {
    if cancel_requested {
        return MicRecordError::Cancelled("mic_record");
    }
    match name {
        Some("NotAllowedError" | "PermissionDeniedError") => MicRecordError::PermissionDenied,
        Some("NotFoundError" | "OverconstrainedError" | "NotSupportedError" | "SecurityError") => {
            MicRecordError::Unsupported
        }
        _ => MicRecordError::Internal(FAILED),
    }
}

/// マイクが見つからない reject か（画面だけが「マイクが見つかりません」を出し分けるための印。公開入口は `Unsupported` のまま）。
pub(crate) fn is_no_device(name: Option<&str>) -> bool {
    matches!(name, Some("NotFoundError" | "OverconstrainedError"))
}

/// 中身を読む前の `Blob.size` の検査。NaN・負値・非有限・0 は空、[`MAX_RECORDING_BYTES`] 超は大きすぎ（`build_recording` と同じ識別子）。
pub(crate) fn check_blob_size(size: f64) -> Result<(), MicRecordError> {
    if !(size.is_finite() && size > 0.0) {
        return Err(MicRecordError::InvalidInput("mic_record bytes"));
    }
    if size > MAX_RECORDING_BYTES as f64 {
        return Err(MicRecordError::InvalidInput("mic_record size"));
    }
    Ok(())
}

/// 録音器の mime → `Blob.type` → `application/octet-stream` の順で決める（Safari は `start()` 前の `mimeType` が空になりうる）。
pub(crate) fn resolve_mime(recorder_mime: &str, blob_type: &str) -> String {
    [recorder_mime, blob_type]
        .into_iter()
        .find(|m| !m.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string()
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    Event, Owner, current, discard, release_mount, start, start_public, stop,
};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Duration;

    use js_sys::{Array, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::{
        MediaRecorder, MediaStream, MediaStreamConstraints, MediaStreamTrack, RecordingState,
    };

    use super::{
        BUSY, FAILED, INTERRUPTED, START, check_blob_size, error_from_name, is_no_device,
        resolve_mime,
    };
    use crate::contract::build_recording;
    use crate::driver::bridge;
    use crate::error::MicRecordError as E;

    /// 要求の持ち主。マウントの破棄は自分のマウントの要求だけを止める（公開入口の要求には触れない）。
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Owner {
        Mount { mount: u64, generation: u64 },
        Public,
    }

    /// 持ち主への知らせ。`Elapsed` は録音の開始からのミリ秒（画面だけ、1 秒ごと）、`Settled` は slot へ結果を届けた
    /// （`no_device` はマイクが見つからない reject だったか。画面の文言の出し分けだけに使う）。
    pub(crate) enum Event {
        Elapsed(u64),
        Settled { no_device: bool },
    }

    type Notify = Rc<dyn Fn(Event)>;

    /// 要求 1 件。資源は [`release`] がまとめて放す。
    struct Session {
        id: u64,
        owner: Owner,
        /// 確定済み（資源は解放済み）。以後の通知はすべて捨てる。
        settled: bool,
        /// `getUserMedia` の応答待ち。確定済みでも応答が届くまで記録を残す（busy）。
        awaiting: bool,
        /// 応答待ちに止められた。ストリームが届いたら録音せずにキャンセルで確定する。
        cancel_requested: bool,
        max_ms: i32,
        stream: Option<MediaStream>,
        recorder: Option<MediaRecorder>,
        chunks: Array,
        /// `start()` の直前の `performance.now()`。
        started_ms: f64,
        timeout_id: Option<i32>,
        interval_id: Option<i32>,
        // 記録を外すまで JS から呼べる状態を保つ（`forget()` はしない。録音ごとに Wasm ヒープへ溜めない）。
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
                track.stop();
            }
        }
    }

    /// タイマーを解き、録音器のハンドラを外して止め（`Blob` は集めない）、トラックを止める。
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
            if r.state() == RecordingState::Recording {
                let _ = r.stop();
            }
        }
        if let Some(stream) = s.stream.take() {
            stop_tracks(&stream);
        }
        s.handlers_keep.clear();
        s.timers_keep.clear();
    }

    /// 未確定の `id` を確定して資源を放す。`result` があれば slot へ届けて持ち主へ知らせる（借用の外で）。
    /// `None` は discard・マウントの破棄で、何も届けない（slot は `driver` が空ける）。確定したら `true`。
    fn settle(id: u64, result: Option<bridge::Outcome>, no_device: bool) -> bool {
        let notify = CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            let s = c.as_mut().filter(|s| s.id == id && !s.settled)?;
            s.settled = true;
            release(s);
            let notify = s.notify.clone();
            if !s.awaiting {
                *c = None;
            }
            Some(notify)
        });
        let Some(notify) = notify else {
            return false;
        };
        if let Some(r) = result {
            bridge::deliver(id, r);
            notify(Event::Settled { no_device });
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
        settle(id, None, false).then_some(id)
    }

    /// 公開入口の discard（記録は `driver` が捨てた後）。止めて何も届けない。応答待ちなら応答が届くまで次の開始を busy にする。
    pub(crate) fn discard(id: u64) {
        settle(id, None, false);
    }

    /// `id` が未確定なら停止を求めて `true`。録音中なら `MediaRecorder.stop()`（結果は `onstop` で集める）、応答待ちなら印を付ける。
    pub(crate) fn stop(id: u64) -> bool {
        let found = CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            let s = c.as_mut().filter(|s| s.id == id && !s.settled)?;
            if s.recorder.is_none() {
                s.cancel_requested = true;
            }
            Some(s.recorder.clone())
        });
        let Some(recorder) = found else {
            return false;
        };
        if let Some(r) = recorder
            && r.state() == RecordingState::Recording
        {
            let _ = r.stop();
        }
        true
    }

    /// `pagehide` で途中の要求を中断として確定する。`hidden` では止めない。リスナーは初回の開始で付け、ページの寿命まで持つ。
    fn listen_pagehide(w: &web_sys::Window) -> bool {
        if PAGEHIDE.with(Cell::get) {
            return true;
        }
        let cb: Closure<dyn FnMut()> = Closure::new(|| {
            let open = CURRENT.with(|c| c.borrow().as_ref().filter(|s| !s.settled).map(|s| s.id));
            if let Some(id) = open {
                settle(id, Some(Err(E::Internal(INTERRUPTED))), false);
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

    /// 要求を始める。検査と `getUserMedia()` の呼び出しは同期で行い、失敗は `Err`（結果は届かない）。成功したら結果は slot へ
    /// 1 度だけ届き、`notify` に `Settled` が来る。`max` は `driver::clamp_max_duration` で検証して丸める。
    pub(crate) fn start(id: u64, max: Duration, owner: Owner, notify: Notify) -> Result<(), E> {
        let max_ms = crate::driver::clamp_max_duration(max)?.as_millis() as i32;
        if CURRENT.with(|c| c.borrow().is_some()) {
            return Err(E::Internal(BUSY));
        }
        let w = web_sys::window().ok_or(E::Unsupported)?;
        if !w.is_secure_context() {
            return Err(E::Unsupported);
        }
        let media = w.navigator().media_devices().map_err(|_| E::Unsupported)?;
        // 型に現れない JS 側の実態を境界で確かめる（security.md A03）。
        if !has_function(media.as_ref(), "getUserMedia")
            || !has_function(&js_sys::global(), "MediaRecorder")
        {
            return Err(E::Unsupported);
        }
        // 登録できなければ離脱後の録音を止められないため、始めない。
        if !listen_pagehide(&w) {
            return Err(E::Internal(START));
        }
        let constraints = MediaStreamConstraints::new();
        constraints.set_audio_bool(true);
        let promise = media
            .get_user_media_with_constraints(&constraints)
            .map_err(|_| E::Internal(START))?;
        CURRENT.with(|c| {
            *c.borrow_mut() = Some(Session {
                id,
                owner,
                settled: false,
                awaiting: true,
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
            // 許可の応答が届いた。確定済み（discard・中断・マウントの破棄）なら記録を外すだけ。
            let (gone, cancel) = CURRENT.with(|c| {
                let mut c = c.borrow_mut();
                match c.as_mut() {
                    Some(s) if s.id == id => {
                        s.awaiting = false;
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
                Ok(v) => match v.dyn_into::<MediaStream>().ok() {
                    // マイクの表示を残さない。
                    Some(s) if gone || cancel => {
                        stop_tracks(&s);
                        if !gone {
                            settle(id, Some(Err(E::Cancelled("mic_record"))), false);
                        }
                    }
                    Some(s) => start_recorder(id, s),
                    None if !gone => {
                        settle(id, Some(Err(E::Internal(FAILED))), false);
                    }
                    None => {}
                },
                Err(e) if !gone => {
                    let name = error_name(&e);
                    let error = error_from_name(name.as_deref(), cancel);
                    let no_device = !cancel && is_no_device(name.as_deref());
                    settle(id, Some(Err(error)), no_device);
                }
                Err(_) => {}
            }
        });
        Ok(())
    }

    /// マイクが許可された後の続き（録音器の構築・配線・`start()`・タイマー）。
    fn start_recorder(id: u64, stream: MediaStream) {
        let Ok(recorder) = MediaRecorder::new_with_media_stream(&stream) else {
            stop_tracks(&stream);
            settle(id, Some(Err(E::Unsupported)), false);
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
            spawn_local(finish_recording(id));
        });
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            spawn_local(async move {
                settle(id, Some(Err(E::Internal(FAILED))), false);
            });
        });
        recorder.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let started_ms = now();
        if recorder.start().is_err() {
            recorder.set_ondataavailable(None);
            recorder.set_onstop(None);
            recorder.set_onerror(None);
            stop_tracks(&stream);
            settle(id, Some(Err(E::Internal(FAILED))), false);
            return;
        }

        let w = web_sys::window();
        // 上限で止める（Rust 側の画面の `tick` も同じ上限で止めに来る。どちらも録音中を確かめてから止めるため二重停止は無害）。
        let on_timeout = Closure::<dyn FnMut()>::new(move || {
            stop(id);
        });
        let timeout_id = w.as_ref().and_then(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_0(
                on_timeout.as_ref().unchecked_ref(),
                max_ms,
            )
            .ok()
        });
        let mut timers = vec![on_timeout];
        // 経過の表示は画面だけ。許可の応答待ちは進めない（録音の開始から測る）。裏のタブでも間引かれつつ動く `setInterval` を使う。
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
                s.handlers_keep = vec![on_data, on_stop, on_error];
                s.timers_keep = timers;
            }
        });
    }

    /// `onstop` の続き。集めた `Blob` の大きさを先に確かめてから中身を読み、[`build_recording`] に通して結果にする。
    async fn finish_recording(id: u64) {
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
        // マイクの表示は録音が止まった時点で消す（中身の読み込みを待たない）。
        let stream = CURRENT.with(|c| {
            c.borrow_mut()
                .as_mut()
                .filter(|s| s.id == id)
                .and_then(|s| s.stream.take())
        });
        if let Some(stream) = stream {
            stop_tracks(&stream);
        }
        let Ok(blob) = web_sys::Blob::new_with_blob_sequence(&chunks) else {
            settle(id, Some(Err(E::Internal(FAILED))), false);
            return;
        };
        if let Err(e) = check_blob_size(blob.size()) {
            settle(id, Some(Err(e)), false);
            return;
        }
        let mime = resolve_mime(&recorder_mime, &blob.type_());
        let result = match JsFuture::from(blob.array_buffer()).await {
            Ok(buf) => match buf.dyn_into::<js_sys::ArrayBuffer>() {
                Ok(buf) => {
                    build_recording(js_sys::Uint8Array::new(&buf).to_vec(), mime, duration_ms)
                }
                Err(_) => Err(E::Internal(FAILED)),
            },
            Err(_) => Err(E::Internal(FAILED)),
        };
        // 読み込みの間に確定（discard・中断・マウントの破棄）していれば `settle` が捨てる。
        settle(id, Some(result), false);
    }

    /// 公開入口（`driver::begin_mic_record` の wasm32 分岐）の開始。確定したら再描画を求める（poll する側の起床）。
    pub(crate) fn start_public(id: u64, max: Duration) -> Result<(), E> {
        start(
            id,
            max,
            Owner::Public,
            Rc::new(|e| {
                if matches!(e, Event::Settled { .. }) {
                    fandhe_runtime::request_repaint();
                }
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_names_map_to_contract() {
        type E = MicRecordError;
        assert_eq!(
            error_from_name(Some("NotAllowedError"), true),
            E::Cancelled("mic_record")
        );
        assert_eq!(error_from_name(None, true), E::Cancelled("mic_record"));
        for n in ["NotAllowedError", "PermissionDeniedError"] {
            assert_eq!(error_from_name(Some(n), false), E::PermissionDenied);
        }
        for n in [
            "NotFoundError",
            "OverconstrainedError",
            "NotSupportedError",
            "SecurityError",
        ] {
            assert_eq!(error_from_name(Some(n), false), E::Unsupported);
        }
        assert_eq!(
            error_from_name(Some("AbortError"), false),
            E::Internal(FAILED)
        );
        assert_eq!(error_from_name(None, false), E::Internal(FAILED));
    }

    #[test]
    fn no_device_is_only_not_found() {
        assert!(is_no_device(Some("NotFoundError")));
        assert!(is_no_device(Some("OverconstrainedError")));
        assert!(!is_no_device(Some("NotSupportedError")));
        assert!(!is_no_device(None));
    }

    #[test]
    fn blob_size_rejects_empty_and_oversized_before_reading() {
        for size in [0.0, f64::NAN, -1.0, f64::INFINITY] {
            assert_eq!(
                check_blob_size(size),
                Err(MicRecordError::InvalidInput("mic_record bytes"))
            );
        }
        assert_eq!(
            check_blob_size(MAX_RECORDING_BYTES as f64 + 1.0),
            Err(MicRecordError::InvalidInput("mic_record size"))
        );
        assert_eq!(check_blob_size(MAX_RECORDING_BYTES as f64), Ok(()));
        assert_eq!(check_blob_size(1.0), Ok(()));
    }

    #[test]
    fn mime_falls_back_in_order() {
        assert_eq!(resolve_mime("audio/webm", "audio/mp4"), "audio/webm");
        assert_eq!(resolve_mime("", "audio/mp4"), "audio/mp4");
        assert_eq!(resolve_mime("", ""), "application/octet-stream");
    }
}

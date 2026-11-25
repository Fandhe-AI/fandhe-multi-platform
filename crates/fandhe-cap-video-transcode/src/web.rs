//! video-transcode の Web（wasm32）のエンジン（#1514 で `fandhe-web-dom` から移した）。
//!
//! 実行時に作った元動画（[`fill_source_frame_bgra`](crate::fill_source_frame_bgra)、1280×720・15 fps・30 フレーム）を WebCodecs の
//! `VideoEncoder` で 640×360 へ符号化し、`VideoDecoder` で復号し直した結果（[`Encoded`]）を返す。縮小は符号化器に任せる（仕様の MUST scale）。
//! 画面の型は持たず、公開入口（`driver` の `begin_video_transcode` 等）と DOM 出力の画面（`driver` の wasm32 版
//! `video_transcode_effect`）が要求ごとに [`start`] で 1 件ずつ走らせる（codec は要求ごとに作って閉じる）。
//! WebCodecs は web-sys の不安定 API（`web_sys_unstable_apis` が要る）のため、ビルドフラグを増やさず `js_sys::Reflect` で呼ぶ。
//!
//! 符号形式の候補は `avc1.42001f`（H.264）→ `vp09.00.10.08`（VP9）→ `vp8`。公開入口は MP4 へ包むため H.264 だけを使い、
//! 画面は H.264 を持たないブラウザでも試せるよう VP9 / VP8 へ落とす。
//!
//! 期限（[`TRANSCODE_DEADLINE`]）は `performance.now()` と `setTimeout` で測り（`Instant::now()` は wasm32 で panic する）、
//! 過ぎたら codec を閉じて `Internal(TIMEOUT)` で確定する。期限の後に届いた成功も `TIMEOUT`。`pagehide` は途中の要求をすべて
//! `Internal(`[`INTERRUPTED`]`)` で確定する（`hidden` では止めない）。確定・取り消しのどの経路でも codec を閉じ、タイマーを解き、
//! `VideoFrame`（入力・復号出力）は使い終えた直後に `close()` する。出力のバイト列・例外の `message` はログへ出さない
//! （例外は `name` だけを読む）。

use crate::contract::{DecodedFrame, TRANSCODE_DEADLINE};
use crate::error::VideoTranscodeError as E;

/// `pagehide` で止めたときの `Internal` の識別子（`contract` の「Web（wasm32）」）。
pub(crate) const INTERRUPTED: &str = "video_transcode interrupted";
/// 公開入口の要求が途中のときの `Internal` の識別子。
pub(crate) const BUSY: &str = "video_transcode busy";
/// それ以外の失敗の `Internal` の識別子（画面では固定文言になる）。
pub(crate) const FAILED: &str = "video_transcode";

/// 試す codec の順（`isConfigSupported` に渡す文字列, 画面に出すラベル）。先頭の H.264 だけが公開入口の対象。
pub(crate) const CODECS: [(&str, &str); 3] = [
    ("avc1.42001f", "avc1"),
    ("vp09.00.10.08", "vp09"),
    ("vp8", "vp8"),
];

/// 符号化チャンク 1 つ。
pub(crate) struct Chunk {
    /// バイト列（`copyTo`。H.264 は長さ前置きの NAL 列）。
    pub data: Vec<u8>,
    /// 表示時刻（マイクロ秒）。
    pub timestamp_us: u64,
    /// キーフレームか（`type` が `"key"`）。
    pub key: bool,
}

/// 符号化して復号し直した結果。
pub(crate) struct Encoded {
    /// 画面に出す codec のラベル（[`CODECS`] の固定値。ブラウザ由来の文字列は持たない）。
    pub label: &'static str,
    /// 符号化チャンク（並び順のまま）。
    pub chunks: Vec<Chunk>,
    /// `decoderConfig.description`（H.264 の avcC）。無ければ空。
    pub description: Vec<u8>,
    /// 復号し直したフレーム。
    pub frames: Vec<DecodedFrame>,
    /// 復号に失敗した・フレームの寸法か時刻が範囲外だった。
    pub decode_failed: bool,
}

/// 候補ごとの（encoder 対応, decoder 対応）から、両方対応の最初の添字を選ぶ。
pub(crate) fn pick_codec(support: &[(bool, bool)]) -> Option<usize> {
    support.iter().position(|&(e, d)| e && d)
}

/// 開始から期限以上経ったか（`performance.now()` の単調時計、ミリ秒）。
pub(crate) fn is_late(started_ms: f64, now_ms: f64) -> bool {
    now_ms - started_ms >= TRANSCODE_DEADLINE.as_secs_f64() * 1000.0
}

/// 例外の `name` → 失敗。内部の文言は返さない。
pub(crate) fn error_from_name(name: Option<&str>) -> E {
    match name {
        Some("NotSupportedError") => E::Unsupported,
        _ => E::Internal(FAILED),
    }
}

/// 復号フレームの表示寸法と時刻を検証して `DecodedFrame` にする。有限でない・負・範囲外は `None`
/// （丸めの前に範囲を確かめる。契約表 5）。
pub(crate) fn decoded_frame(w: f64, h: f64, ts: f64) -> Option<DecodedFrame> {
    let ok = |v: f64, max: f64| v.is_finite() && (0.0..=max).contains(&v);
    // ts は 2^53 まで（f64 で厳密に表せる整数の上限）。
    if ok(w, f64::from(u32::MAX)) && ok(h, f64::from(u32::MAX)) && ok(ts, 9_007_199_254_740_992.0) {
        Some(DecodedFrame {
            width: w as u32,
            height: h as u32,
            timestamp_us: ts as u64,
        })
    } else {
        None
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{Job, available, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::rc::{Rc, Weak};

    use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use super::{
        CODECS, Chunk, E, Encoded, FAILED, INTERRUPTED, decoded_frame, error_from_name, is_late,
        pick_codec,
    };
    use crate::contract::{
        EMPTY, SOURCE_FPS, SOURCE_FRAMES, SOURCE_HEIGHT, SOURCE_WIDTH, TARGET_HEIGHT, TARGET_WIDTH,
        TIMEOUT, TRANSCODE_DEADLINE, UNREADABLE, fill_source_frame_bgra,
    };

    /// 確定の知らせ。`Some` は結果（確定のとき 1 度だけ）、`None` は取り消した要求の Promise の連なりが終わったこと。
    type Done = Box<dyn FnOnce(Option<Result<Encoded, E>>)>;

    /// 要求 1 件の資源と確定の知らせ。持ち主（公開入口の記録・画面のマウント）と走っている Promise の連なりが `Rc` で持つ。
    pub(crate) struct Job {
        /// 確定または取り消し済み。以後の結果はすべて捨てる。
        settled: Cell<bool>,
        started: f64,
        done: RefCell<Option<Done>>,
        codecs: RefCell<Vec<JsValue>>,
        timer: Cell<Option<i32>>,
        /// codec・タイマーのコールバック（出力コールバックは符号化チャンクを捕捉する）。連なりの終わりで空にする。
        keep: RefCell<Vec<Box<dyn Any>>>,
    }

    impl Job {
        /// 確定する（1 度だけ）。タイマーを解き、codec を閉じてから知らせる。
        fn finish(&self, r: Result<Encoded, E>) {
            if !self.close() {
                return;
            }
            // 知らせる前に借用を外す（知らせの中で Job に触れても借用が重ならないように）。
            let done = self.done.borrow_mut().take();
            if let Some(done) = done {
                done(Some(r));
            }
        }

        /// 確定せずに止める（discard・マウントの破棄）。連なりが終わったら知らせに `None` が届く。
        pub(crate) fn cancel(&self) {
            self.close();
        }

        /// 止めたのがこの呼び出しなら `true`。
        fn close(&self) -> bool {
            if self.settled.replace(true) {
                return false;
            }
            if let (Some(w), Some(id)) = (web_sys::window(), self.timer.take()) {
                w.clear_timeout_with_handle(id);
            }
            for c in self.codecs.borrow_mut().drain(..) {
                close_codec(&c);
            }
            true
        }

        /// 作った codec を預ける。止めた後なら閉じて `Err`。
        fn hold(&self, codec: &JsValue, callbacks: [Box<dyn Any>; 2]) -> Result<(), Stop> {
            self.keep.borrow_mut().extend(callbacks);
            if self.settled.get() {
                close_codec(codec);
                return Err(Stop::Gone);
            }
            self.codecs.borrow_mut().push(codec.clone());
            Ok(())
        }

        fn alive(&self) -> Result<(), Stop> {
            if self.settled.get() {
                Err(Stop::Gone)
            } else {
                Ok(())
            }
        }
    }

    thread_local! {
        /// 途中の要求（`pagehide` で確定する）。
        static JOBS: RefCell<Vec<Weak<Job>>> = const { RefCell::new(Vec::new()) };
        static PAGEHIDE: Cell<bool> = const { Cell::new(false) };
    }

    /// 内部の打ち切り理由。`Gone` は確定・取り消し済み（何も知らせない）。
    enum Stop {
        Gone,
        Fail(E),
    }

    fn js_fail(e: JsValue) -> Stop {
        Stop::Fail(error_from_name(get(&e, "name").as_string().as_deref()))
    }

    fn fail(id: &'static str) -> Stop {
        Stop::Fail(E::Internal(id))
    }

    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    fn get(o: &JsValue, k: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(k)).unwrap_or(JsValue::UNDEFINED)
    }

    fn obj(fields: &[(&str, JsValue)]) -> JsValue {
        let o = Object::new();
        for (k, v) in fields {
            let _ = Reflect::set(&o, &JsValue::from_str(k), v);
        }
        o.into()
    }

    fn call(o: &JsValue, m: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f: Function = get(o, m).dyn_into()?;
        let a = Array::new();
        for v in args {
            a.push(v);
        }
        Reflect::apply(&f, o, &a)
    }

    async fn wait(v: Result<JsValue, JsValue>) -> Result<JsValue, JsValue> {
        JsFuture::from(Promise::resolve(&v?)).await
    }

    fn construct(ctor: &JsValue, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f: Function = ctor.clone().dyn_into()?;
        let a = Array::new();
        for v in args {
            a.push(v);
        }
        Reflect::construct(&f, &a)
    }

    fn global(name: &str) -> JsValue {
        web_sys::window().map_or(JsValue::UNDEFINED, |w| get(&w, name))
    }

    /// 閉じていなければ閉じる。例外は握りつぶす（後始末のため）。
    fn close_codec(c: &JsValue) {
        if get(c, "state").as_string().as_deref() != Some("closed") {
            let _ = call(c, "close", &[]);
        }
    }

    /// secure context で `VideoEncoder` / `VideoDecoder` / `VideoFrame` があるか（型に現れない JS 側の実態を境界で確かめる）。
    pub(crate) fn available() -> bool {
        let secure =
            web_sys::window().is_some_and(|w| get(&w, "isSecureContext").as_bool() == Some(true));
        secure
            && ["VideoEncoder", "VideoDecoder", "VideoFrame"]
                .iter()
                .all(|n| global(n).is_function())
    }

    /// 符号化器の設定。H.264 は長さ前置きの NAL と avcC を出す `avc: { format: "avc" }`（既定値と同じ。MP4 へ包む形を明示する）。
    fn encoder_config(codec: &str) -> JsValue {
        let mut fields = vec![
            ("codec", codec.into()),
            ("width", TARGET_WIDTH.into()),
            ("height", TARGET_HEIGHT.into()),
            ("framerate", SOURCE_FPS.into()),
        ];
        if codec.starts_with("avc1") {
            fields.push(("avc", obj(&[("format", "avc".into())])));
        }
        obj(&fields)
    }

    async fn is_supported(ctor: &JsValue, cfg: JsValue) -> bool {
        match wait(call(ctor, "isConfigSupported", &[cfg])).await {
            Ok(r) => get(&r, "supported").as_bool() == Some(true),
            Err(_) => false,
        }
    }

    fn bytes_of(v: &JsValue) -> Vec<u8> {
        if v.is_object() {
            Uint8Array::new(v).to_vec()
        } else {
            Vec::new()
        }
    }

    /// `pagehide` で途中の要求を中断として確定する。リスナーは初回の開始で付け、ページの寿命まで持つ。
    fn listen_pagehide() {
        let Some(w) = web_sys::window() else { return };
        if PAGEHIDE.with(Cell::get) {
            return;
        }
        let cb: Closure<dyn FnMut()> = Closure::new(|| {
            let jobs: Vec<Rc<Job>> = JOBS.with(|j| {
                j.borrow_mut()
                    .drain(..)
                    .filter_map(|w| w.upgrade())
                    .collect()
            });
            for job in jobs {
                job.finish(Err(E::Internal(INTERRUPTED)));
            }
        });
        if w.add_event_listener_with_callback("pagehide", cb.as_ref().unchecked_ref())
            .is_ok()
        {
            cb.forget();
            PAGEHIDE.with(|p| p.set(true));
        }
    }

    /// 要求を 1 件始める。呼び出し側は先に [`available`] を確かめる。`h264_only` は H.264 だけを試すか（公開入口）。
    /// 確定は `done(Some(結果))` で 1 度だけ届き、[`Job::cancel`] で止めた要求は連なりが終わった時点で `done(None)`。
    pub(crate) fn start(
        h264_only: bool,
        done: impl FnOnce(Option<Result<Encoded, E>>) + 'static,
    ) -> Rc<Job> {
        listen_pagehide();
        let job = Rc::new(Job {
            settled: Cell::new(false),
            started: now(),
            done: RefCell::new(Some(Box::new(done))),
            codecs: RefCell::new(Vec::new()),
            timer: Cell::new(None),
            keep: RefCell::new(Vec::new()),
        });
        let weak = Rc::downgrade(&job);
        let on_timer: Closure<dyn FnMut()> = Closure::new(move || {
            if let Some(job) = weak.upgrade() {
                job.finish(Err(E::Internal(TIMEOUT)));
            }
        });
        if let Some(w) = web_sys::window() {
            job.timer.set(
                w.set_timeout_with_callback_and_timeout_and_arguments_0(
                    on_timer.as_ref().unchecked_ref(),
                    TRANSCODE_DEADLINE.as_millis() as i32,
                )
                .ok(),
            );
        }
        job.keep.borrow_mut().push(Box::new(on_timer));
        JOBS.with(|j| {
            let mut j = j.borrow_mut();
            j.retain(|w| w.strong_count() > 0);
            j.push(Rc::downgrade(&job));
        });
        let running = job.clone();
        spawn_local(async move {
            let r = run(&running, h264_only).await;
            match r {
                Err(Stop::Gone) => {}
                Err(Stop::Fail(e)) => running.finish(Err(e)),
                // 期限の後に届いた成功は成功にしない。
                Ok(_) if is_late(running.started, now()) => {
                    running.finish(Err(E::Internal(TIMEOUT)))
                }
                Ok(enc) => running.finish(Ok(enc)),
            }
            // 取り消した要求は、ここで連なりが終わったことを知らせる。
            let done = running.done.borrow_mut().take();
            if let Some(done) = done {
                done(None);
            }
            // ここまでにどの経路でも close 済み（タイマー解除・codec を閉じた）で、コールバックの実行中でもない。
            // 持ち主が Job を持ち続けても、コールバックと出力コールバックが捕捉したチャンクをここで手放す。
            let keep = std::mem::take(&mut *running.keep.borrow_mut());
            drop(keep);
        });
        job
    }

    /// 対応の確かめ → 符号化 → 復号し直す。各 `await` の後に止められていないかを確かめる。
    async fn run(job: &Job, h264_only: bool) -> Result<Encoded, Stop> {
        let (enc_ctor, dec_ctor) = (global("VideoEncoder"), global("VideoDecoder"));
        let mut support = Vec::new();
        for (codec, _) in &CODECS[..if h264_only { 1 } else { CODECS.len() }] {
            let e = is_supported(&enc_ctor, encoder_config(codec)).await;
            let d = is_supported(
                &dec_ctor,
                obj(&[
                    ("codec", (*codec).into()),
                    ("codedWidth", TARGET_WIDTH.into()),
                    ("codedHeight", TARGET_HEIGHT.into()),
                ]),
            )
            .await;
            job.alive()?;
            support.push((e, d));
        }
        let idx = pick_codec(&support).ok_or(Stop::Fail(E::Unsupported))?;
        let (codec, label) = CODECS[idx];

        // 符号化。チャンクは復号し直す用に持ち、`copyTo` でバイト列にもする（中身はログへ出さない）。
        let chunks = Rc::new(RefCell::new(Vec::<(JsValue, Chunk)>::new()));
        let description = Rc::new(RefCell::new(None::<JsValue>));
        let (c, d) = (chunks.clone(), description.clone());
        let on_out: Closure<dyn FnMut(JsValue, JsValue)> = Closure::new(move |chunk, meta| {
            let n = get(&chunk, "byteLength").as_f64().unwrap_or(0.0);
            let buf = Uint8Array::new_with_length(if n.is_finite() && n > 0.0 {
                n as u32
            } else {
                0
            });
            let data = match call(&chunk, "copyTo", &[buf.clone().into()]) {
                Ok(_) => buf.to_vec(),
                Err(_) => Vec::new(),
            };
            let ts = get(&chunk, "timestamp").as_f64().unwrap_or(f64::NAN);
            let timestamp_us = if ts.is_finite() && (0.0..=9_007_199_254_740_992.0).contains(&ts) {
                ts as u64
            } else {
                // 範囲外の時刻は 0 に寄せる（並びが崩れ、包む段で UNREADABLE になる）。
                0
            };
            let key = get(&chunk, "type").as_string().as_deref() == Some("key");
            c.borrow_mut().push((
                chunk,
                Chunk {
                    data,
                    timestamp_us,
                    key,
                },
            ));
            let cfg = get(&meta, "decoderConfig");
            if d.borrow().is_none() && cfg.is_object() {
                *d.borrow_mut() = Some(cfg);
            }
        });
        let on_err: Closure<dyn FnMut(JsValue)> = Closure::new(|_| {});
        let enc = construct(
            &enc_ctor,
            &[obj(&[
                ("output", on_out.as_ref().clone()),
                ("error", on_err.as_ref().clone()),
            ])],
        )
        .map_err(js_fail)?;
        job.hold(&enc, [Box::new(on_out), Box::new(on_err)])?;
        call(&enc, "configure", &[encoder_config(codec)]).map_err(js_fail)?;
        // 1280x720 BGRA を 1 本のバッファで使い回す（約 3.6 MB）。
        let frame_ctor = global("VideoFrame");
        let stride = SOURCE_WIDTH as usize * 4;
        let mut buf = vec![0u8; stride * SOURCE_HEIGHT as usize];
        let frame_us = 1_000_000.0 / f64::from(SOURCE_FPS);
        for i in 0..SOURCE_FRAMES {
            if !fill_source_frame_bgra(i, SOURCE_WIDTH, SOURCE_HEIGHT, stride, &mut buf) {
                return Err(fail(FAILED));
            }
            let init = obj(&[
                ("format", "BGRA".into()),
                ("codedWidth", SOURCE_WIDTH.into()),
                ("codedHeight", SOURCE_HEIGHT.into()),
                ("timestamp", (f64::from(i) * frame_us).floor().into()),
                ("duration", frame_us.floor().into()),
            ]);
            let frame = construct(&frame_ctor, &[Uint8Array::from(&buf[..]).into(), init])
                .map_err(js_fail)?;
            let encoded = call(&enc, "encode", std::slice::from_ref(&frame));
            // encode の成否にかかわらず入力フレームを解放する（契約表 9）。
            let _ = call(&frame, "close", &[]);
            encoded.map_err(js_fail)?;
        }
        wait(call(&enc, "flush", &[])).await.map_err(js_fail)?;
        job.alive()?;

        let chunks = chunks.take();
        if chunks.iter().all(|(_, c)| c.data.is_empty()) {
            return Err(fail(EMPTY));
        }
        let config = description.take().ok_or(fail(UNREADABLE))?;

        // 復号し直して寸法と長さを測る。
        let frames = Rc::new(RefCell::new((Vec::new(), false)));
        let f = frames.clone();
        let on_frame: Closure<dyn FnMut(JsValue)> = Closure::new(move |frame: JsValue| {
            let n = |k| get(&frame, k).as_f64().unwrap_or(f64::NAN);
            let df = decoded_frame(n("displayWidth"), n("displayHeight"), n("timestamp"));
            let _ = call(&frame, "close", &[]);
            let mut f = f.borrow_mut();
            match df {
                Some(df) => f.0.push(df),
                None => f.1 = true,
            }
        });
        let on_err: Closure<dyn FnMut(JsValue)> = Closure::new(|_| {});
        let dec = construct(
            &dec_ctor,
            &[obj(&[
                ("output", on_frame.as_ref().clone()),
                ("error", on_err.as_ref().clone()),
            ])],
        )
        .map_err(js_fail)?;
        job.hold(&dec, [Box::new(on_frame), Box::new(on_err)])?;
        let decoded = async {
            call(&dec, "configure", std::slice::from_ref(&config))?;
            for (c, _) in &chunks {
                call(&dec, "decode", std::slice::from_ref(c))?;
            }
            wait(call(&dec, "flush", &[])).await
        }
        .await;
        job.alive()?;
        let (frames, bad_frame) = frames.take();
        Ok(Encoded {
            label,
            chunks: chunks.into_iter().map(|(_, c)| c).collect(),
            description: bytes_of(&get(&config, "description")),
            frames,
            decode_failed: decoded.is_err() || bad_frame,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_first_fully_supported() {
        assert_eq!(pick_codec(&[(true, true), (true, true)]), Some(0));
        assert_eq!(
            pick_codec(&[(true, false), (false, true), (true, true)]),
            Some(2)
        );
        assert_eq!(pick_codec(&[(false, true), (true, false)]), None);
    }

    #[test]
    fn late_boundary() {
        assert!(!is_late(100.0, 20_099.9));
        assert!(is_late(100.0, 20_100.0));
        assert!(!is_late(100.0, f64::NAN));
    }

    #[test]
    fn error_names_hide_messages() {
        assert_eq!(error_from_name(Some("NotSupportedError")), E::Unsupported);
        assert_eq!(error_from_name(Some("X")), E::Internal(FAILED));
        assert_eq!(error_from_name(None), E::Internal(FAILED));
    }

    #[test]
    fn decoded_frame_rejects_bad_values() {
        assert!(decoded_frame(640.0, 360.0, 66_666.0).is_some());
        assert!(decoded_frame(f64::NAN, 360.0, 0.0).is_none());
        assert!(decoded_frame(-1.0, 360.0, 0.0).is_none());
        assert!(decoded_frame(640.0, 5e9, 0.0).is_none());
        assert!(decoded_frame(640.0, 360.0, f64::INFINITY).is_none());
        assert!(decoded_frame(640.0, 360.0, 1e19).is_none());
    }
}

//! media-transcode の Web（wasm32）のエンジン（#1514 で `fandhe-web-dom` から移した）。
//!
//! WebCodecs の `AudioEncoder` で PCM を符号化し、`AudioDecoder` で復号し直して確かめた結果（[`Encoded`]）を返す。
//! 画面の型は持たず、公開入口（`driver` の `begin_media_transcode` 等）と DOM 出力の画面（`driver` の wasm32 版
//! `media_transcode_effect`）が要求ごとに [`start`] で 1 件ずつ走らせる（codec は要求ごとに作って閉じる）。
//! WebCodecs は web-sys の不安定 API（`web_sys_unstable_apis` が要る）のため、ビルドフラグを増やさず `js_sys::Reflect` で呼ぶ。
//!
//! 期限（[`TRANSCODE_DEADLINE`]）は `performance.now()` と `setTimeout` で測り（`Instant::now()` は wasm32 で panic する）、
//! 過ぎたら codec を閉じて `Internal(TIMEOUT)` で確定する。期限の後に届いた成功も `TIMEOUT`。`pagehide` は途中の要求をすべて
//! `Internal(`[`INTERRUPTED`]`)` で確定する（`hidden` では止めない）。確定・取り消しのどの経路でも codec を閉じ、タイマーを解く。
//! PCM・出力のバイト列・例外の `message` はログへ出さない（例外は `name` だけを読む）。

use std::any::Any;
use std::cell::RefCell;

use crate::contract::TRANSCODE_DEADLINE;
use crate::error::MediaTranscodeError as E;

/// `pagehide` で止めたときの `Internal` の識別子（`contract` の「Web（wasm32）」）。
pub(crate) const INTERRUPTED: &str = "media_transcode interrupted";
/// 公開入口の要求が途中のときの `Internal` の識別子。
pub(crate) const BUSY: &str = "media_transcode busy";
/// それ以外の失敗の `Internal` の識別子（画面では固定文言になる）。
pub(crate) const FAILED: &str = "media_transcode";

/// 符号化して復号し直した結果。
pub(crate) struct Encoded {
    /// Opus へ落とした（AAC に対応しないブラウザ。画面だけが許す）。
    pub opus: bool,
    /// 符号化チャンクのバイト列（並び順のまま）。
    pub chunks: Vec<Vec<u8>>,
    /// `decoderConfig.description`（AAC の AudioSpecificConfig）。無ければ空。
    pub description: Vec<u8>,
    /// 復号し直したフレーム数。
    pub frames: u64,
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

/// 確定の知らせ。`Some` は結果、`None` は取り消した要求の連なりが終わったこと。
type Notify<T> = Box<dyn FnOnce(Option<T>)>;
/// 要求が終わるまで生かしておくもの（codec・タイマーのコールバック）。
type Keep = Box<dyn Any>;

/// 要求の Promise の連なりの終わり（[`start`] の `spawn_local` の最後）。取り消した要求なら `done(None)` で知らせ、
/// 預かったコールバック（codec の出力・タイマー）を手放す。どの経路でも close 済みで、コールバックの実行中でもない前提。
/// 持ち主（公開入口の記録・画面のマウント）が `Job` を持ち続けても、出力コールバックが捕捉したチャンクをここで落とす（#1599）。
pub(crate) fn end_chain<T>(done: &RefCell<Option<Notify<T>>>, keep: &RefCell<Vec<Keep>>) {
    // 知らせる前に借用を外す（知らせの中で Job に触れても借用が重ならないように）。
    let done = done.borrow_mut().take();
    if let Some(done) = done {
        done(None);
    }
    let keep = std::mem::take(&mut *keep.borrow_mut());
    drop(keep);
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{Job, available, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::rc::{Rc, Weak};

    use js_sys::{Array, Function, Int16Array, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use super::{E, Encoded, INTERRUPTED, Notify, end_chain, error_from_name, is_late, pick_codec};
    use crate::contract::{EMPTY, TIMEOUT, TRANSCODE_DEADLINE, UNREADABLE};

    /// 試すコーデックの順（AAC → Opus）。Opus は画面だけが使う。
    const CODECS: [&str; 2] = ["mp4a.40.2", "opus"];

    /// 確定の知らせ（結果は確定のとき 1 度だけ）。
    type Done = Notify<Result<Encoded, E>>;

    /// 要求 1 件の資源と確定の知らせ。持ち主（公開入口の記録・画面のマウント）と走っている Promise の連なりが `Rc` で持つ。
    pub(crate) struct Job {
        /// 確定または取り消し済み。以後の結果はすべて捨てる。
        settled: Cell<bool>,
        started: f64,
        done: RefCell<Option<Done>>,
        codecs: RefCell<Vec<JsValue>>,
        timer: Cell<Option<i32>>,
        /// codec・タイマーのコールバック。`Job` と一緒に（連なりが終わった後に）落とす。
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

    fn construct(ctor: &JsValue, init: &JsValue) -> Result<JsValue, JsValue> {
        let f: Function = ctor.clone().dyn_into()?;
        Reflect::construct(&f, &Array::of1(init))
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

    /// secure context で `AudioEncoder` / `AudioDecoder` / `AudioData` があるか（型に現れない JS 側の実態を境界で確かめる）。
    pub(crate) fn available() -> bool {
        let secure =
            web_sys::window().is_some_and(|w| get(&w, "isSecureContext").as_bool() == Some(true));
        secure
            && ["AudioEncoder", "AudioDecoder", "AudioData"]
                .iter()
                .all(|n| global(n).is_function())
    }

    fn config(codec: &str, rate: u32) -> JsValue {
        obj(&[
            ("codec", codec.into()),
            ("sampleRate", rate.into()),
            ("numberOfChannels", 1.into()),
        ])
    }

    async fn is_supported(ctor: &JsValue, codec: &str, rate: u32) -> bool {
        match wait(call(ctor, "isConfigSupported", &[config(codec, rate)])).await {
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

    /// 要求を 1 件始める。呼び出し側は先に [`available`] と入力を確かめる。`allow_opus` は AAC に対応しないとき Opus へ落とすか
    /// （画面だけ）。確定は `done(Some(結果))` で 1 度だけ届き、[`Job::cancel`] で止めた要求は連なりが終わった時点で `done(None)`。
    pub(crate) fn start(
        pcm: Vec<i16>,
        rate: u32,
        allow_opus: bool,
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
            let r = run(&running, &pcm, rate, allow_opus).await;
            match r {
                Err(Stop::Gone) => {}
                Err(Stop::Fail(e)) => running.finish(Err(e)),
                // 期限の後に届いた成功は成功にしない。
                Ok(_) if is_late(running.started, now()) => {
                    running.finish(Err(E::Internal(TIMEOUT)))
                }
                Ok(enc) => running.finish(Ok(enc)),
            }
            end_chain(&running.done, &running.keep);
        });
        job
    }

    /// 対応の確かめ → 符号化 → 復号し直す。各 `await` の後に止められていないかを確かめる。
    async fn run(job: &Job, pcm: &[i16], rate: u32, allow_opus: bool) -> Result<Encoded, Stop> {
        let (enc_ctor, dec_ctor) = (global("AudioEncoder"), global("AudioDecoder"));
        let mut support = Vec::new();
        for codec in &CODECS[..if allow_opus { 2 } else { 1 }] {
            let e = is_supported(&enc_ctor, codec, rate).await;
            let d = is_supported(&dec_ctor, codec, rate).await;
            job.alive()?;
            support.push((e, d));
        }
        let idx = pick_codec(&support).ok_or(Stop::Fail(E::Unsupported))?;
        let codec = CODECS[idx];

        // 符号化。チャンクは復号し直す用に持ち、`copyTo` でバイト列にもする（中身はログへ出さない）。
        let chunks = Rc::new(RefCell::new(Vec::<(JsValue, Vec<u8>)>::new()));
        let description = Rc::new(RefCell::new(None::<JsValue>));
        let (c, d) = (chunks.clone(), description.clone());
        let on_out: Closure<dyn FnMut(JsValue, JsValue)> = Closure::new(move |chunk, meta| {
            let n = get(&chunk, "byteLength").as_f64().unwrap_or(0.0);
            let buf = Uint8Array::new_with_length(if n.is_finite() && n > 0.0 {
                n as u32
            } else {
                0
            });
            let bytes = match call(&chunk, "copyTo", &[buf.clone().into()]) {
                Ok(_) => buf.to_vec(),
                Err(_) => Vec::new(),
            };
            c.borrow_mut().push((chunk, bytes));
            let cfg = get(&meta, "decoderConfig");
            if d.borrow().is_none() && cfg.is_object() {
                *d.borrow_mut() = Some(cfg);
            }
        });
        let on_err: Closure<dyn FnMut(JsValue)> = Closure::new(|_| {});
        let enc = construct(
            &enc_ctor,
            &obj(&[
                ("output", on_out.as_ref().clone()),
                ("error", on_err.as_ref().clone()),
            ]),
        )
        .map_err(js_fail)?;
        job.hold(&enc, [Box::new(on_out), Box::new(on_err)])?;
        call(&enc, "configure", &[config(codec, rate)]).map_err(js_fail)?;
        let data = obj(&[
            ("format", "s16".into()),
            ("sampleRate", rate.into()),
            ("numberOfFrames", (pcm.len() as u32).into()),
            ("numberOfChannels", 1.into()),
            ("timestamp", 0.into()),
            ("data", Int16Array::from(pcm).into()),
        ]);
        let audio = construct(&global("AudioData"), &data).map_err(js_fail)?;
        let encoded = call(&enc, "encode", std::slice::from_ref(&audio));
        let _ = call(&audio, "close", &[]);
        encoded.map_err(js_fail)?;
        wait(call(&enc, "flush", &[])).await.map_err(js_fail)?;
        job.alive()?;

        let chunks = chunks.take();
        if chunks.iter().all(|(_, b)| b.is_empty()) {
            return Err(fail(EMPTY));
        }
        let config = description.take().ok_or(fail(UNREADABLE))?;

        // 復号し直してフレーム数を数える。
        let frames = Rc::new(Cell::new(0u64));
        let f = frames.clone();
        let on_frame: Closure<dyn FnMut(JsValue)> = Closure::new(move |frame: JsValue| {
            let n = get(&frame, "numberOfFrames").as_f64().unwrap_or(0.0);
            if n.is_finite() && n > 0.0 {
                f.set(f.get() + n as u64);
            }
            let _ = call(&frame, "close", &[]);
        });
        let on_err: Closure<dyn FnMut(JsValue)> = Closure::new(|_| {});
        let dec = construct(
            &dec_ctor,
            &obj(&[
                ("output", on_frame.as_ref().clone()),
                ("error", on_err.as_ref().clone()),
            ]),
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
        if decoded.is_err() || frames.get() == 0 {
            return Err(fail(UNREADABLE));
        }
        Ok(Encoded {
            opus: idx == 1,
            chunks: chunks.into_iter().map(|(_, b)| b).collect(),
            description: bytes_of(&get(&config, "description")),
            frames: frames.get(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_first_fully_supported() {
        assert_eq!(pick_codec(&[(true, true), (true, true)]), Some(0));
        assert_eq!(pick_codec(&[(true, false), (true, true)]), Some(1));
        assert_eq!(pick_codec(&[(false, true), (true, false)]), None);
    }

    #[test]
    fn late_boundary() {
        assert!(!is_late(100.0, 10_099.0));
        assert!(is_late(100.0, 10_100.0));
        assert!(!is_late(100.0, f64::NAN));
    }

    #[test]
    fn end_chain_releases_keep_and_reports_cancel() {
        use std::cell::Cell;
        use std::rc::Rc;
        let captured = Rc::new(());
        let keep: RefCell<Vec<Keep>> = RefCell::new(vec![Box::new(captured.clone())]);
        let called = Rc::new(Cell::new(false));
        let c = called.clone();
        let done: RefCell<Option<Notify<()>>> =
            RefCell::new(Some(Box::new(move |r| c.set(r.is_none()))));
        end_chain(&done, &keep);
        assert!(called.get());
        assert!(keep.borrow().is_empty());
        assert_eq!(Rc::strong_count(&captured), 1);
        // 確定済み（done を取り出し済み）でも keep は空になる。
        keep.borrow_mut().push(Box::new(captured.clone()));
        end_chain(&done, &keep);
        assert_eq!(Rc::strong_count(&captured), 1);
    }

    #[test]
    fn error_names_hide_messages() {
        assert_eq!(error_from_name(Some("NotSupportedError")), E::Unsupported);
        assert_eq!(error_from_name(Some("X")), E::Internal(FAILED));
        assert_eq!(error_from_name(None), E::Internal(FAILED));
    }
}

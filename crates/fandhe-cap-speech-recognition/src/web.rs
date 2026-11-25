//! 音声認識の Web 実装（Web Speech API、旧 #1027。#1513 で `fandhe-web-dom` から移した）。
//!
//! 公開入口（`driver` の `begin_speech_recognition` 系の wasm32 分岐）と DOM 出力の画面（`driver` の wasm32 版
//! `speech_recognize_effect`）が [`start`] で要求 1 件を始める。結果は `driver` の slot へ 1 度だけ届け（`bridge::deliver`）、
//! 届けたことを渡した `notify` へ知らせる。画面の状態型には依存しない（画面への写像は `driver`）。
//! 契約（入口・写像・期限・中断・資源）の正は `contract` の「Web（wasm32）」節。
//!
//! # 記録
//!
//! 認識セッション（`SpeechRecognition` の実体）はページに 1 つだけ持つ（記録 1 件）。`onresult`・`onerror`・`onnomatch` は
//! 最初の 1 件の結果を記録に残すだけで、`onend` で実体を捨てて slot へ届ける（実体が残っている間に次の要求を通さないため）。
//! `pagehide` は中断を先に届け、discard・マウントの破棄は何も届けない。どちらも `abort()` し、`onend` が届くまで記録を残して
//! その間の [`start`] を busy で断る。
//!
//! # コンストラクタの取得方法（`SpeechRecognition::new()` を使わない理由）
//!
//! 古い Chrome・Safari は接頭辞なしの `SpeechRecognition` を持たず `webkitSpeechRecognition` のみを公開する（新しい Chrome は両方の名前に
//! 同じ実体を置く）。`web_sys::SpeechRecognition::new()` は常に `SpeechRecognition` というグローバル名を呼ぶため、接頭辞付きだけの環境では失敗する。
//! `JsCast::dyn_into` も接頭辞付きの実体に対して `instanceof` が偽になり得るため使わない。`Reflect::get` で
//! `SpeechRecognition` → `webkitSpeechRecognition` の順に実在する関数を探し、`Reflect::construct` で作ってから
//! `unchecked_into` で型を付ける（security.md A03、境界で実在を確かめる）。
//!
//! # ログ（security.md A09）
//!
//! 認識した文字列・例外の `message` は出力も保存もしない（`onerror` は `error` のコードだけを読む）。文字列は slot へ
//! 届けるまでの間だけ記録に持つ。Chrome は音声をオンラインの認識サービスへ送ってから結果を返す（ブラウザの実装。
//! 独自の送信経路は足さない）。

use crate::contract::SpeechOutcome;
use crate::error::SpeechRecognitionError;

/// 写像表の「それ以外」。
pub(crate) const FAILED: &str = "speech_recognition";
/// `start` の中の同期例外（`start()`・設定・期限のタイマー）。
pub(crate) const START: &str = "speech_recognition start";
/// 進行中・`onend` 待ちの要求がある。
pub(crate) const BUSY: &str = "speech_recognition busy";
/// `pagehide` で止めた（ネイティブの中断と同じ識別子）。
pub(crate) const INTERRUPTED: &str = "speech_recognition interrupted";

/// `onerror` の `event.error` → 結果（`contract` の「Web（wasm32）」の写像表）。`message` は受け取らない。
pub(crate) fn outcome_from_error_code(
    code: Option<&str>,
) -> Result<SpeechOutcome, SpeechRecognitionError> {
    match code {
        Some("not-allowed" | "service-not-allowed") => {
            Err(SpeechRecognitionError::PermissionDenied)
        }
        Some("no-speech") => Ok(SpeechOutcome::NoMatch),
        Some("aborted") => Ok(SpeechOutcome::Cancelled),
        Some("language-not-supported") => Err(SpeechRecognitionError::Unsupported),
        Some("network") => Err(SpeechRecognitionError::Disabled(FAILED)),
        _ => Err(SpeechRecognitionError::Internal(FAILED)),
    }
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

    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::spawn_local;
    use web_sys::{SpeechRecognition, SpeechRecognitionEvent};

    use super::{BUSY, INTERRUPTED, START, outcome_from_error_code};
    use crate::contract::{SpeechOutcome, outcome_from_transcript};
    use crate::driver::bridge;
    use crate::error::SpeechRecognitionError as E;

    /// 要求の持ち主。マウントの破棄は自分のマウントの要求だけを止める（公開入口の要求には触れない）。
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Owner {
        Mount { mount: u64, generation: u64 },
        Public,
    }

    /// 持ち主への知らせ。`Elapsed` は開始からのミリ秒（画面だけ、1 秒ごと）、`Settled` は slot へ結果を届けた。
    pub(crate) enum Event {
        Elapsed(u64),
        Settled,
    }

    type Notify = Rc<dyn Fn(Event)>;

    /// 要求 1 件。`onend` で記録ごと外す。
    struct Session {
        id: u64,
        owner: Owner,
        /// 届け済み・捨てた（以後は何も届けない）。`onend` まで記録だけ残す。
        settled: bool,
        /// `onresult`・`onerror`・`onnomatch` の最初の 1 件。`onend` で届ける（無ければ `NoMatch`）。
        outcome: Option<bridge::Outcome>,
        recognition: SpeechRecognition,
        timeout_id: Option<i32>,
        interval_id: Option<i32>,
        // 記録を外すまで JS から呼べる状態を保つ（`forget()` はしない）。
        _handlers_keep: Vec<Closure<dyn FnMut(JsValue)>>,
        _timers_keep: Vec<Closure<dyn FnMut()>>,
        notify: Notify,
    }

    thread_local! {
        static CURRENT: RefCell<Option<Session>> = const { RefCell::new(None) };
        static PAGEHIDE: Cell<bool> = const { Cell::new(false) };
    }

    /// 単調時計 `performance.now()`（`Instant::now()` は wasm32 で panic し、`Date.now()` は時計の巻き戻しでずれる）。
    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    fn has_function(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name)).is_ok_and(|v| v.is_function())
    }

    /// モジュール doc「コンストラクタの取得方法」。
    fn construct_recognition() -> Option<SpeechRecognition> {
        let global: JsValue = js_sys::global().into();
        let name = ["SpeechRecognition", "webkitSpeechRecognition"]
            .into_iter()
            .find(|n| has_function(&global, n))?;
        let ctor: Function = Reflect::get(&global, &JsValue::from_str(name))
            .ok()?
            .dyn_into()
            .ok()?;
        let instance = Reflect::construct(&ctor, &Array::new()).ok()?;
        Some(instance.unchecked_into::<SpeechRecognition>())
    }

    fn detach_results(r: &SpeechRecognition) {
        r.set_onresult(None);
        r.set_onerror(None);
        r.set_onnomatch(None);
    }

    fn clear_timers(s: &mut Session) {
        if let Some(w) = web_sys::window() {
            if let Some(id) = s.timeout_id.take() {
                w.clear_timeout_with_handle(id);
            }
            if let Some(id) = s.interval_id.take() {
                w.clear_interval_with_handle(id);
            }
        }
    }

    /// 未確定の `id` を `abort()` して確定する。`result` があれば slot へ届けて持ち主へ知らせる（借用の外で）。
    /// `None` は discard・マウントの破棄で、何も届けない（slot は `driver` が空ける）。記録は `onend` まで残す。確定したら `true`。
    fn abort_and_settle(id: u64, result: Option<bridge::Outcome>) -> bool {
        let found = CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            let s = c.as_mut().filter(|s| s.id == id && !s.settled)?;
            s.settled = true;
            s.outcome = None;
            clear_timers(s);
            detach_results(&s.recognition);
            Some((s.recognition.clone(), s.notify.clone()))
        });
        let Some((recognition, notify)) = found else {
            return false;
        };
        recognition.abort();
        if let Some(r) = result {
            bridge::deliver(id, r);
            notify(Event::Settled);
        }
        true
    }

    /// `onresult`・`onerror`・`onnomatch` の続き。最初の 1 件だけ残す。
    fn record(id: u64, outcome: bridge::Outcome) {
        CURRENT.with(|c| {
            if let Some(s) = c
                .borrow_mut()
                .as_mut()
                .filter(|s| s.id == id && !s.settled && s.outcome.is_none())
            {
                s.outcome = Some(outcome);
            }
        });
    }

    /// `onend` の続き。実体を捨て、未確定なら残した結果（無ければ `NoMatch`）を届ける。
    fn end(id: u64) {
        let Some(mut s) = CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            if c.as_ref().is_some_and(|s| s.id == id) {
                c.take()
            } else {
                None
            }
        }) else {
            return;
        };
        clear_timers(&mut s);
        detach_results(&s.recognition);
        s.recognition.set_onend(None);
        if !s.settled {
            bridge::deliver(id, s.outcome.take().unwrap_or(Ok(SpeechOutcome::NoMatch)));
            (s.notify)(Event::Settled);
        }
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

    /// `id` が未確定なら `stop()`（結果の確定を求める）を呼んで `true`。
    pub(crate) fn stop(id: u64) -> bool {
        let recognition = CURRENT.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|s| s.id == id && !s.settled)
                .map(|s| s.recognition.clone())
        });
        recognition.map(|r| r.stop()).is_some()
    }

    /// 公開入口の discard（記録は `driver` が捨てた後）。進行中なら `abort()` し、`onend` まで次の開始を busy にする。
    pub(crate) fn discard(id: u64) {
        abort_and_settle(id, None);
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
        abort_and_settle(id, None).then_some(id)
    }

    /// `pagehide` で途中の要求を中断として確定する。`hidden` では止めない。リスナーは初回の開始で付け、ページの寿命まで持つ。
    fn listen_pagehide(w: &web_sys::Window) -> bool {
        if PAGEHIDE.with(Cell::get) {
            return true;
        }
        let cb: Closure<dyn FnMut()> = Closure::new(|| {
            let open = CURRENT.with(|c| c.borrow().as_ref().filter(|s| !s.settled).map(|s| s.id));
            if let Some(id) = open {
                abort_and_settle(id, Some(Err(E::Internal(INTERRUPTED))));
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

    /// `onresult` の先頭の文字列 → 結果。接頭辞付き API ではイベントのクラス名が標準と違い `dyn_into` が落ちるため、
    /// `unchecked_into` でプロパティを読むだけにする。
    fn outcome_from_result_event(event: JsValue) -> bridge::Outcome {
        let event: SpeechRecognitionEvent = event.unchecked_into();
        let transcript = event
            .results()
            .and_then(|list| list.get(event.result_index()))
            .and_then(|result| result.get(0))
            .map(|alt| alt.transcript());
        match transcript {
            Some(text) => outcome_from_transcript(text),
            None => Ok(SpeechOutcome::NoMatch),
        }
    }

    /// 要求を始める。検査・構築・`start()` は同期で行い、失敗は `Err`（結果は届かない）。成功したら結果は slot へ
    /// 1 度だけ届き、`notify` に `Settled` が来る。`max` は呼び出し側が検証済み（`driver::clamp_max_listen`）。
    pub(crate) fn start(id: u64, max: Duration, owner: Owner, notify: Notify) -> Result<(), E> {
        let max_ms = crate::driver::clamp_max_listen(max)?.as_millis() as i32;
        if CURRENT.with(|c| c.borrow().is_some()) {
            return Err(E::Internal(BUSY));
        }
        let w = web_sys::window().ok_or(E::Unsupported)?;
        if !w.is_secure_context() {
            return Err(E::Unsupported);
        }
        let recognition = construct_recognition().ok_or(E::Unsupported)?;
        // 登録できなければ離脱後の聞き取りを止められないため、始めない。
        if !listen_pagehide(&w) {
            return Err(E::Unsupported);
        }
        recognition
            .set_continuous(false)
            .map_err(|_| E::Internal(START))?;
        recognition.set_interim_results(false);
        recognition.set_lang("ja-JP");

        // 確定は Closure の外で記録を落とすため `spawn_local` へ逃がす（届いた順に走る）。
        let on_result = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            let outcome = outcome_from_result_event(e);
            spawn_local(async move { record(id, outcome) });
        });
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            let code = Reflect::get(&e, &JsValue::from_str("error"))
                .ok()
                .and_then(|v| v.as_string());
            let outcome = outcome_from_error_code(code.as_deref());
            spawn_local(async move { record(id, outcome) });
        });
        let on_nomatch = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            spawn_local(async move { record(id, Ok(SpeechOutcome::NoMatch)) });
        });
        let on_end = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            spawn_local(async move { end(id) });
        });
        recognition.set_onresult(Some(on_result.as_ref().unchecked_ref()));
        recognition.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        recognition.set_onnomatch(Some(on_nomatch.as_ref().unchecked_ref()));
        recognition.set_onend(Some(on_end.as_ref().unchecked_ref()));
        let detach = |r: &SpeechRecognition| {
            detach_results(r);
            r.set_onend(None);
        };
        if recognition.start().is_err() {
            detach(&recognition);
            return Err(E::Internal(START));
        }
        let started_ms = now();

        // 期限は `stop()`（`abort()` ではなく結果の確定を求める）。張れなければ上限を守れないため始めない。
        let on_timeout = Closure::<dyn FnMut()>::new(move || {
            stop(id);
        });
        let Some(timeout_id) = w
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                on_timeout.as_ref().unchecked_ref(),
                max_ms,
            )
            .ok()
        else {
            detach(&recognition);
            recognition.abort();
            return Err(E::Internal(START));
        };
        let mut timers = vec![on_timeout];
        // 経過の表示は画面だけ。張れなくても上限は上の期限が守る。
        let interval_id = if matches!(owner, Owner::Mount { .. }) {
            let n = notify.clone();
            let on_tick = Closure::<dyn FnMut()>::new(move || {
                n(Event::Elapsed((now() - started_ms).max(0.0) as u64));
            });
            let id = w
                .set_interval_with_callback_and_timeout_and_arguments_0(
                    on_tick.as_ref().unchecked_ref(),
                    1_000,
                )
                .ok();
            timers.push(on_tick);
            id
        } else {
            None
        };

        CURRENT.with(|c| {
            *c.borrow_mut() = Some(Session {
                id,
                owner,
                settled: false,
                outcome: None,
                recognition,
                timeout_id: Some(timeout_id),
                interval_id,
                _handlers_keep: vec![on_result, on_error, on_nomatch, on_end],
                _timers_keep: timers,
                notify,
            });
        });
        Ok(())
    }

    /// 公開入口の開始。確定で再描画を求める（`poll_speech_recognition` を呼ぶ機会を作る）。
    pub(crate) fn start_public(id: u64, max: Duration) -> Result<(), E> {
        start(
            id,
            max,
            Owner::Public,
            Rc::new(|e| {
                if matches!(e, Event::Settled) {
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
    fn error_codes_map_to_contract() {
        type E = SpeechRecognitionError;
        for c in ["not-allowed", "service-not-allowed"] {
            assert_eq!(outcome_from_error_code(Some(c)), Err(E::PermissionDenied));
        }
        assert_eq!(
            outcome_from_error_code(Some("no-speech")),
            Ok(SpeechOutcome::NoMatch)
        );
        assert_eq!(
            outcome_from_error_code(Some("aborted")),
            Ok(SpeechOutcome::Cancelled)
        );
        assert_eq!(
            outcome_from_error_code(Some("language-not-supported")),
            Err(E::Unsupported)
        );
        assert_eq!(
            outcome_from_error_code(Some("network")),
            Err(E::Disabled(FAILED))
        );
        for c in [Some("audio-capture"), Some("bad-grammar"), Some("x"), None] {
            assert_eq!(outcome_from_error_code(c), Err(E::Internal(FAILED)));
        }
    }
}

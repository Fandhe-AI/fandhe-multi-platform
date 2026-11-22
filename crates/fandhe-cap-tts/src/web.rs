//! tts の Web 経路（親 #864、Issue #867。#1490 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! `window.speechSynthesis` / `SpeechSynthesisUtterance`（Web Speech API）で発話・停止する。画面の状態型には依存しない
//! （`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebTts`]: `driver::platform_tts()` の wasm32 分岐が返す。`speak` / `stop` は同期で使える。発話の終わり
//!   （`onend` / `onerror`）は非同期のイベントで届くため、[`Tts::wait_outcome`](crate::Tts::wait_outcome) は待てず常に
//!   `Err(Unsupported)`（契約、#1494）。完了を受け取る非同期の入口は #1466 の後続
//! - 画面側 [`speak_utterance`]・[`cancel`]: `driver` の wasm32 版の画面 effect（DOM 出力）が、終わりのイベントを受け取って
//!   画面へ書き戻すために使う
//!
//! # ブラウザ側の制約
//!
//! - **Safari はユーザー操作起点が必須**: `speak()` はボタンの `click` ハンドラから始まる同期チェーンの中で呼ぶ。
//!   DOM 出力の画面は click → 状態更新 → 再描画 → effect の同期チェーンの中で呼ぶ（非同期処理を挟まない）
//! - **非対応ブラウザは `Err`**: `speechSynthesis` が無い環境で黙って成功扱いにしない
//! - **`cancel()` はページ全体の発話を止める**: マウント単位の分離はない（同一ページに複数マウントする用途は無い）
//! - 発話中の `Utterance` と `onend` / `onerror` のクロージャはページで 1 組だけ保持し（[`ACTIVE_HANDLERS`]）、終了・エラー・停止の
//!   どの経路でも解放する。保持しないと Chrome 系で `Utterance` が GC されてイベントが発火しないことがあり、`cancel()` が
//!   イベントを発火させない環境（Safari / Chrome）では解放しないとリークする。`Closure::once_into_js` は発火しなかった側の
//!   `FnOnce` を解放しないため使わない
//!
//! 発話テキストや例外の詳細（`message`）は `console` 出力・送信を一切行わない（security.md A09）。

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{UNAVAILABLE, WebTts, cancel, speak_utterance};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use crate::contract::Tts;
    use crate::error::TtsError;

    /// 非対応ブラウザ・取得失敗時の案内（DOM 出力の画面の `error` へ出る）。
    pub(crate) const UNAVAILABLE: &str =
        "このブラウザでは読み上げを使えません（Web Speech API 非対応）";

    /// 発話中の `Utterance` とそのイベントハンドラ 2 本をまとめて保持する（モジュール doc）。
    struct SpeakHandlers {
        // 発火はしないが、Drop されるまで JS 側から呼び出し可能な状態を保つために保持するだけのフィールド。
        #[allow(dead_code)]
        on_end: Closure<dyn FnMut(web_sys::Event)>,
        #[allow(dead_code)]
        on_error: Closure<dyn FnMut(web_sys::SpeechSynthesisErrorEvent)>,
        utterance: web_sys::SpeechSynthesisUtterance,
    }

    thread_local! {
        /// ページ内で発話は同時に 1 本のみ。停止・onend・onerror の 3 経路すべてがここを共有先として参照する
        /// （wasm32 はシングルスレッドなので Send 不要）。
        static ACTIVE_HANDLERS: RefCell<Option<SpeakHandlers>> = const { RefCell::new(None) };
    }

    /// 発話終了・エラー・停止のいずれの経路でもここを通し、ハンドラを外してから `SpeakHandlers` を破棄する。
    fn release_speak_handlers() {
        ACTIVE_HANDLERS.with(|cell| {
            if let Some(handlers) = cell.borrow_mut().take() {
                handlers.utterance.set_onend(None);
                handlers.utterance.set_onerror(None);
            }
        });
    }

    /// `window.speechSynthesis` を取得する。非対応ブラウザでは getter 自体が無いか `undefined` を返す
    /// （型に現れない JS 側の実態を境界で検証する、security.md A03）。
    fn synthesis() -> Option<web_sys::SpeechSynthesis> {
        let synth = web_sys::window()?.speech_synthesis().ok()?;
        if JsValue::from(synth.clone()).is_undefined() {
            return None;
        }
        Some(synth)
    }

    /// `SpeechSynthesisErrorEvent::error()` を固定文言へ畳む（例外オブジェクトの生 message は転送しない）。
    fn error_message(code: web_sys::SpeechSynthesisErrorCode) -> String {
        use web_sys::SpeechSynthesisErrorCode as E;
        match code {
            E::Canceled | E::Interrupted => "発話が中断されました".to_string(),
            E::AudioBusy | E::AudioHardware => "音声出力デバイスを使用できません".to_string(),
            E::SynthesisUnavailable | E::SynthesisFailed => {
                "この環境では読み上げを使えません".to_string()
            }
            _ => "読み上げに失敗しました".to_string(),
        }
    }

    /// `text` の発話を始める。終わり（`onend` は `Ok`、`onerror` は固定文言の `Err`）を `on_done` へ最大 1 度渡す。
    /// [`cancel`] や次の `speak_utterance` が先にハンドラを解放したときは `on_done` を呼ばない（完了待ちを組む側は
    /// 停止・上書きを自分で確定させる）。
    /// `speechSynthesis` が無い・`Utterance` を作れないときは `on_done` を呼ばず `Err(Unsupported)`。
    /// 直前の発話のハンドラは上書き前に解放する。
    pub(crate) fn speak_utterance(
        text: &str,
        on_done: impl FnOnce(Result<(), String>) + 'static,
    ) -> Result<(), TtsError> {
        let synth = synthesis().ok_or(TtsError::Unsupported)?;
        let utterance = web_sys::SpeechSynthesisUtterance::new_with_text(text)
            .map_err(|_| TtsError::Unsupported)?;
        // onend / onerror のどちらが先でも 1 度だけ渡す。
        let done: DoneSlot = Rc::new(RefCell::new(Some(Box::new(on_done))));
        let on_end = {
            let done = done.clone();
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
                // release_speak_handlers はこのクロージャ自身を drop するため、drop 前に値をローカルへ退避する。
                let done = done.clone();
                release_speak_handlers();
                if let Some(f) = done.borrow_mut().take() {
                    f(Ok(()));
                }
            })
        };
        let on_error = {
            let done = done.clone();
            Closure::<dyn FnMut(web_sys::SpeechSynthesisErrorEvent)>::new(
                move |event: web_sys::SpeechSynthesisErrorEvent| {
                    let message = error_message(event.error());
                    let done = done.clone();
                    release_speak_handlers();
                    if let Some(f) = done.borrow_mut().take() {
                        f(Err(message));
                    }
                },
            )
        };
        utterance.set_onend(Some(on_end.as_ref().unchecked_ref()));
        utterance.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        // 前回分がまだ残っていた場合は上書き前に解放し、Closure を取りこぼさない。
        release_speak_handlers();
        ACTIVE_HANDLERS.with(|cell| {
            *cell.borrow_mut() = Some(SpeakHandlers {
                on_end,
                on_error,
                utterance: utterance.clone(),
            });
        });
        synth.speak(&utterance);
        Ok(())
    }

    /// ページの発話を止め、保持中のハンドラを解放する（`cancel()` が onend / onerror を発火させない環境でもリークしない）。
    /// `speechSynthesis` が無ければ `Err(Unsupported)`。
    pub(crate) fn cancel() -> Result<(), TtsError> {
        let synth = synthesis().ok_or(TtsError::Unsupported)?;
        synth.cancel();
        release_speak_handlers();
        Ok(())
    }

    /// 発話の終わりを 1 度だけ受け取る口（onend / onerror の両方が持つ）。
    type DoneSlot = Rc<RefCell<Option<Box<dyn FnOnce(Result<(), String>)>>>>;

    /// 同期の入口の Web 実装。状態を持たない（JS の値は `ACTIVE_HANDLERS` が持つので `Send + Sync`）。
    pub(crate) struct WebTts;

    /// `speak` が払い出す世代 id（単調増加）。
    static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

    impl Tts for WebTts {
        fn speak(&self, text: &str) -> Result<u64, TtsError> {
            if text.contains('\0') {
                return Err(TtsError::InvalidInput("tts text"));
            }
            let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            if text.trim().is_empty() {
                return Ok(generation);
            }
            // 直前の発話は `speechSynthesis.speak` がキューに積むため、契約（中断してから始める）に合わせて先に止める。
            cancel()?;
            speak_utterance(text, |_| {})?;
            Ok(generation)
        }

        fn stop(&self) -> Result<(), TtsError> {
            cancel()
        }

        /// 発話の終わりは非同期のイベントで届き、呼び出しスレッドを塞いで待てない（契約、#1494）。完了を成功と見せない。
        fn wait_outcome(&self, generation: u64) -> Result<(), TtsError> {
            let _ = generation;
            Err(TtsError::Unsupported)
        }
    }
}

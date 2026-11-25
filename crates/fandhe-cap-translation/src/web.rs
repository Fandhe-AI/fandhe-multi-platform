//! 端末内翻訳の Web 実装（Translator API、Issue #539。#1513 で `fandhe-web-dom` から移した）。
//!
//! 公開入口（`driver` の `begin_translation` 系）と DOM 出力の画面（`driver` の wasm32 版 `translation_effect`）が
//! [`start`] で要求 1 件を始め、結果は渡した `done` で 1 度だけ受け取る。画面の状態型には依存しない（画面への写像は `driver`）。
//! `TextTranslator` trait（`Send + Sync`）は `JsValue` を持てないため通らない。`Translator` は web-sys に型が無いので
//! `js_sys::Reflect` で呼ぶ。Language Detector API は使わない（元言語は呼び出し側が明示する）。
//! 契約（入口・写像・期限・中断・資源）の正は `contract` の「Web（wasm32）」節。
//!
//! # 記録
//!
//! 要求の記録は持ち主（[`Key`]: マウントごと・公開入口）ごとに 1 件。確定（成功・失敗・期限切れ・取り消し・`pagehide`）で
//! `AbortController` を `abort()` し、`Translator` を `destroy()` し、タイマーを解く。記録そのものは Promise の連なりが終わるまで
//! 残す（公開入口はその間 busy。`contract` の「discard」）。マウントの破棄（`release_mount`）は記録をすぐ捨てる。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 持ち主ごとの要求と完了の順序（id 照合）、失敗・期限切れ・非対応を成功へ畳まないこと、`Translator`・タイマーの解放。
//! 守らない: ブラウザごとの訳文の差、所要時間、期限後もブラウザ側の処理が走り切ること、複数タブ。原文・訳文・例外の `message` は
//! console にも出さない（security.md A09）。

use crate::contract::{LANGUAGE_UNSUPPORTED, NOT_INSTALLED, TRANSLATE_DEADLINE, check_result};
use crate::error::TranslationError;

/// 写像表の「それ以外」。
const FAILED: TranslationError = TranslationError::Internal("translation");

/// `Translator.availability()` の結果を判定する。`available` 以外は `create()` を呼ばせない。
pub(crate) fn availability_outcome(s: Option<&str>) -> Result<(), TranslationError> {
    match s {
        Some("available") => Ok(()),
        Some("downloadable" | "downloading") => Err(TranslationError::Internal(NOT_INSTALLED)),
        Some("unavailable") => Err(TranslationError::Internal(LANGUAGE_UNSUPPORTED)),
        _ => Err(FAILED),
    }
}

/// 例外の `name` → 失敗。内部の文言は返さない。
pub(crate) fn error_from_name(name: Option<&str>) -> TranslationError {
    match name {
        Some("NotAllowedError") => TranslationError::PermissionDenied,
        _ => FAILED,
    }
}

/// `availability()` の同期例外 → 失敗。公開入口は契約どおり `Internal("translation")`、画面は移す前と同じく例外の `name` で写す
/// （`NotAllowedError` → `PermissionDenied`）。
pub(crate) fn availability_throw(public: bool, name: Option<&str>) -> TranslationError {
    if public {
        FAILED
    } else {
        error_from_name(name)
    }
}

/// `translate()` の戻り値を判定する。文字列でなければ失敗、空は `Internal(EMPTY)`。trim はしない。
pub(crate) fn result_outcome(v: Option<String>) -> Result<String, TranslationError> {
    v.ok_or(FAILED).and_then(check_result)
}

/// 開始から期限以上経ったか（`performance.now()` の単調時計、ミリ秒）。
pub(crate) fn is_late(started_ms: f64, now_ms: f64) -> bool {
    now_ms - started_ms >= TRANSLATE_DEADLINE.as_secs_f64() * 1000.0
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{Key, cancel, is_running, release_mount, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use super::{
        FAILED, availability_outcome, availability_throw, error_from_name, is_late, result_outcome,
    };
    use crate::contract::{INTERRUPTED, TIMEOUT, TRANSLATE_DEADLINE, validate_request};
    use crate::error::TranslationError;

    /// 要求の持ち主。マウントごとの画面と公開入口は記録を共有しない（`contract` の「公開入口」）。
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) enum Key {
        Mount(u64),
        Public,
    }

    type Done = Box<dyn FnOnce(Result<String, TranslationError>)>;

    /// 持ち主ごとの要求 1 件。
    struct Session {
        /// 画面の世代、または公開入口の要求 id。
        id: u64,
        /// 結果を確定済みか。以後の通知はすべて捨てる。
        finished: bool,
        timer_id: Option<i32>,
        /// タイマー発火中に drop しないよう、記録を外すまで保持する。
        _timer_cb: Closure<dyn FnMut()>,
        controller: web_sys::AbortController,
        /// 作成済みの `Translator`。
        translator: Option<JsValue>,
        done: Option<Done>,
    }

    thread_local! {
        static SESSIONS: RefCell<HashMap<Key, Session>> = RefCell::new(HashMap::new());
        static PAGEHIDE: Cell<bool> = const { Cell::new(false) };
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

    /// タイマーを解き、翻訳を打ち切り、`Translator` を破棄する。例外は握りつぶす（後始末のため）。
    fn release(s: &mut Session) {
        if let (Some(w), Some(id)) = (web_sys::window(), s.timer_id.take()) {
            w.clear_timeout_with_handle(id);
        }
        s.controller.abort();
        if let Some(t) = s.translator.take() {
            let _ = call(&t, "destroy", &[]);
        }
    }

    fn live(key: Key) -> bool {
        match key {
            Key::Mount(m) => fandhe_platform_web::is_live(m),
            Key::Public => true,
        }
    }

    /// 持ち主が有効で、id が一致し、未確定のときだけ `f` を実行する（契約表 2）。
    fn with_live<R>(key: Key, id: u64, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        if !live(key) {
            return None;
        }
        SESSIONS.with(|m| {
            m.borrow_mut()
                .get_mut(&key)
                .filter(|s| s.id == id && !s.finished)
                .map(f)
        })
    }

    /// 確定の共通処理。確定済みにして資源を放してから、借用の外で `done` を 1 度だけ呼ぶ。
    fn settle(key: Key, id: u64, r: Result<String, TranslationError>) {
        let done = with_live(key, id, |s| {
            s.finished = true;
            release(s);
            s.done.take()
        })
        .flatten();
        if let Some(done) = done {
            done(r);
        }
    }

    /// 記録を外して解放する。実行中の Closure の外（Promise の連なりの終わり・マウント破棄）からだけ呼ぶ。
    fn remove(key: Key, id: Option<u64>) {
        let s = SESSIONS.with(|m| {
            let mut m = m.borrow_mut();
            if m.get(&key).is_some_and(|s| id.is_none_or(|id| s.id == id)) {
                m.remove(&key)
            } else {
                None
            }
        });
        if let Some(mut s) = s {
            release(&mut s);
        }
    }

    /// `key` の記録があるか（Promise の連なりが終わっていない）。公開入口の busy と、画面の二重発送の判定に使う。
    pub(crate) fn is_running(key: Key, id: Option<u64>) -> bool {
        SESSIONS.with(|m| {
            m.borrow()
                .get(&key)
                .is_some_and(|s| id.is_none_or(|id| s.id == id))
        })
    }

    /// 取り消し（公開入口の discard）。結果は `done` に失敗として 1 度だけ渡る。
    pub(crate) fn cancel(key: Key, id: u64) {
        settle(key, id, Err(FAILED));
    }

    /// マウント破棄時に、そのマウントの要求を止めて記録を捨てる（`on_mount_release` から呼ばれる）。
    pub(crate) fn release_mount(mount: u64) {
        remove(Key::Mount(mount), None);
    }

    /// `pagehide` で途中の要求をすべて中断として確定する。リスナーは初回の開始で付け、ページの寿命まで持つ。
    fn listen_pagehide(w: &web_sys::Window) {
        if PAGEHIDE.with(|p| p.replace(true)) {
            return;
        }
        let cb: Closure<dyn FnMut()> = Closure::new(|| {
            let open: Vec<(Key, u64)> = SESSIONS.with(|m| {
                m.borrow()
                    .iter()
                    .filter(|(_, s)| !s.finished)
                    .map(|(k, s)| (*k, s.id))
                    .collect()
            });
            for (key, id) in open {
                settle(key, id, Err(TranslationError::Internal(INTERRUPTED)));
            }
        });
        let _ = w.add_event_listener_with_callback("pagehide", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    /// 内部の打ち切り理由。`Gone` は要求がもう現在のものでないこと（何も確定しない）。
    enum Stop {
        Gone,
        Fail(TranslationError),
    }

    fn alive(key: Key, id: u64) -> Result<(), Stop> {
        with_live(key, id, |_| ()).ok_or(Stop::Gone)
    }

    fn js_fail(e: JsValue) -> Stop {
        Stop::Fail(error_from_name(get(&e, "name").as_string().as_deref()))
    }

    /// 要求を始める。検査・`availability()` の呼び出しは同期で行い、失敗は `Err`（`done` は呼ばれない）。
    /// 成功したら結果は `done` へ 1 度だけ渡る。`key` の前の記録は置き換える（公開入口は呼び出し側が busy を確かめる）。
    pub(crate) fn start(
        key: Key,
        id: u64,
        text: &str,
        source: &str,
        target: &str,
        done: impl FnOnce(Result<String, TranslationError>) + 'static,
    ) -> Result<(), TranslationError> {
        validate_request(text, source, target)?;
        let w = web_sys::window().ok_or(TranslationError::Unsupported)?;
        let ctor = get(&w, "Translator");
        if get(&w, "isSecureContext").as_bool() != Some(true)
            || !(ctor.is_object() || ctor.is_function())
            || !get(&ctor, "availability").is_function()
            || !get(&ctor, "create").is_function()
        {
            return Err(TranslationError::Unsupported);
        }
        let controller = web_sys::AbortController::new().map_err(|_| FAILED)?;
        // 言語タグは `validate_request` を通った値だけを渡す。
        let opts = obj(&[
            ("sourceLanguage", source.into()),
            ("targetLanguage", target.into()),
        ]);
        let status = call(&ctor, "availability", std::slice::from_ref(&opts)).map_err(|e| {
            availability_throw(key == Key::Public, get(&e, "name").as_string().as_deref())
        })?;

        listen_pagehide(&w);
        let started = now();
        let timer_cb: Closure<dyn FnMut()> =
            Closure::new(move || settle(key, id, Err(TranslationError::Internal(TIMEOUT))));
        let timer_id = w
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                timer_cb.as_ref().unchecked_ref(),
                TRANSLATE_DEADLINE.as_millis() as i32,
            )
            .ok();
        let signal: JsValue = controller.signal().into();
        remove(key, None);
        SESSIONS.with(|m| {
            m.borrow_mut().insert(
                key,
                Session {
                    id,
                    finished: false,
                    timer_id,
                    _timer_cb: timer_cb,
                    controller,
                    translator: None,
                    done: Some(Box::new(done)),
                },
            );
        });
        let text = text.to_owned();
        spawn_local(async move {
            match run(key, id, ctor, opts, status, signal, text).await {
                Err(Stop::Gone) => {}
                Err(Stop::Fail(e)) => settle(key, id, Err(e)),
                // 期限の後に届いた成功は成功にしない（契約表 3）。
                Ok(_) if is_late(started, now()) => {
                    settle(key, id, Err(TranslationError::Internal(TIMEOUT)))
                }
                Ok(t) => settle(key, id, Ok(t)),
            }
            // Promise の連なりが終わった。ここで記録を外す（公開入口の busy が解ける）。
            remove(key, Some(id));
        });
        Ok(())
    }

    /// 可否判定 → 作成 → 1 回の `translate`。各 `await` の後に現在の要求かを確かめる。
    async fn run(
        key: Key,
        id: u64,
        ctor: JsValue,
        opts: JsValue,
        status: JsValue,
        signal: JsValue,
        text: String,
    ) -> Result<String, Stop> {
        let status = wait(Ok(status)).await.map_err(js_fail)?;
        alive(key, id)?;
        // `available` 以外では `create()` を呼ばない（言語パックのダウンロードを始めない）。
        availability_outcome(status.as_string().as_deref()).map_err(Stop::Fail)?;

        let _ = Reflect::set(&opts, &"signal".into(), &signal);
        let tr = wait(call(&ctor, "create", &[opts]))
            .await
            .map_err(js_fail)?;
        // 戻った時点で要求が無効なら、作った `Translator` をその場で破棄する。
        if with_live(key, id, |s| s.translator = Some(tr.clone())).is_none() {
            let _ = call(&tr, "destroy", &[]);
            return Err(Stop::Gone);
        }
        let res = wait(call(
            &tr,
            "translate",
            &[text.into(), obj(&[("signal", signal)])],
        ))
        .await
        .map_err(js_fail)?;
        alive(key, id)?;
        result_outcome(res.as_string()).map_err(Stop::Fail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::EMPTY;

    #[test]
    fn availability_only_available_passes() {
        assert_eq!(availability_outcome(Some("available")), Ok(()));
        for s in ["downloadable", "downloading"] {
            assert_eq!(
                availability_outcome(Some(s)),
                Err(TranslationError::Internal(NOT_INSTALLED))
            );
        }
        assert_eq!(
            availability_outcome(Some("unavailable")),
            Err(TranslationError::Internal(LANGUAGE_UNSUPPORTED))
        );
        assert_eq!(availability_outcome(Some("x")), Err(FAILED));
        assert_eq!(availability_outcome(None), Err(FAILED));
    }

    #[test]
    fn error_names_hide_messages() {
        assert_eq!(
            error_from_name(Some("NotAllowedError")),
            TranslationError::PermissionDenied
        );
        assert_eq!(error_from_name(Some("X")), FAILED);
        assert_eq!(error_from_name(None), FAILED);
    }

    /// 画面は移す前と同じく `NotAllowedError` を許可なしに写し、公開入口は汎用の失敗にする（退行の固定）。
    #[test]
    fn availability_throw_keeps_screen_mapping() {
        assert_eq!(
            availability_throw(false, Some("NotAllowedError")),
            TranslationError::PermissionDenied
        );
        assert_eq!(availability_throw(false, Some("X")), FAILED);
        assert_eq!(availability_throw(true, Some("NotAllowedError")), FAILED);
    }

    #[test]
    fn result_outcome_branches() {
        for blank in ["", " \n"] {
            assert_eq!(
                result_outcome(Some(blank.into())),
                Err(TranslationError::Internal(EMPTY))
            );
        }
        assert_eq!(result_outcome(None), Err(FAILED));
        assert_eq!(result_outcome(Some(" Hi ".into())), Ok(" Hi ".to_string()));
    }

    #[test]
    fn late_boundary() {
        assert!(!is_late(0.0, 29_999.0));
        assert!(is_late(0.0, 30_000.0));
        assert!(!is_late(0.0, f64::NAN));
    }
}

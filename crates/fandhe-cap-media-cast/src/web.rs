//! media-cast の Web 実装（Remote Playback API = `HTMLMediaElement.remote`。#1517 で `fandhe-web-dom` の `media_cast.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。[`MediaCast`](crate::MediaCast) をそのまま実装し、`driver` の
//! `platform_media_cast()` の wasm32 分岐（外のアプリ）と、DOM 出力の画面（`driver` の wasm32 版 `cast_show_effect`。
//! マウントごとに 1 つ）が使う。画面の状態型には依存しない（§8.1）。`<audio loop>`・blob URL・要素の購読は
//! `fandhe_platform_web` の音声の土台（`AudioPlacement::HiddenInBody`）が持ち、`remote` と `pagehide` の購読は本ファイルが持つ。
//!
//! | 事象 | ブラウザの観測点 | snapshot |
//! |------|------------------|----------|
//! | 再生の確定 | `play()` の resolve・reject | `Playing`。reject は [`play_failure`]、`AbortError` は `Stopped` |
//! | 受信機・OS の UI から止めた | 確定後の要素の `pause` | `Stopped` |
//! | 音源の失敗 | 要素の `error` | `Failed(Os)` |
//! | 出力先の選択 | `remote.prompt()` の resolve・reject | 経路は `remote.state` から。reject は [`prompt_outcome`] |
//! | 経路 | `remote` の `connecting`・`connect`・`disconnect` | `Connecting`・`Connected { name: None }`・`Disconnected` |
//! | 中断 | `pagehide`（bfcache を含む）だけ | `Interrupted`。戻っても再開しない。`visibilitychange` では止めない |
//!
//! 状態が非同期に変わったら、表の借用を外してから持ち主の `on_change` を呼ぶ。`play()`・`prompt()` は呼ばれた中で、表の借用の外から
//! 同期に呼ぶ（transient activation を保つ）。期限は呼び出し側が測る。例外は `name` だけを読み、`message` は読まない。

use crate::contract::{CastFailure, RouteState};
use fandhe_platform_web::PlayError;

/// WAV の上限（Windows と同じ）。
const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;

/// `remote.state` → 経路。未知の値を `Connected` にしない。
fn route_from_state(state: &str) -> RouteState {
    match state {
        "connecting" => RouteState::Connecting,
        "connected" => RouteState::Connected { name: None },
        _ => RouteState::Local,
    }
}

/// `prompt()` の結果の分類。
#[derive(Debug, PartialEq, Eq)]
enum PromptOutcome {
    /// 選んだ・利用者が閉じた。失敗にせず `remote.state` から経路を戻す。
    Settled,
    /// 出力先が見つからない。
    NoDevices,
    /// 失敗。
    Failed(CastFailure),
}

/// `prompt()` の拒否（例外の `name`）を分類する。
fn prompt_outcome(name: Option<&str>) -> PromptOutcome {
    match name {
        Some("NotAllowedError") => PromptOutcome::Settled,
        Some("NotFoundError") => PromptOutcome::NoDevices,
        Some("NotSupportedError") => PromptOutcome::Failed(CastFailure::SourceNotSupported),
        _ => PromptOutcome::Failed(CastFailure::Os),
    }
}

/// `play()` の拒否 → 失敗。`None` は AbortError（開始中に止めた。失敗にせず `Stopped`）。
fn play_failure(e: PlayError) -> Option<CastFailure> {
    match e {
        PlayError::Blocked => Some(CastFailure::Blocked),
        PlayError::Aborted => None,
        PlayError::Unsupported | PlayError::Other => Some(CastFailure::Os),
    }
}

/// ピッカーの拒否を反映してよい経路か。保留中に再生が先に確定すると `Choosing` から `Local` へ戻りうるため `Local` も含める。
/// 接続系の経路では別の確定が優先なので触らない。
fn picker_open(r: &RouteState) -> bool {
    matches!(r, RouteState::Choosing | RouteState::Local)
}

/// 読み込める WAV の長さか（0 バイトと上限超えは不正）。
fn wav_len_ok(len: usize) -> bool {
    (1..=MAX_WAV_BYTES).contains(&len)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::WebMediaCast;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;

    use fandhe_platform_web::{
        Audio, AudioEvent, AudioOpenError, AudioPlacement, PlayError, open_audio, play_audio,
    };
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::EventTarget;

    use super::{
        PromptOutcome, picker_open, play_failure, prompt_outcome, route_from_state, wav_len_ok,
    };
    use crate::contract::{
        CastFailure, CastPlayback, CastSnapshot, MediaCast, PickerKind, RouteState,
    };
    use crate::error::MediaCastError;

    type Listener = (EventTarget, &'static str, Closure<dyn FnMut()>);

    /// 1 世代ぶんの資源。[`free`] で解放する。
    struct Res {
        audio: Audio,
        remote: JsValue,
        /// `remote` と `pagehide` の購読（要素の購読は土台が持つ）。
        listeners: Vec<Listener>,
    }

    /// 実装 1 つぶんの状態。
    struct Cast {
        generation: u64,
        playback: CastPlayback,
        route: RouteState,
        res: Option<Res>,
        /// `play()` を呼ぶたびに進める。前の `play()` の遅れた結果を捨てる。
        play_seq: u64,
        /// `play()` の確定待ち。この間の `pause` は停止にしない。
        starting: bool,
        picker_seq: u64,
        /// 保留中の `prompt()` の要求 id。完了（選択・拒否・キャンセル）でだけ解除する。
        picker: Option<u64>,
        on_change: Rc<dyn Fn()>,
    }

    thread_local! {
        static CASTS: RefCell<HashMap<u64, Cast>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    /// Web の実装。`Send + Sync` のため id だけを持ち、JS の値は `CASTS` に置く。drop で資源を解放する。
    pub(crate) struct WebMediaCast {
        id: u64,
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn remote_route(remote: &JsValue) -> RouteState {
        route_from_state(&get(remote, "state").as_string().unwrap_or_default())
    }

    /// 購読を外す → `disableRemotePlayback`（接続中なら UA に切断させる）→ 土台の drop。表の借用の外で呼ぶ。
    fn free(r: Res) {
        for (target, name, cb) in r.listeners {
            let _ = target.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
            // 実行中のコールバックの中から呼ばれうるため、`Closure` の drop は次のタスクへ延ばす。
            spawn_local(async move { drop(cb) });
        }
        let _ = Reflect::set(
            r.audio.element(),
            &JsValue::from_str("disableRemotePlayback"),
            &JsValue::TRUE,
        );
        drop(r.audio);
    }

    /// 状態を書き換え、`f` が `true` を返したら借用の外で `on_change` を呼ぶ。
    fn transition(id: u64, f: impl FnOnce(&mut Cast) -> bool) {
        let notify = CASTS.with(|t| {
            let mut t = t.borrow_mut();
            let c = t.get_mut(&id)?;
            f(c).then(|| Rc::clone(&c.on_change))
        });
        if let Some(f) = notify {
            f();
        }
    }

    /// 今の世代のイベントだけを反映する。
    fn on_event(id: u64, generation: u64, f: impl FnOnce(&mut Cast) -> bool) {
        transition(id, |c| c.generation == generation && f(c));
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

    fn subscribe(id: u64, generation: u64, remote: &JsValue) -> Vec<Listener> {
        let mut out = Vec::new();
        if let Ok(rt) = remote.clone().dyn_into::<EventTarget>() {
            for (name, route) in [
                ("connecting", RouteState::Connecting),
                ("connect", RouteState::Connected { name: None }),
                ("disconnect", RouteState::Disconnected),
            ] {
                listen(&mut out, rt.clone(), name, move || {
                    let route = route.clone();
                    on_event(id, generation, |c| {
                        c.route = route;
                        true
                    })
                });
            }
        }
        if let Some(w) = web_sys::window() {
            listen(&mut out, w.into(), "pagehide", move || interrupt(id));
        }
        out
    }

    /// 鳴っている・確定待ちのときだけ中断する。戻っても再開しない。
    fn interrupt(id: u64) {
        transition(id, |c| {
            let Some(r) = &c.res else { return false };
            if r.audio.element().paused() && !c.starting {
                return false;
            }
            c.starting = false;
            let _ = r.audio.element().pause();
            c.playback = CastPlayback::Interrupted;
            true
        });
    }

    fn settle(id: u64, generation: u64, seq: u64, r: Result<(), PlayError>) {
        on_event(id, generation, |c| {
            if c.play_seq != seq || !c.starting {
                return false;
            }
            c.starting = false;
            c.playback = match r {
                Ok(()) => CastPlayback::Playing,
                Err(e) => play_failure(e).map_or(CastPlayback::Stopped, CastPlayback::Failed),
            };
            true
        });
    }

    fn after_prompt(id: u64, generation: u64, rid: u64, r: Result<(), JsValue>) {
        let outcome = match r {
            Ok(()) => PromptOutcome::Settled,
            Err(e) => prompt_outcome(get(&e, "name").as_string().as_deref()),
        };
        on_event(id, generation, |c| {
            if c.picker != Some(rid) {
                return false;
            }
            c.picker = None;
            let Some(r) = &c.res else { return false };
            match outcome {
                PromptOutcome::Settled => c.route = remote_route(&r.remote),
                PromptOutcome::NoDevices if picker_open(&c.route) => {
                    c.route = RouteState::NoDevices
                }
                PromptOutcome::Failed(f) if picker_open(&c.route) => {
                    c.starting = false;
                    c.playback = CastPlayback::Failed(f);
                }
                _ => {}
            }
            true
        });
    }

    impl WebMediaCast {
        /// `on_change` は再生・経路・ピッカーの結果が非同期に変わったときに呼ぶ（同期の操作では呼ばない）。
        pub(crate) fn new(on_change: Rc<dyn Fn()>) -> Self {
            let id = NEXT_ID.with(|c| {
                let id = c.get();
                c.set(id + 1);
                id
            });
            let cast = Cast {
                generation: 0,
                playback: CastPlayback::Idle,
                route: RouteState::Local,
                res: None,
                play_seq: 0,
                starting: false,
                picker_seq: 0,
                picker: None,
                on_change,
            };
            CASTS.with(|t| t.borrow_mut().insert(id, cast));
            Self { id }
        }

        /// 世代が合い資源があるときだけ `f` を呼ぶ。
        fn current<R>(
            &self,
            generation: u64,
            f: impl FnOnce(&mut Cast) -> R,
        ) -> Result<R, MediaCastError> {
            CASTS.with(|t| {
                t.borrow_mut()
                    .get_mut(&self.id)
                    .filter(|c| c.generation == generation && c.res.is_some())
                    .map(f)
                    .ok_or(MediaCastError::InvalidInput)
            })
        }

        /// 資源を表から取り出して借用の外で解放する。`remove` は表の行ごと外す（drop）。
        fn free_row(&self, remove: bool) {
            let taken = CASTS.with(|t| {
                let mut t = t.borrow_mut();
                if remove {
                    return t.remove(&self.id).and_then(|c| c.res);
                }
                let c = t.get_mut(&self.id)?;
                c.playback = CastPlayback::Idle;
                c.route = RouteState::Local;
                c.starting = false;
                c.picker = None;
                c.res.take()
            });
            if let Some(r) = taken {
                free(r);
            }
        }
    }

    impl Drop for WebMediaCast {
        fn drop(&mut self) {
            self.free_row(true);
        }
    }

    impl MediaCast for WebMediaCast {
        fn prepare(&self, wav: Arc<[u8]>) -> Result<u64, MediaCastError> {
            if !wav_len_ok(wav.len()) {
                return Err(MediaCastError::InvalidInput);
            }
            let id = self.id;
            // 前の世代を表から取り出し、借用の外で解放してから開く。
            let generation = CASTS
                .with(|t| {
                    let mut t = t.borrow_mut();
                    let c = t.get_mut(&id)?;
                    c.generation += 1;
                    Some(c.generation)
                })
                .ok_or(MediaCastError::Internal)?;
            self.free_row(false);
            // 土台は要素の購読を `src` より先に付ける。`ended` は `loop` のため届かない。
            let audio = open_audio(&wav, AudioPlacement::HiddenInBody, move |ev| {
                on_event(id, generation, |c| match ev {
                    // 受信機・OS の UI から止められた。確定待ちの間は停止にしない（期限・`play()` の結果が決める）。
                    AudioEvent::Pause if !c.starting && c.playback == CastPlayback::Playing => {
                        c.playback = CastPlayback::Stopped;
                        true
                    }
                    AudioEvent::Error => {
                        c.starting = false;
                        c.playback = CastPlayback::Failed(CastFailure::Os);
                        true
                    }
                    _ => false,
                })
            })
            .map_err(|e| match e {
                AudioOpenError::Unsupported => MediaCastError::Unsupported,
                AudioOpenError::Other => MediaCastError::Internal,
            })?;
            // 非対応（Firefox 等）なら `audio` の drop が要素・URL を解放する。
            let remote = get(audio.element(), "remote");
            if !remote.is_object() || !get(&remote, "prompt").is_function() {
                return Err(MediaCastError::Unsupported);
            }
            audio.element().set_loop(true);
            let route = remote_route(&remote);
            let listeners = subscribe(id, generation, &remote);
            let res = Res {
                audio,
                remote,
                listeners,
            };
            let stale = CASTS.with(|t| {
                let mut t = t.borrow_mut();
                let Some(c) = t.get_mut(&id).filter(|c| c.generation == generation) else {
                    return Some(res);
                };
                c.res = Some(res);
                c.playback = CastPlayback::Ready;
                c.route = route;
                None
            });
            if let Some(r) = stale {
                free(r);
            }
            Ok(generation)
        }

        fn play(&self, generation: u64) -> Result<(), MediaCastError> {
            let (el, seq) = self.current(generation, |c| {
                c.play_seq += 1;
                c.starting = true;
                // 確定までは前の `Stopped`・`Interrupted` を見せない（画面の `Starting` を前の結果で終わらせない）。
                c.playback = CastPlayback::Ready;
                let el = c.res.as_ref().map(|r| r.audio.element().clone());
                (el, c.play_seq)
            })?;
            let el = el.ok_or(MediaCastError::Internal)?;
            let id = self.id;
            match play_audio(&el) {
                Ok(played) => spawn_local(async move { settle(id, generation, seq, played.await) }),
                Err(e) => settle(id, generation, seq, Err(e)),
            }
            Ok(())
        }

        fn stop(&self, generation: u64) -> Result<(), MediaCastError> {
            self.current(generation, |c| {
                if c.starting || c.playback == CastPlayback::Playing {
                    c.starting = false;
                    if let Some(r) = &c.res {
                        let _ = r.audio.element().pause();
                    }
                    c.playback = CastPlayback::Stopped;
                }
            })
        }

        fn show_picker(&self, generation: u64) -> Result<(), MediaCastError> {
            let started = self.current(generation, |c| {
                c.route = RouteState::Choosing;
                // 保留中なら出し直さない（`prompt()` の二重呼び出し防止）。
                if c.picker.is_some() {
                    return None;
                }
                c.picker_seq += 1;
                c.picker = Some(c.picker_seq);
                c.res.as_ref().map(|r| (r.remote.clone(), c.picker_seq))
            })?;
            let Some((remote, rid)) = started else {
                return Ok(());
            };
            let id = self.id;
            let ret = get(&remote, "prompt")
                .dyn_into::<Function>()
                .and_then(|f| f.call0(&remote));
            match ret.map(|p| p.dyn_into::<Promise>()) {
                Ok(Ok(p)) => spawn_local(async move {
                    let r = JsFuture::from(p).await.map(drop);
                    after_prompt(id, generation, rid, r);
                }),
                Ok(Err(_)) => after_prompt(id, generation, rid, Ok(())),
                Err(e) => after_prompt(id, generation, rid, Err(e)),
            }
            Ok(())
        }

        fn snapshot(&self) -> CastSnapshot {
            CASTS.with(|t| {
                let t = t.borrow();
                let c = t.get(&self.id);
                CastSnapshot {
                    generation: c.map_or(0, |c| c.generation),
                    playback: c.map_or(CastPlayback::Idle, |c| c.playback),
                    route: c.map_or(RouteState::Local, |c| c.route.clone()),
                    picker: PickerKind::App,
                }
            })
        }

        /// 購読を外す → `disableRemotePlayback` → 土台の drop。冪等。
        fn release(&self) {
            self.free_row(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_never_invents_connected() {
        assert_eq!(route_from_state("connecting"), RouteState::Connecting);
        assert_eq!(
            route_from_state("connected"),
            RouteState::Connected { name: None }
        );
        assert_eq!(route_from_state("disconnected"), RouteState::Local);
        assert_eq!(route_from_state("???"), RouteState::Local);
    }

    #[test]
    fn prompt_cancel_is_not_failure() {
        assert_eq!(
            prompt_outcome(Some("NotAllowedError")),
            PromptOutcome::Settled
        );
        assert_eq!(
            prompt_outcome(Some("NotFoundError")),
            PromptOutcome::NoDevices
        );
        assert_eq!(
            prompt_outcome(Some("NotSupportedError")),
            PromptOutcome::Failed(CastFailure::SourceNotSupported)
        );
        assert_eq!(prompt_outcome(None), PromptOutcome::Failed(CastFailure::Os));
    }

    #[test]
    fn play_failure_mapping() {
        assert_eq!(play_failure(PlayError::Blocked), Some(CastFailure::Blocked));
        assert_eq!(play_failure(PlayError::Aborted), None);
        for e in [PlayError::Unsupported, PlayError::Other] {
            assert_eq!(play_failure(e), Some(CastFailure::Os));
        }
    }

    #[test]
    fn picker_rejection_only_while_open() {
        assert!(picker_open(&RouteState::Choosing) && picker_open(&RouteState::Local));
        assert!(!picker_open(&RouteState::Connecting));
        assert!(!picker_open(&RouteState::Connected { name: None }));
    }

    #[test]
    fn wav_len_bounds() {
        assert!(!wav_len_ok(0));
        assert!(wav_len_ok(MAX_WAV_BYTES));
        assert!(!wav_len_ok(MAX_WAV_BYTES + 1));
    }
}

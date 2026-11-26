//! media-playback の Web 実装（`HTMLMediaElement`。#1517 で `fandhe-web-dom` の `media_playback.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。[`MediaPlayback`](crate::MediaPlayback) をそのまま実装し、`driver` の
//! `platform_media_playback()` の wasm32 分岐（外のアプリ）と、DOM 出力の画面（`driver` の wasm32 版 `audio_play_effect`。
//! マウントごとに 1 つ）が使う。画面の状態型には依存しない（§8.1）。Blob・blob URL・`<audio>`・要素の購読は
//! `fandhe_platform_web` の音声の土台が持ち、drop 1 か所で解放される。`pagehide`・`visibilitychange` の購読は本ファイルが持つ。
//!
//! | 事象 | ブラウザの観測点 | snapshot の段 |
//! |------|------------------|---------------|
//! | 開始 | `play()` を同期に呼ぶ | `Loading` |
//! | 開始の確定 | `play()` の resolve | `Playing` |
//! | 拒否 | `play()` の同期例外・reject | [`failure_from_play_error`]。`AbortError` は写さない（後の pause・stop が決める） |
//! | 最後まで鳴った | `ended` | `Ended` |
//! | デコード失敗 | `error` | `Failed(Decode)` |
//! | 中断 | `pagehide`（bfcache を含む）・`visibilitychange`（hidden） | `Interrupted`。戻っても再開しない |
//!
//! 段が非同期に変わったら、表の借用を外してから持ち主の `on_change` を呼ぶ。`play()` も表の借用の外で呼び、
//! 前の世代の `<audio>` は表から取り出してから drop する。期限は呼び出し側が測る。例外の `message` は読まない。

use crate::contract::PlaybackFailure;
use fandhe_platform_web::PlayError;

/// WAV の上限（Apple・Windows・Android と同じ）。
const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;

/// `play()` の拒否 → 失敗。`None` は AbortError（キャンセル扱いで失敗にしない）。
pub(crate) fn failure_from_play_error(e: PlayError) -> Option<PlaybackFailure> {
    match e {
        PlayError::Blocked => Some(PlaybackFailure::Blocked),
        PlayError::Aborted => None,
        PlayError::Unsupported => Some(PlaybackFailure::Decode),
        PlayError::Other => Some(PlaybackFailure::Internal),
    }
}

/// 中断すべきか。保持フラグではなく要素の実際の `paused` と開始待ちの有無で判断する（二重通知で二重に動かない）。
fn should_interrupt(paused: bool, loading: bool) -> bool {
    !paused || loading
}

/// 読み込める WAV の長さか（0 バイトと上限超えは不正）。
fn wav_len_ok(len: usize) -> bool {
    (1..=MAX_WAV_BYTES).contains(&len)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::WebMediaPlayback;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;

    use fandhe_platform_web::{
        Audio, AudioEvent, AudioOpenError, AudioPlacement, PlayError, open_audio, play_audio,
    };
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::spawn_local;

    use super::{failure_from_play_error, should_interrupt, wav_len_ok};
    use crate::contract::{
        MediaPlayback, PlaybackFailure, PlaybackPhase, PlaybackSnapshot, secs_to_ms,
    };
    use crate::error::MediaPlaybackError;

    type Cb = Closure<dyn FnMut(JsValue)>;

    /// 実装 1 つぶんの資源。
    struct Player {
        /// 今の世代の `<audio>`。`load` の前と `shutdown` の後は `None`。
        audio: Option<Audio>,
        generation: u64,
        phase: PlaybackPhase,
        /// `play()` を呼ぶたびに進める。前の `play()` の遅れた resolve・reject を捨てる。
        play_seq: u64,
        /// 段が非同期に変わったときに表の借用の外で呼ぶ。
        on_change: Rc<dyn Fn()>,
        /// `pagehide`・`visibilitychange` の購読（最初の `load` で張る）。
        listeners: Option<(Cb, Cb)>,
    }

    thread_local! {
        static PLAYERS: RefCell<HashMap<u64, Player>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    /// Web の実装。`Send + Sync` のため id だけを持ち、JS の値は `PLAYERS` に置く。drop で資源を解放する。
    pub(crate) struct WebMediaPlayback {
        id: u64,
    }

    impl WebMediaPlayback {
        /// `on_change` は resolve・reject・`ended`・`error`・中断で段が変わったときに呼ぶ（同期の操作では呼ばない）。
        pub(crate) fn new(on_change: Rc<dyn Fn()>) -> Self {
            let id = NEXT_ID.with(|c| {
                let id = c.get();
                c.set(id + 1);
                id
            });
            let player = Player {
                audio: None,
                generation: 0,
                phase: PlaybackPhase::Idle,
                play_seq: 0,
                on_change,
                listeners: None,
            };
            PLAYERS.with(|p| p.borrow_mut().insert(id, player));
            Self { id }
        }

        /// 世代が合うときだけ段を書き換え、`<audio>` を触る。
        fn with_current<R>(
            &self,
            generation: u64,
            f: impl FnOnce(&mut Player) -> R,
        ) -> Result<R, MediaPlaybackError> {
            PLAYERS.with(|p| {
                p.borrow_mut()
                    .get_mut(&self.id)
                    .filter(|pl| pl.generation == generation && pl.audio.is_some())
                    .map(f)
                    .ok_or(MediaPlaybackError::InvalidInput(
                        "media_playback generation",
                    ))
            })
        }

        /// 資源を表から取り出して借用の外で解放する。`remove` は表の行ごと外す（drop）。
        fn release(&self, remove: bool) {
            let taken = PLAYERS.with(|p| {
                let mut p = p.borrow_mut();
                if remove {
                    p.remove(&self.id).map(|pl| (pl.audio, pl.listeners))
                } else {
                    p.get_mut(&self.id).map(|pl| {
                        pl.phase = PlaybackPhase::Idle;
                        (pl.audio.take(), pl.listeners.take())
                    })
                }
            });
            let Some((audio, listeners)) = taken else {
                return;
            };
            if let Some((on_pagehide, on_visibility)) = listeners {
                if let Some(w) = web_sys::window() {
                    let _ = w.remove_event_listener_with_callback(
                        "pagehide",
                        on_pagehide.as_ref().unchecked_ref(),
                    );
                    if let Some(d) = w.document() {
                        let _ = d.remove_event_listener_with_callback(
                            "visibilitychange",
                            on_visibility.as_ref().unchecked_ref(),
                        );
                    }
                }
                // 実行中のコールバックの中から呼ばれうるため、`Closure` の drop は次のタスクへ延ばす。
                spawn_local(async move { drop((on_pagehide, on_visibility)) });
            }
            drop(audio);
        }
    }

    impl Drop for WebMediaPlayback {
        fn drop(&mut self) {
            self.release(true);
        }
    }

    /// 表の行の段を書き換え、変わったら借用の外で `on_change` を呼ぶ。`f` が `None` を返したら何もしない。
    fn transition(id: u64, f: impl FnOnce(&mut Player) -> Option<PlaybackPhase>) {
        let notify = PLAYERS.with(|p| {
            let mut p = p.borrow_mut();
            let pl = p.get_mut(&id)?;
            pl.phase = f(pl)?;
            Some(Rc::clone(&pl.on_change))
        });
        if let Some(f) = notify {
            f();
        }
    }

    /// `play()` の確定。今の `play()` の開始待ちのときだけ反映する。
    fn settle(id: u64, generation: u64, seq: u64, r: Result<(), PlayError>) {
        transition(id, |pl| {
            if pl.generation != generation
                || pl.play_seq != seq
                || pl.phase != PlaybackPhase::Loading
            {
                return None;
            }
            match r {
                Ok(()) => Some(PlaybackPhase::Playing),
                Err(e) => failure_from_play_error(e).map(PlaybackPhase::Failed),
            }
        });
    }

    /// `pagehide` と hidden な `visibilitychange` から呼ぶ。
    fn interrupt(id: u64) {
        transition(id, |pl| {
            let el = pl.audio.as_ref()?.element();
            if !should_interrupt(el.paused(), pl.phase == PlaybackPhase::Loading) {
                return None;
            }
            let _ = el.pause();
            Some(PlaybackPhase::Interrupted)
        });
    }

    fn subscribe(id: u64) -> Option<(Cb, Cb)> {
        let window = web_sys::window()?;
        let document = window.document()?;
        let on_pagehide: Cb = Closure::new(move |_| interrupt(id));
        let on_visibility: Cb = Closure::new(move |_| {
            if web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.hidden())
            {
                interrupt(id);
            }
        });
        let _ = window
            .add_event_listener_with_callback("pagehide", on_pagehide.as_ref().unchecked_ref());
        let _ = document.add_event_listener_with_callback(
            "visibilitychange",
            on_visibility.as_ref().unchecked_ref(),
        );
        Some((on_pagehide, on_visibility))
    }

    impl MediaPlayback for WebMediaPlayback {
        fn load(&self, wav: Arc<[u8]>) -> Result<u64, MediaPlaybackError> {
            if !wav_len_ok(wav.len()) {
                return Err(MediaPlaybackError::InvalidInput("media_playback wav"));
            }
            let id = self.id;
            // 前の世代を表から取り出し、借用の外で解放してから開く。
            let (old, generation) = PLAYERS
                .with(|p| {
                    let mut p = p.borrow_mut();
                    let pl = p.get_mut(&id)?;
                    pl.generation += 1;
                    pl.phase = PlaybackPhase::Idle;
                    Some((pl.audio.take(), pl.generation))
                })
                .ok_or(MediaPlaybackError::Internal("media_playback"))?;
            drop(old);
            let audio = open_audio(&wav, AudioPlacement::Detached, move |ev| {
                transition(id, |pl| {
                    if pl.generation != generation {
                        return None;
                    }
                    match ev {
                        AudioEvent::Ended => Some(PlaybackPhase::Ended),
                        AudioEvent::Error => Some(PlaybackPhase::Failed(PlaybackFailure::Decode)),
                        AudioEvent::Pause => None,
                    }
                })
            })
            .map_err(|e| match e {
                AudioOpenError::Unsupported => MediaPlaybackError::Unsupported,
                AudioOpenError::Other => MediaPlaybackError::Internal("media_playback"),
            })?;
            let stale = PLAYERS.with(|p| {
                let mut p = p.borrow_mut();
                let Some(pl) = p.get_mut(&id).filter(|pl| pl.generation == generation) else {
                    return Some(audio);
                };
                pl.audio = Some(audio);
                pl.phase = PlaybackPhase::Ready;
                if pl.listeners.is_none() {
                    pl.listeners = subscribe(id);
                }
                None
            });
            drop(stale);
            Ok(generation)
        }

        fn play(&self, generation: u64) -> Result<(), MediaPlaybackError> {
            let (el, seq) = self.with_current(generation, |pl| {
                pl.play_seq += 1;
                pl.phase = PlaybackPhase::Loading;
                (pl.audio.as_ref().map(|a| a.element().clone()), pl.play_seq)
            })?;
            let el = el.ok_or(MediaPlaybackError::Internal("media_playback"))?;
            let id = self.id;
            // 表の借用の外で、呼ばれた中で同期に呼ぶ（transient activation を保つ）。
            match play_audio(&el) {
                Ok(played) => spawn_local(async move { settle(id, generation, seq, played.await) }),
                Err(e) => settle(id, generation, seq, Err(e)),
            }
            Ok(())
        }

        fn pause(&self, generation: u64) -> Result<(), MediaPlaybackError> {
            self.with_current(generation, |pl| {
                if let Some(a) = &pl.audio {
                    let _ = a.element().pause();
                }
                pl.phase = PlaybackPhase::Paused;
            })
        }

        fn stop(&self, generation: u64) -> Result<(), MediaPlaybackError> {
            self.with_current(generation, |pl| {
                if let Some(a) = &pl.audio {
                    let _ = a.element().pause();
                    a.element().set_current_time(0.0);
                }
                pl.phase = PlaybackPhase::Ready;
            })
        }

        fn snapshot(&self) -> PlaybackSnapshot {
            PLAYERS.with(|p| {
                let p = p.borrow();
                let pl = p.get(&self.id);
                let el = pl.and_then(|pl| pl.audio.as_ref()).map(|a| a.element());
                PlaybackSnapshot {
                    generation: pl.map_or(0, |pl| pl.generation),
                    phase: pl.map_or(PlaybackPhase::Idle, |pl| pl.phase),
                    position_ms: el.and_then(|e| secs_to_ms(e.current_time())),
                    duration_ms: el.and_then(|e| secs_to_ms(e.duration())),
                }
            })
        }

        /// 購読を外す → 土台の drop（`pause()` → `src` を外す → revoke）。冪等。
        fn shutdown(&self) {
            self.release(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_error_names_map() {
        assert_eq!(
            failure_from_play_error(PlayError::Blocked),
            Some(PlaybackFailure::Blocked)
        );
        assert_eq!(failure_from_play_error(PlayError::Aborted), None);
        assert_eq!(
            failure_from_play_error(PlayError::Unsupported),
            Some(PlaybackFailure::Decode)
        );
        assert_eq!(
            failure_from_play_error(PlayError::Other),
            Some(PlaybackFailure::Internal)
        );
    }

    #[test]
    fn interrupt_truth_table() {
        assert!(should_interrupt(false, false));
        assert!(should_interrupt(true, true));
        assert!(should_interrupt(false, true));
        assert!(!should_interrupt(true, false));
    }

    #[test]
    fn wav_len_bounds() {
        assert!(!wav_len_ok(0));
        assert!(wav_len_ok(1));
        assert!(wav_len_ok(MAX_WAV_BYTES));
        assert!(!wav_len_ok(MAX_WAV_BYTES + 1));
    }
}

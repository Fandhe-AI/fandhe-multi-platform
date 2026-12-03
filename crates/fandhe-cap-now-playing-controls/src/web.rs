//! now-playing-controls の Web 実装（Media Session API。#1517 で `fandhe-web-dom` の `now_playing.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。番号と受け口は `router.rs`、登録中の handler は thread_local の `Page` が持つ。
//! `driver` の `platform_now_playing()` の wasm32 分岐（[`WebNowPlaying`]）と、wasm32 版 `sync_audio_play` が使う。
//! 画面の状態型には依存しない（§8.1）。
//!
//! - web-sys の `MediaSession`・`MediaMetadata` は `web_sys_unstable_apis` が要るため `js_sys::Reflect` で呼ぶ
//! - action handler は今の受け口へ置き、最後に publish した側の `wake` を呼ぶだけ。`document.hidden` の間に届いた操作は捨てる
//! - [`clear`] は曲名と再生状態を消すが handler は `null` にしない（既定動作が `<audio>` を直接動かすため）。外すのは [`release`]
//! - `Closure` は表から取り出したあと、借用の外で次のタスクへ延ばして drop する。例外の `message` は読まない

/// `MediaSession.playbackState` の値。
fn playback_state(playing: bool) -> &'static str {
    if playing { "playing" } else { "paused" }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebNowPlaying, clear, is_hidden, publish, release};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::rc::Rc;

    use js_sys::{Array, Function, Object, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::spawn_local;

    use super::playback_state;
    use crate::contract::{
        DEMO_TITLE, NowPlaying, NowPlayingInfo, OsMediaCommand, SharedOsCommand,
    };
    use crate::error::NowPlayingControlsError;
    use crate::router::ROUTER;

    type Handler = Closure<dyn FnMut(JsValue)>;

    struct Page {
        /// 最後に publish した側の受け口と、操作が届いたときの起こし方。
        cmds: SharedOsCommand,
        wake: Rc<dyn Fn()>,
        /// 登録中の `play`・`pause` の handler。drop で JS 側の関数が無効になるため持ち続ける。
        _handlers: (Handler, Handler),
    }

    thread_local! {
        /// wasm32 は単一スレッド。
        static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn set(o: &JsValue, key: &str, v: &JsValue) -> Result<(), JsValue> {
        Reflect::set(o, &JsValue::from_str(key), v).map(|_| ())
    }

    /// `navigator.mediaSession`。非対応では `None`（型に現れない実態を検証する、A03）。
    fn media_session() -> Option<JsValue> {
        let ms = get(&web_sys::window()?.navigator(), "mediaSession");
        ms.is_object().then_some(ms)
    }

    fn set_handler(ms: &JsValue, name: &str, f: &JsValue) -> Result<(), JsValue> {
        let m: Function = get(ms, "setActionHandler").dyn_into()?;
        m.call2(ms, &JsValue::from_str(name), f).map(|_| ())
    }

    fn clear_session(ms: &JsValue) {
        let _ = set(ms, "metadata", &JsValue::NULL);
        let _ = set(ms, "playbackState", &JsValue::from_str("none"));
    }

    /// 背景（`document.hidden`）か。背景で届いた操作は再生へつなげない（前景だけで扱う契約）。
    pub(crate) fn is_hidden() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }

    /// 最後に publish した側の画面を起こす（借用の外で呼ぶ）。
    fn wake_owner() {
        let wake = PAGE.with(|p| p.borrow().as_ref().map(|p| Rc::clone(&p.wake)));
        if let Some(wake) = wake {
            wake();
        }
    }

    fn handler(cmd: OsMediaCommand) -> Handler {
        Closure::new(move |_: JsValue| {
            if !is_hidden() && ROUTER.push(0, cmd) {
                wake_owner();
            }
        })
    }

    /// 曲名と再生状態を渡し、未登録なら `play`・`pause` の handler を登録する。操作が `cmds` に届いたら `wake` を呼ぶ。
    /// 途中の例外では表示を消して `Internal`（前の番号の表示も失う）。
    pub(crate) fn publish(
        cmds: &SharedOsCommand,
        wake: Rc<dyn Fn()>,
        playing: bool,
    ) -> Result<u64, NowPlayingControlsError> {
        let number = ROUTER.publish(cmds, || {
            let ms = media_session().ok_or(NowPlayingControlsError::Unsupported)?;
            let ctor: Function =
                Reflect::get(&js_sys::global(), &JsValue::from_str("MediaMetadata"))
                    .ok()
                    .and_then(|c| c.dyn_into().ok())
                    .ok_or(NowPlayingControlsError::Unsupported)?;
            if PAGE.with(|p| p.borrow().is_none()) {
                let play = handler(OsMediaCommand::Play);
                let pause = handler(OsMediaCommand::Pause);
                let ok = set_handler(&ms, "play", play.as_ref())
                    .and_then(|()| set_handler(&ms, "pause", pause.as_ref()));
                if ok.is_err() {
                    let _ = set_handler(&ms, "play", &JsValue::NULL);
                    let _ = set_handler(&ms, "pause", &JsValue::NULL);
                    return Err(NowPlayingControlsError::Internal);
                }
                let page = Page {
                    cmds: cmds.clone(),
                    wake: Rc::clone(&wake),
                    _handlers: (play, pause),
                };
                PAGE.with(|p| *p.borrow_mut() = Some(page));
            }
            let r = (|| -> Result<(), JsValue> {
                let init = Object::new();
                set(&init, "title", &JsValue::from_str(DEMO_TITLE))?;
                let meta = Reflect::construct(&ctor, &Array::of1(&init))?;
                set(&ms, "metadata", &meta)?;
                set(
                    &ms,
                    "playbackState",
                    &JsValue::from_str(playback_state(playing)),
                )
            })();
            r.map(|()| 0).map_err(|_| {
                clear_session(&ms);
                if ROUTER.lose(None) {
                    spawn_local(async { wake_owner() });
                }
                NowPlayingControlsError::Internal
            })
        })?;
        PAGE.with(|p| {
            if let Some(p) = p.borrow_mut().as_mut() {
                (p.cmds, p.wake) = (cmds.clone(), wake);
            }
        });
        Ok(number)
    }

    /// 曲名と再生状態を消す（handler は残す）。`Some` はその番号の表示が出ているときだけ。冪等。
    pub(crate) fn clear(only: Option<u64>) {
        ROUTER.clear(only, || {
            if PAGE.with(|p| p.borrow().is_some())
                && let Some(ms) = media_session()
            {
                clear_session(&ms);
            }
        });
    }

    /// handler を外す。`Some` は最後に publish したのがその受け口のときだけ。`Closure` は次のタスクで drop する。冪等。
    pub(crate) fn release(only: Option<&SharedOsCommand>) {
        let page = PAGE.with(|p| {
            p.borrow_mut()
                .take_if(|p| only.is_none_or(|c| c.same(&p.cmds)))
        });
        if let Some(page) = page {
            if let Some(ms) = media_session() {
                let _ = set_handler(&ms, "play", &JsValue::NULL);
                let _ = set_handler(&ms, "pause", &JsValue::NULL);
            }
            spawn_local(async move { drop(page) });
        }
    }

    /// 公開入口の実装。操作が届いたら `fandhe_runtime::request_repaint()` で次のフレームを起こす。
    pub(crate) struct WebNowPlaying;

    impl NowPlaying for WebNowPlaying {
        fn publish(
            &self,
            info: NowPlayingInfo,
            commands: &SharedOsCommand,
        ) -> Result<u64, NowPlayingControlsError> {
            let wake: Rc<dyn Fn()> = Rc::new(fandhe_runtime::request_repaint);
            publish(commands, wake, info.playing)
        }
        fn clear_if(&self, number: u64) {
            clear(Some(number));
        }
        fn clear(&self) {
            clear(None);
        }
        fn shutdown(&self) {
            clear(None);
            release(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_state_values() {
        assert_eq!(playback_state(true), "playing");
        assert_eq!(playback_state(false), "paused");
    }
}

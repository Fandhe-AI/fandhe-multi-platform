//! now-playing-controls の Web 実装（Media Session API。#1517 で `fandhe-web-dom` の `now_playing.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。`navigator.mediaSession` はページに 1 つなので、持ち主（[`Holder`]: 公開入口か
//! DOM 出力の画面の 1 マウント）を thread_local に 1 つだけ置き、最後に publish した側が持つ。`driver` の
//! `platform_now_playing()` の wasm32 分岐（[`WebNowPlaying`]、受け口は `commands()`）と、wasm32 版 `sync_audio_play`
//! （マウントごとの [`SharedOsCommand`](crate::SharedOsCommand)）が使う。画面の状態型には依存しない（§8.1）。
//!
//! - web-sys の `MediaSession`・`MediaMetadata` は `web_sys_unstable_apis` が要るため `js_sys::Reflect` で呼ぶ
//! - action handler は `push` して持ち主の `wake` を呼ぶだけ。`document.hidden` の間に届いた操作は捨てる
//! - [`clear`] は曲名と再生状態を消すが handler は `null` にしない（既定動作が `<audio>` を直接動かすため）。
//!   handler を外すのは持ち主が替わるときと [`release`]（マウントの破棄はそのマウントだけ、shutdown は持ち主の種類によらない）
//! - `Closure` は表から取り出したあと、借用の外で次のタスクへ延ばして drop する。例外の `message` は読まない

/// `MediaSession.playbackState` の値。
fn playback_state(playing: bool) -> &'static str {
    if playing { "playing" } else { "paused" }
}

/// `mediaSession` の持ち主。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    /// 公開入口（`platform_now_playing_controls()`）。
    Entry,
    /// DOM 出力の画面の 1 マウント（`Applier::mount_id`）。
    Mount(u64),
}

/// [`release`] の対象が今の持ち主に当たるか。`None` は持ち主の種類を問わない（shutdown。`mediaSession` はページに 1 つ）。
#[cfg(any(target_arch = "wasm32", test))]
fn targets(target: Option<Holder>, owner: Holder) -> bool {
    target.is_none_or(|t| t == owner)
}

/// shutdown の片付けの対象。公開入口の shutdown でも DOM のマウントが持つ表示と handler を外す。
#[cfg(any(target_arch = "wasm32", test))]
const SHUTDOWN_TARGET: Option<Holder> = None;

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebNowPlaying, clear, is_hidden, publish, release};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::rc::Rc;

    use js_sys::{Array, Function, Object, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::spawn_local;

    use super::{Holder, SHUTDOWN_TARGET, playback_state, targets};
    use crate::contract::{
        DEMO_TITLE, NowPlaying, NowPlayingInfo, OsMediaCommand, SharedOsCommand,
    };
    use crate::error::NowPlayingControlsError;

    type Handler = Closure<dyn FnMut(JsValue)>;

    struct Owner {
        holder: Holder,
        cmds: SharedOsCommand,
        /// 登録中の `play`・`pause` の handler。drop で JS 側の関数が無効になるため持ち続ける。
        _handlers: (Handler, Handler),
    }

    thread_local! {
        /// wasm32 は単一スレッド。
        static OWNER: RefCell<Option<Owner>> = const { RefCell::new(None) };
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

    fn handler(cmds: &SharedOsCommand, cmd: OsMediaCommand, wake: &Rc<dyn Fn()>) -> Handler {
        let (cmds, wake) = (cmds.clone(), Rc::clone(wake));
        Closure::new(move |_: JsValue| {
            if !is_hidden() && cmds.push(cmd) {
                wake();
            }
        })
    }

    /// 表から取り出した持ち主を片付ける。受付を止め、表示と handler を外し、`Closure` は次のタスクで drop する。
    fn teardown(o: Owner) {
        o.cmds.disarm();
        if let Some(ms) = media_session() {
            clear_session(&ms);
            let _ = set_handler(&ms, "play", &JsValue::NULL);
            let _ = set_handler(&ms, "pause", &JsValue::NULL);
        }
        spawn_local(async move { drop(o) });
    }

    /// 曲名と再生状態を渡し、未登録なら `play`・`pause` の handler を登録する（持ち主が替わるなら前の持ち主を外す）。
    /// handler は `cmds` へ push し、積めたら `wake` を呼ぶ。途中の例外では渡した分を戻して `Internal`。
    pub(crate) fn publish(
        holder: Holder,
        cmds: &SharedOsCommand,
        wake: Rc<dyn Fn()>,
        playing: bool,
    ) -> Result<(), NowPlayingControlsError> {
        let ms = media_session().ok_or(NowPlayingControlsError::Unsupported)?;
        let ctor: Function = Reflect::get(&js_sys::global(), &JsValue::from_str("MediaMetadata"))
            .ok()
            .and_then(|c| c.dyn_into().ok())
            .ok_or(NowPlayingControlsError::Unsupported)?;
        let old = OWNER.with(|o| {
            let mut o = o.borrow_mut();
            if o.as_ref().is_some_and(|e| e.holder != holder) {
                o.take()
            } else {
                None
            }
        });
        if let Some(old) = old {
            teardown(old);
        }
        let installed = OWNER.with(|o| o.borrow().is_some());
        if !installed {
            let play = handler(cmds, OsMediaCommand::Play, &wake);
            let pause = handler(cmds, OsMediaCommand::Pause, &wake);
            let ok = set_handler(&ms, "play", play.as_ref())
                .and_then(|()| set_handler(&ms, "pause", pause.as_ref()));
            if ok.is_err() {
                let _ = set_handler(&ms, "play", &JsValue::NULL);
                let _ = set_handler(&ms, "pause", &JsValue::NULL);
                return Err(NowPlayingControlsError::Internal);
            }
            let owner = Owner {
                holder,
                cmds: cmds.clone(),
                _handlers: (play, pause),
            };
            OWNER.with(|o| *o.borrow_mut() = Some(owner));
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
        r.map_err(|_| {
            clear_session(&ms);
            NowPlayingControlsError::Internal
        })
    }

    /// `holder` が持ち主なら受付を止めて曲名と再生状態を消す（handler は残す）。冪等。
    pub(crate) fn clear(holder: Holder) {
        let owned = OWNER.with(|o| {
            o.borrow()
                .as_ref()
                .filter(|e| e.holder == holder)
                .map(|e| e.cmds.clone())
        });
        if let Some(cmds) = owned {
            cmds.disarm();
            if let Some(ms) = media_session() {
                clear_session(&ms);
            }
        }
    }

    /// `target` が持ち主に当たれば（`None` は誰でも）handler まで外す（shutdown・マウントの破棄）。冪等。
    pub(crate) fn release(target: Option<Holder>) {
        let owned = OWNER.with(|o| {
            let mut o = o.borrow_mut();
            if o.as_ref().is_some_and(|e| targets(target, e.holder)) {
                o.take()
            } else {
                None
            }
        });
        if let Some(o) = owned {
            teardown(o);
        }
    }

    /// 公開入口の実装。受け口は `driver::commands()`、操作が届いたら `fandhe_runtime::request_repaint()` で次のフレームを起こす。
    pub(crate) struct WebNowPlaying;

    impl NowPlaying for WebNowPlaying {
        fn publish(&self, info: NowPlayingInfo) -> Result<(), NowPlayingControlsError> {
            let wake: Rc<dyn Fn()> = Rc::new(fandhe_runtime::request_repaint);
            publish(Holder::Entry, crate::commands(), wake, info.playing)
        }
        fn clear(&self) {
            clear(Holder::Entry);
        }
        fn shutdown(&self) {
            release(SHUTDOWN_TARGET);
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

    /// shutdown は DOM のマウントが持ち主でも外す（公開入口だけに当てると表示・handler・受け口が残る）。
    #[test]
    fn shutdown_targets_any_owner() {
        assert!(targets(SHUTDOWN_TARGET, Holder::Entry));
        assert!(targets(SHUTDOWN_TARGET, Holder::Mount(7)));
        assert!(targets(Some(Holder::Mount(7)), Holder::Mount(7)));
        assert!(!targets(Some(Holder::Mount(7)), Holder::Mount(8)));
        assert!(!targets(Some(Holder::Entry), Holder::Mount(7)));
    }
}

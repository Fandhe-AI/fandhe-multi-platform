//! MIDI 入力の Web 実装（親 #1137、Issue #1401。#1508 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。受信 1 本（[`open`] / [`begin`] / [`stop`]）を
//! 2 つの入口が使う。
//! - `WebMidiInput`: `driver::platform_midi()` の wasm32 分岐が返す [`MidiInput`] の実装。`#[fandhe::main]`
//!   （egui の canvas）のアプリが使う。購読はページに 1 本
//! - 画面側: `driver` の wasm32 版 `midi_show_effect`（DOM 出力の `mount_with_effect`）がマウントごとに 1 本持つ
//!
//! # 方式
//!
//! Web MIDI API を `js_sys::Reflect` で呼ぶ（ヘッドレス検証で `navigator.requestMIDIAccess` を偽物に差し替えても
//! 型変換で落ちない）。`requestMIDIAccess({ sysex: false })` の解決後、接続中の入力ごとに `onmidimessage` を
//! 付けてから `open()` し（登録から確定までの通知を落とさない）、全部の確定で開始を知らせる。バイト列は
//! [`MidiParser`] でノートオン / オフにする。
//!
//! - 拒否（`NotAllowedError` / `SecurityError`）= `PermissionDenied`、非対応（secure context 外・`requestMIDIAccess`
//!   無し・`NotSupportedError`）= `Unsupported`、それ以外 = `Internal`
//! - 入力 0 台は成功。`open()` に失敗した入力は `failed` に数える（0 台の成功とは別になる）
//! - `requestMIDIAccess` は中断できず許可ダイアログを含むため期限を張らない。遅れて解決した結果は受信の id の照合で
//!   捨て、誰も使っていない開いた入力は閉じる
//! - 開始の確定前に届いたノートは最大 [`MAX_SHOWN_EVENTS`] 件保留し、超えた古い分は捨てて数える
//!
//! `pagehide`・bfcache 復帰の扱いは入口ごとに違うため、受信 1 本は持たない（`WebMidiInput` は閉じてやり直し、
//! DOM 出力の画面は止めて自動で再開しない）。
//!
//! SysEx の許可は求めない。演奏内容・ポート名・`id`・例外の `message` は画面にも console にも出さない（security.md A09）。

use crate::contract::{MAX_SHOWN_EVENTS, MidiParser, NoteEvent};
use crate::error::MidiError;

/// 入力ポート 1 つの `open()` の状況。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenState {
    Pending,
    Opened,
    Failed,
}

/// 受信 1 本への通知。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) enum Notice {
    /// 全部の `open()` が確定した。`held` は確定前に保留したノート（古い順）、`dropped` は保留の上限で捨てた累計。
    Started {
        sources: usize,
        failed: usize,
        held: Vec<NoteEvent>,
        dropped: u64,
    },
    /// 抜き差しで入力数が変わった。
    Sources { sources: usize, failed: usize },
    /// 開始の確定後に届いたノート（古い順）と、保留の上限で捨てた累計。
    Notes(Vec<NoteEvent>, u64),
    /// 開始できなかった。受信は閉じている。
    Failed(MidiError),
}

/// `requestMIDIAccess` の例外の `name` → 失敗種別。`message` は使わない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn failure_from_error_name(name: &str) -> MidiError {
    match name {
        "NotAllowedError" | "SecurityError" => MidiError::PermissionDenied,
        "NotSupportedError" => MidiError::Unsupported,
        _ => MidiError::Internal,
    }
}

/// 既登録 id の入力を再登録（open 再試行）してよいか。`Failed` だけが対象で、確定待ち・成功済みは二重に付けない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn should_reattach(existing: Option<OpenState>) -> bool {
    matches!(existing, None | Some(OpenState::Failed))
}

/// 古くなった受信の `open()` の完了後、そのポートを `close()` すべきか。
/// JS の `MIDIInput` は同一インスタンスが再利用されるため、停止 → 再開始で新しい受信が同じポートを
/// 登録済みなら閉じない（閉じると新しい受信が無音のまま「受信中」になる）。誰も使っていない開いたポートだけ閉じる。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn should_close_abandoned(opened: bool, owned_by_live_session: bool) -> bool {
    opened && !owned_by_live_session
}

/// `(接続中か, open の状況)` の列から `(接続できた数, 接続できなかった数)`。未接続と確定待ちは数えない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn source_counts(ports: &[(bool, OpenState)]) -> (usize, usize) {
    let n = |s| ports.iter().filter(|(c, o)| *c && *o == s).count();
    (n(OpenState::Opened), n(OpenState::Failed))
}

/// 1 メッセージ分のバイト列から、完成したノート（古い順）を返す。CC・SysEx などは出ない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn notes_from_bytes(parser: &mut MidiParser, bytes: &[u8]) -> Vec<NoteEvent> {
    bytes.iter().filter_map(|b| parser.feed(*b)).collect()
}

/// 開始の確定前のノートを保留へ足す。上限を超えた古い分は外し、外した件数を返す。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn hold(held: &mut Vec<NoteEvent>, notes: &[NoteEvent]) -> u64 {
    held.extend_from_slice(notes);
    let over = held.len().saturating_sub(MAX_SHOWN_EVENTS);
    held.drain(..over);
    over as u64
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebMidiInput, begin, clear_held, open, stop, supported};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use super::{
        Notice, OpenState, failure_from_error_name, hold, notes_from_bytes, should_close_abandoned,
        should_reattach, source_counts,
    };
    use crate::contract::{MidiEvent, MidiInput, MidiParser, MidiSink};
    use crate::error::MidiError;

    type Cb = Closure<dyn FnMut(JsValue)>;
    /// 受信の id と通知を受ける。呼ぶ間は登録表を借用しない（呼び出し先が [`stop`] を呼んでよい）。
    pub(crate) type OnNotice = Rc<dyn Fn(u64, Notice)>;

    /// 入力ポート 1 つ。`id` は内部の重複判定にだけ使い、表示もログ出力もしない。
    struct Port {
        id: String,
        input: JsValue,
        _on_message: Cb,
        open: OpenState,
    }

    /// 受信 1 本。[`teardown`] で解除してから drop する。
    struct Session {
        on_notice: OnNotice,
        access: Option<JsValue>,
        _on_state: Option<Cb>,
        ports: Vec<Port>,
        /// 開始確定（`Started`）前か。真の間に届いたノートは `held` へ溜める。
        starting: bool,
        held: Vec<crate::contract::NoteEvent>,
        /// 保留の上限で捨てた累計。
        dropped: u64,
    }

    thread_local! {
        static SESSIONS: RefCell<HashMap<u64, Session>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn set(o: &JsValue, key: &str, v: &JsValue) {
        let _ = Reflect::set(o, &JsValue::from_str(key), v);
    }

    fn call(obj: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f: Function = get(obj, method).dyn_into()?;
        let a = Array::new();
        for v in args {
            a.push(v);
        }
        f.apply(obj, &a)
    }

    async fn call_await(obj: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let p: Promise = call(obj, method, args)?.dyn_into()?;
        JsFuture::from(p).await
    }

    fn alive(id: u64) -> bool {
        SESSIONS.with(|s| s.borrow().contains_key(&id))
    }

    /// 通知を届けて次フレームを起こす（egui の canvas はブラウザの callback だけでは描画しない）。
    fn notify(id: u64, n: Notice) {
        let Some(f) = SESSIONS.with(|s| s.borrow().get(&id).map(|x| x.on_notice.clone())) else {
            return;
        };
        f(id, n);
        fandhe_runtime::request_repaint();
    }

    /// 機能検出。secure context と `requestMIDIAccess` が揃うときだけ真。ブラウザ名では分岐しない。
    pub(crate) fn supported() -> bool {
        let Some(w) = web_sys::window() else {
            return false;
        };
        get(&w, "isSecureContext").as_bool() == Some(true)
            && get(&get(&w, "navigator"), "requestMIDIAccess").is_function()
    }

    /// 受信を 1 本登録して id を返す（まだ始めない）。
    pub(crate) fn open(on_notice: OnNotice) -> u64 {
        let id = NEXT_ID.with(|n| n.replace(n.get().wrapping_add(1)));
        let session = Session {
            on_notice,
            access: None,
            _on_state: None,
            ports: Vec::new(),
            starting: true,
            held: Vec::new(),
            dropped: 0,
        };
        SESSIONS.with(|s| s.borrow_mut().insert(id, session));
        id
    }

    /// 受信を始める。呼ぶ前に [`supported`] を確かめる。
    pub(crate) fn begin(id: u64) {
        spawn_local(run(id));
    }

    /// 受信を閉じる（冪等）。解除を済ませてから Closure を drop する（契約表 9）。
    pub(crate) fn stop(id: u64) {
        if let Some(s) = SESSIONS.with(|s| s.borrow_mut().remove(&id)) {
            teardown(s);
        }
    }

    /// 「消去」。開始確定前の保留ノートを捨て、保留の上限で捨てた累計を返す。
    pub(crate) fn clear_held(id: u64) -> Option<u64> {
        SESSIONS.with(|s| {
            s.borrow_mut().get_mut(&id).map(|x| {
                x.held.clear();
                x.dropped
            })
        })
    }

    /// `close()` の結果は無視する（閉じられない入力も、ハンドラを外せば通知は届かない）。
    fn teardown(s: Session) {
        for p in &s.ports {
            set(&p.input, "onmidimessage", &JsValue::NULL);
            let _ = call(&p.input, "close", &[]);
        }
        if let Some(access) = &s.access {
            set(access, "onstatechange", &JsValue::NULL);
        }
        drop(s);
    }

    fn counts(id: u64) -> (usize, usize) {
        SESSIONS.with(|s| {
            let s = s.borrow();
            let Some(x) = s.get(&id) else {
                return (0, 0);
            };
            let ports: Vec<_> = x
                .ports
                .iter()
                .map(|p| {
                    (
                        get(&p.input, "state").as_string().as_deref() == Some("connected"),
                        p.open,
                    )
                })
                .collect();
            source_counts(&ports)
        })
    }

    fn inputs_of(access: &JsValue) -> Vec<JsValue> {
        let Ok(it) = call(&get(access, "inputs"), "values", &[]) else {
            return Vec::new();
        };
        Array::from(&it).iter().collect()
    }

    /// 接続中の入力で、まだ登録していないものを付けて開く。`notify_sources` なら、開始の確定後に限り件数を届ける。
    async fn sync_inputs(id: u64, notify_sources: bool) {
        let Some(access) = SESSIONS.with(|s| s.borrow().get(&id).and_then(|x| x.access.clone()))
        else {
            return;
        };
        for input in inputs_of(&access) {
            if get(&input, "state").as_string().as_deref() == Some("connected") {
                attach(id, input).await;
            }
        }
        // 確定前（`starting`）の変化は届けない。確定の通知（`Started` / 復帰の `Sources`）の件数に含まれる（契約）。
        let confirmed = SESSIONS.with(|s| s.borrow().get(&id).is_some_and(|x| !x.starting));
        if notify_sources && confirmed {
            let (sources, failed) = counts(id);
            notify(id, Notice::Sources { sources, failed });
        }
    }

    /// ノート 1 件の受け口。確定前は保留し、確定後は通知する。
    fn on_message(id: u64, notes: Vec<crate::contract::NoteEvent>) {
        let dropped = SESSIONS.with(|s| {
            let mut s = s.borrow_mut();
            let x = s.get_mut(&id)?;
            if x.starting {
                x.dropped += hold(&mut x.held, &notes);
                None
            } else {
                Some(x.dropped)
            }
        });
        if let Some(dropped) = dropped {
            notify(id, Notice::Notes(notes, dropped));
        }
    }

    /// 入力 1 つにハンドラを付けてから `open()` する（登録から確定までの通知を落とさない。契約表 1）。
    async fn attach(id: u64, input: JsValue) {
        let port_id = get(&input, "id").as_string().unwrap_or_default();
        let registered = SESSIONS.with(|s| {
            let mut s = s.borrow_mut();
            let Some(x) = s.get_mut(&id) else {
                return false;
            };
            let existing = x.ports.iter().find(|p| p.id == port_id).map(|p| p.open);
            if !should_reattach(existing) {
                return false;
            }
            // open() に失敗した同 id の入力が復帰した。古い登録を外して付け直す。
            x.ports.retain(|p| p.id != port_id);
            let mut parser = MidiParser::default();
            let cb: Cb = Closure::new(move |ev: JsValue| {
                let bytes = Uint8Array::new(&get(&ev, "data")).to_vec();
                let notes = notes_from_bytes(&mut parser, &bytes);
                if notes.is_empty() {
                    return;
                }
                // 通知先が同期に停止すると、この Closure 自身が drop される。マイクロタスクへ逃がす
                // （届く順は保たれる）。逃がした先で受信が閉じていれば捨てる。
                spawn_local(async move { on_message(id, notes) });
            });
            set(&input, "onmidimessage", cb.as_ref());
            x.ports.push(Port {
                id: port_id.clone(),
                input: input.clone(),
                _on_message: cb,
                open: OpenState::Pending,
            });
            true
        });
        if !registered {
            return;
        }
        let ok = call_await(&input, "open", &[]).await.is_ok();
        if !alive(id) {
            // 待っている間に閉じられた。開いてしまったポートを残さない（契約表 3）。
            // ただし別の受信が同じ MIDIInput を登録済みなら閉じない（契約表 2）。
            let owned = SESSIONS.with(|s| {
                s.borrow()
                    .values()
                    .any(|x| x.ports.iter().any(|p| Object::is(&p.input, &input)))
            });
            if should_close_abandoned(ok, owned) {
                let _ = call(&input, "close", &[]);
            }
            return;
        }
        if !ok {
            set(&input, "onmidimessage", &JsValue::NULL);
        }
        SESSIONS.with(|s| {
            if let Some(p) = s
                .borrow_mut()
                .get_mut(&id)
                .and_then(|x| x.ports.iter_mut().find(|p| p.id == port_id))
            {
                p.open = if ok {
                    OpenState::Opened
                } else {
                    OpenState::Failed
                };
            }
        });
    }

    /// 失敗を確定する。受信を閉じてから届ける（契約表 2）。
    fn fail(id: u64, e: MidiError) {
        let Some(s) = SESSIONS.with(|s| s.borrow_mut().remove(&id)) else {
            return;
        };
        let f = s.on_notice.clone();
        teardown(s);
        f(id, Notice::Failed(e));
        fandhe_runtime::request_repaint();
    }

    async fn run(id: u64) {
        // `begin` から実行までの間（同じターンの `stop`・差し替え）に閉じられていたら許可を求めない（契約表 2）。
        if !alive(id) {
            return;
        }
        let Some(window) = web_sys::window() else {
            return fail(id, MidiError::Unsupported);
        };
        let opts = Object::new();
        set(&opts, "sysex", &JsValue::FALSE);
        let access = match call_await(
            &get(&window, "navigator"),
            "requestMIDIAccess",
            &[opts.into()],
        )
        .await
        {
            Ok(a) => a,
            Err(e) => {
                let name = get(&e, "name").as_string().unwrap_or_default();
                return fail(id, failure_from_error_name(&name));
            }
        };
        // 許可ダイアログ中に閉じられていたら何も登録しない（契約表 2）。
        if !alive(id) {
            return;
        }
        let on_state: Cb = Closure::new(move |_| spawn_local(sync_inputs(id, true)));
        set(&access, "onstatechange", on_state.as_ref());
        SESSIONS.with(|s| {
            if let Some(x) = s.borrow_mut().get_mut(&id) {
                x.access = Some(access.clone());
                x._on_state = Some(on_state);
            } else {
                set(&access, "onstatechange", &JsValue::NULL);
            }
        });
        sync_inputs(id, false).await;
        if !alive(id) {
            return;
        }
        let (sources, failed) = counts(id);
        let Some((held, dropped)) = SESSIONS.with(|s| {
            s.borrow_mut().get_mut(&id).map(|x| {
                x.starting = false;
                (std::mem::take(&mut x.held), x.dropped)
            })
        }) else {
            return;
        };
        notify(
            id,
            Notice::Started {
                sources,
                failed,
                held,
                dropped,
            },
        );
    }

    // ---- `MidiInput` の実装（`#[fandhe::main]` の Web）-----------------------------------------

    /// [`MidiInput`] の Web 実装。状態はページに 1 本の購読（thread_local）に置く（wasm32 は単一スレッド）。
    #[derive(Debug, Clone, Copy, Default)]
    pub(crate) struct WebMidiInput;

    /// 今の購読。`session` は動いている受信の id（`pagehide` で閉じた間は `None`）。
    struct Sub {
        /// 開始の番号。最初の受信の id を使い、復帰で受信を開き直しても変えない。
        number: u64,
        sink: MidiSink,
        session: Option<u64>,
        /// `Started` を届けたか。bfcache 復帰でやり直すのは確定した購読だけ。
        confirmed: bool,
    }

    thread_local! {
        static SUB: RefCell<Option<Sub>> = const { RefCell::new(None) };
        /// window の `pagehide` / `pageshow`。ページ寿命と同じだけ持つ（1 度だけ付ける）。
        static PAGE: RefCell<Option<(Cb, Cb)>> = const { RefCell::new(None) };
    }

    impl MidiInput for WebMidiInput {
        fn start(&self, sink: MidiSink) -> Result<u64, MidiError> {
            if !supported() {
                return Err(MidiError::Unsupported);
            }
            if !ensure_page_listeners() {
                return Err(MidiError::Internal);
            }
            let session = open_for_sub(false);
            // 古い sink は最後に破棄する（破棄の中の `start` が後の購読になる）。
            let old = SUB.with(|s| {
                s.borrow_mut().replace(Sub {
                    number: session,
                    sink,
                    session: Some(session),
                    confirmed: false,
                })
            });
            if let Some(id) = old.as_ref().and_then(|x| x.session) {
                stop(id);
            }
            begin(session);
            Ok(session)
        }

        fn stop_if(&self, number: u64) {
            if SUB.with(|s| s.borrow().as_ref().is_some_and(|x| x.number == number)) {
                close_sub();
            }
        }

        fn stop(&self) {
            close_sub();
        }
    }

    /// 購読を外して受信を閉じる（冪等）。
    fn close_sub() {
        if let Some(Sub {
            session: Some(id), ..
        }) = SUB.with(|s| s.borrow_mut().take())
        {
            stop(id);
        }
    }

    /// `session` が今の購読の受信なら sink を返す。
    fn sink_of(session: u64) -> Option<MidiSink> {
        SUB.with(|s| {
            s.borrow()
                .as_ref()
                .filter(|x| x.session == Some(session))
                .map(|x| x.sink.clone())
        })
    }

    /// 今の購読へ 1 件届ける。sink が `false`（受け手が居ない）なら購読を閉じる。
    fn deliver(session: u64, ev: MidiEvent) {
        let Some(sink) = sink_of(session) else {
            return;
        };
        if !sink(ev) && sink_of(session).is_some() {
            close_sub();
        }
    }

    /// 購読用の受信を開く。`resume` は bfcache 復帰のやり直しで、確定を `Started` ではなく `Sources` で届ける。
    fn open_for_sub(resume: bool) -> u64 {
        open(Rc::new(move |session, n| match n {
            Notice::Started {
                sources,
                failed,
                held,
                ..
            } => {
                SUB.with(|s| {
                    if let Some(x) = s
                        .borrow_mut()
                        .as_mut()
                        .filter(|x| x.session == Some(session))
                    {
                        x.confirmed = true;
                    }
                });
                deliver(
                    session,
                    if resume {
                        MidiEvent::Sources { sources, failed }
                    } else {
                        MidiEvent::Started { sources, failed }
                    },
                );
                // 届けた先が止めていたら保留分は届けない（deliver が購読を照合する）。
                if !held.is_empty() {
                    deliver(session, MidiEvent::Notes(held));
                }
            }
            Notice::Sources { sources, failed } => {
                deliver(session, MidiEvent::Sources { sources, failed })
            }
            Notice::Notes(notes, _) => deliver(session, MidiEvent::Notes(notes)),
            Notice::Failed(e) => {
                let Some(sink) = sink_of(session) else {
                    return;
                };
                // 受信は閉じている。購読を外してから届ける。
                SUB.with(|s| s.borrow_mut().take());
                sink(MidiEvent::Failed(e));
            }
        }))
    }

    /// `pagehide`: 受信を閉じる。確定前（許可待ちを含む）なら許可済みとして再開せず失敗を 1 回届けて購読を外す。
    fn on_pagehide() {
        let (session, confirmed) = match SUB.with(|s| {
            s.borrow_mut()
                .as_mut()
                .map(|x| (x.session.take(), x.confirmed))
        }) {
            Some((Some(id), c)) => (id, c),
            _ => return,
        };
        stop(session);
        if confirmed {
            return;
        }
        if let Some(sub) = SUB.with(|s| s.borrow_mut().take()) {
            (sub.sink)(MidiEvent::Failed(MidiError::Internal));
            fandhe_runtime::request_repaint();
        }
    }

    /// `pageshow`（bfcache 復帰）: 確定していた購読の受信をやり直す。
    fn on_pageshow() {
        let waiting = SUB.with(|s| {
            s.borrow()
                .as_ref()
                .is_some_and(|x| x.session.is_none() && x.confirmed)
        });
        if !waiting {
            return;
        }
        let session = open_for_sub(true);
        SUB.with(|s| {
            if let Some(x) = s.borrow_mut().as_mut() {
                x.session = Some(session);
            }
        });
        begin(session);
    }

    fn ensure_page_listeners() -> bool {
        if PAGE.with(|p| p.borrow().is_some()) {
            return true;
        }
        let Some(w) = web_sys::window() else {
            return false;
        };
        let hide: Cb = Closure::new(|_| on_pagehide());
        let show: Cb = Closure::new(|ev: JsValue| {
            if get(&ev, "persisted").as_bool() == Some(true) {
                on_pageshow();
            }
        });
        let added = call(
            &w,
            "addEventListener",
            &[JsValue::from_str("pagehide"), hide.as_ref().clone()],
        )
        .and_then(|_| {
            call(
                &w,
                "addEventListener",
                &[JsValue::from_str("pageshow"), show.as_ref().clone()],
            )
        });
        if added.is_err() {
            let _ = call(
                &w,
                "removeEventListener",
                &[JsValue::from_str("pagehide"), hide.as_ref().clone()],
            );
            return false;
        }
        PAGE.with(|p| *p.borrow_mut() = Some((hide, show)));
        true
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use OpenState::*;

    #[test]
    fn only_failed_or_new_ports_reattach() {
        assert!(should_reattach(None));
        assert!(should_reattach(Some(Failed)));
        assert!(!should_reattach(Some(Pending)));
        assert!(!should_reattach(Some(Opened)));
    }

    #[test]
    fn stale_open_closes_only_unowned_opened_port() {
        assert!(should_close_abandoned(true, false));
        assert!(!should_close_abandoned(true, true));
        assert!(!should_close_abandoned(false, false));
    }

    #[test]
    fn error_name_maps_to_failure() {
        assert_eq!(
            failure_from_error_name("NotAllowedError"),
            MidiError::PermissionDenied
        );
        assert_eq!(
            failure_from_error_name("SecurityError"),
            MidiError::PermissionDenied
        );
        assert_eq!(
            failure_from_error_name("NotSupportedError"),
            MidiError::Unsupported
        );
        assert_eq!(
            failure_from_error_name("InvalidStateError"),
            MidiError::Internal
        );
    }

    #[test]
    fn counts_skip_disconnected_and_pending() {
        assert_eq!(source_counts(&[]), (0, 0));
        assert_eq!(
            source_counts(&[
                (true, Opened),
                (false, Opened),
                (true, Pending),
                (true, Failed)
            ]),
            (1, 1)
        );
        // 全部失敗しても 0 台の成功とは区別できる（失敗数が立つ）。
        assert_eq!(source_counts(&[(true, Failed), (true, Failed)]), (0, 2));
    }

    #[test]
    fn notes_keep_only_note_messages() {
        let mut p = MidiParser::default();
        let mut notes = Vec::new();
        for msg in [
            &[0x90u8, 60, 100][..],
            &[0x90, 62, 0],         // ベロシティ 0 のオン = オフ
            &[0xB0, 7, 100],        // CC
            &[0xF0, 1, 2, 3, 0xF7], // SysEx
        ] {
            notes.extend(notes_from_bytes(&mut p, msg));
        }
        assert_eq!(notes.len(), 2);
        assert!(notes[0].on && notes[0].note == 60 && notes[0].channel == 1);
        assert!(!notes[1].on && notes[1].note == 62);
    }

    #[test]
    fn hold_keeps_newest_and_counts_overflow() {
        let n = NoteEvent::from_wire(0x9, 0, 60, 100).unwrap();
        let mut held = Vec::new();
        assert_eq!(hold(&mut held, &vec![n; MAX_SHOWN_EVENTS - 1]), 0);
        let m = NoteEvent::from_wire(0x9, 0, 61, 100).unwrap();
        assert_eq!(hold(&mut held, &[m, m, m]), 2);
        assert_eq!(held.len(), MAX_SHOWN_EVENTS);
        assert_eq!(held.last().map(|e| e.note), Some(61));
    }
}

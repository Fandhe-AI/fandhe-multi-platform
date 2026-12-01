//! Phase 11 の拡充ループ（親 #1137）型サンプル「MIDI 入力」（Issue #1398）の effect ドライバ。
//! `fandhe_core::screens::midi_show`（端末依存ゼロ）の要求を `take_command` で観測し、
//! `crate::contract::MidiInput` の購読を始め / 止め、届いた通知を `CompletionSender` 経由で
//! 注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`app::EffectFn` 参照）。
//! 契約の SSOT は `fandhe_cap_midi`。
//!
//! # OS 別実装の差し込み口
//!
//! `os_midi` の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS / iOS: `apple_midi`（iOS 14 以上。未満は失敗コードを返す）、
//! Android: `android_midi`（#1400。再生成時は `reset_pending_tracking` を`android_main` が回す登録表（`fandhe_runtime::teardown`）が呼ぶ）、Windows: `windows_midi`（#1402））。それ以外は
//! `UnsupportedMidiInput` 固定で、ダミーの成功実装へは倒さない。Web（#1508 で `fandhe-web-dom` から移した）は
//! `os_midi` の wasm32 分岐が `web.rs` の実装を返し、DOM 出力の画面用に同名の wasm32 版 `midi_show_effect`
//! （`fandhe_platform_web::Applier` を受け取る）を持つ。下の期限（`Instant`）は wasm32 では外す（Web は期限を張らない）。
//!
//! # 並行性
//!
//! 実装は購読を 1 つだけ持つ（プロセスに 1 つの `MidiInput`）。ドライバは世代つきの sink を作って
//! 渡し、通知は sink → `CompletionSender` の 1 経路だけで画面へ届く。未適用の通知が
//! [`MAX_PENDING_BATCHES`] に達したら、追加のノートは送らず数えて捨てる（`dropped`、画面に出す）。
//! 開始の期限は単調時計（`Instant`）で測り、`Starting` の間だけ `request_repaint_after` で判定を
//! 予約する。期限切れ後は `stop()` を呼んで遅れて確定した購読を残さない。

use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedMidiInput;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{MAX_PENDING_BATCHES, MidiEvent, START_DEADLINE};
use crate::contract::{MidiInput, MidiSink, NoteEvent};
use crate::error::MidiError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::midi_show::{
    MidiCommand, MidiPhase, MidiShowState, MidiUpdate, apply_update, expire_start,
    mark_command_taken, take_command,
};
use fandhe_core::screens::midi_show::{MidiFailure, MidiNoteRow};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// プロセスに 1 つだけ持つ実装（`stop` が `start` と同じ実体に届くようにする）。
pub fn platform_midi() -> &'static Arc<dyn MidiInput> {
    register_teardown();
    static INPUT: OnceLock<Arc<dyn MidiInput>> = OnceLock::new();
    INPUT.get_or_init(|| tracked().clone())
}

/// 公開入口（[`platform_midi`]）と画面のドライバが共有する、購読の世代つきの実装（#1741）。
fn tracked() -> &'static Arc<Tracked> {
    register_teardown();
    static TRACKED: OnceLock<Arc<Tracked>> = OnceLock::new();
    TRACKED.get_or_init(|| Arc::new(Tracked::new(os_midi())))
}

/// 購読を始めるたびに世代を進める包み。実装は購読を 1 つしか持たず、公開入口の `start` も画面の購読を
/// 置き換えるため、画面の破棄は「今の購読が画面の始めた世代か」を比べて、公開入口の購読を止めない
/// （`docs/architecture/capability-crate-contract.md` 3.5 節）。picture-in-picture・media-playback の世代の比べ方と揃える。
struct Tracked {
    os: Arc<dyn MidiInput>,
    /// 最後に `start` を呼んだ世代。錠は採番と比べるときだけ握り、実装の `start`・`stop` と利用者の
    /// sink は錠の外で呼ぶ（macOS・iOS は `start` の中で同期に `Started` を送り、その sink が始め直せる）。
    generation: Mutex<u64>,
}

impl Tracked {
    fn new(os: Arc<dyn MidiInput>) -> Self {
        Self {
            os,
            generation: Mutex::new(0),
        }
    }

    /// 世代を採番してから購読を始め、始めた世代を返す。sink の中で始め直した購読は後の世代を取り、
    /// 実装の購読も後から置き換えるので、最新の世代と実装の購読は一致する。
    // 別スレッドから同時に start・stop すると世代と実装の購読の順は揃わない（実装の
    // start・stop も互いを直列にしない）。要るなら実装側で start・stop を直列にする。
    fn start_tracked(&self, sink: MidiSink) -> (u64, Result<(), MidiError>) {
        let g = {
            let mut g = self.generation.lock().unwrap_or_else(|e| e.into_inner());
            *g += 1;
            *g
        };
        (g, self.os.start(sink))
    }

    /// 今の購読が世代 `generation` のものなら止める。後から誰かが始め直していれば止めない。
    #[cfg(not(target_arch = "wasm32"))]
    fn stop_if_current(&self, generation: u64) {
        let current = *self.generation.lock().unwrap_or_else(|e| e.into_inner()) == generation;
        if current {
            self.os.stop();
        }
    }
}

impl MidiInput for Tracked {
    fn start(&self, sink: MidiSink) -> Result<(), MidiError> {
        self.start_tracked(sink).1
    }
    fn stop(&self) {
        self.os.stop();
    }
}

/// OS 別の実装を選ぶ（cfg 分岐が全対象 OS の最終形）。
fn os_midi() -> Arc<dyn MidiInput> {
    {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            crate::apple::implementation()
        }
        #[cfg(target_os = "windows")]
        {
            crate::windows::implementation()
        }
        #[cfg(target_os = "android")]
        {
            crate::android::implementation()
        }
        #[cfg(target_arch = "wasm32")]
        {
            Arc::new(crate::web::WebMidiInput)
        }
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_arch = "wasm32"
        )))]
        {
            Arc::new(UnsupportedMidiInput)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// ドライバの可変状態。テストが並列で干渉しないよう static から切り出して引数で渡す。
#[derive(Default)]
struct Session {
    inner: Mutex<SessionInner>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct SessionInner {
    /// 開始待ちの世代・開始時刻（期限判定用）・開始完了と期限切れの排他確定フラグ。
    starting: Option<(u64, Instant, Arc<AtomicU8>)>,
    /// 処理済みの要求世代（`mark_command_taken` の反映前に二重処理しない）。
    handled: u64,
    /// 現在の sink の世代と取りこぼしカウンタ（「消去」の基準を同じカウンタから読む）。
    dropped: Option<(u64, Arc<AtomicU64>)>,
    /// 基準を返し済みの `clear_epoch`。
    cleared_epoch: u64,
    /// 画面の「受信開始」で始めた購読の世代（[`Tracked`]）。画面が止めたら `None`。
    /// 画面の破棄はこの世代が今の購読のときだけ止める（#1741）。
    started: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
/// 開始の結果が未確定。
const SETTLE_PENDING: u8 = 0;
#[cfg(not(target_arch = "wasm32"))]
/// `Started` が先に確定した（以後、期限切れにしない）。
const SETTLE_STARTED: u8 = 1;
#[cfg(not(target_arch = "wasm32"))]
/// 期限切れが先に確定した（以後、遅れて届いた `Started` を捨てる）。
const SETTLE_EXPIRED: u8 = 2;

#[cfg(not(target_arch = "wasm32"))]
static SESSION: OnceLock<Session> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    /// 画面状態（generation 0 から再開）と食い違う記録を捨てる。作り直し前の `handled` が
    /// 作り直し後の同じ世代の「受信開始」を処理済みとして飲み込むのを防ぐ。poison は無視して進める。
    fn reset(&self) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = SessionInner::default();
    }
}

/// 記録を捨て、画面が始めた購読が今も実装の購読なら止める（[`release_screen`] の本体）。
/// 公開入口が始め直した購読（世代が違う）は止めない。非同期の失敗の後も世代は残るが、その後に
/// 公開入口が始めていれば世代が違い、始めていなければ止める購読が無いので害は無い。
#[cfg(not(target_arch = "wasm32"))]
fn release_screen_session(session: &Session, input: &Tracked) {
    let inner = std::mem::take(&mut *session.inner.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(g) = inner.started {
        input.stop_if_current(g);
    }
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）で、ドライバの記録を捨て、画面が始めた購読だけを止める。
/// 開き直した画面は世代 0 から始まるため、記録を残すと最初の「受信開始」が処理済みとして捨てられる。
/// 公開入口の購読は止めない（範囲は `docs/architecture/capability-crate-contract.md` 3.5 節）。
/// Web の DOM 出力の画面はマウントの破棄（`on_mount_release`）が片付けるため、ここでは何もしない。
fn release_screen() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = SESSION.get() {
        release_screen_session(s, tracked());
    }
}

/// Activity 再生成時（`android_main` の再実行）に、保留中の開始とドライバの記録を破棄する
/// （Issue #1400）。画面状態 `MidiShowState` は再生成で `default()` に戻るため、ドライバ側の
/// 処理済み世代と購読（Rust 側 epoch・sink）も揃えて捨てる。Java 側は旧インスタンスの
/// `onDestroy` が close 済みで、epoch が進むため旧通知は新しい購読に混ざらない。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn reset_pending_tracking() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = SESSION.get() {
        s.reset();
    }
    platform_midi().stop();
}

fn to_failure(e: &MidiError) -> MidiFailure {
    match e {
        MidiError::Unsupported => MidiFailure::Unsupported,
        MidiError::PermissionDenied => MidiFailure::PermissionDenied,
        // OS の生コードは画面へ出さない（security.md A09）。
        _ => MidiFailure::Failed("MIDI の開始".to_string()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn send_update(sender: &CompletionSender<MidiShowState>, generation: u64, update: MidiUpdate) {
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut MidiShowState| {
        apply_update(s, generation, update);
    }));
}

#[cfg(not(target_arch = "wasm32"))]
/// 世代つきの sink を作る。`Notes` だけ保留数と上限を管理し、他の通知は捨てない。
fn make_sink(
    sender: CompletionSender<MidiShowState>,
    generation: u64,
    settle: Arc<AtomicU8>,
    started: Instant,
    deadline: Duration,
    dropped: Arc<AtomicU64>,
) -> MidiSink {
    let pending = Arc::new(AtomicUsize::new(0));
    Arc::new(move |ev: MidiEvent| -> bool {
        match ev {
            MidiEvent::Notes(notes) => {
                if notes.is_empty() {
                    return true;
                }
                if pending.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING_BATCHES {
                    pending.fetch_sub(1, Ordering::SeqCst);
                    dropped.fetch_add(notes.len() as u64, Ordering::SeqCst);
                    return true;
                }
                let rows: Vec<MidiNoteRow> = notes.iter().map(to_row).collect();
                let (p, d) = (pending.clone(), dropped.clone());
                let sent = sender.send(Box::new(move |s: &mut MidiShowState| {
                    p.fetch_sub(1, Ordering::SeqCst);
                    apply_update(
                        s,
                        generation,
                        MidiUpdate::Notes(rows, d.load(Ordering::SeqCst)),
                    );
                }));
                if sent.is_err() {
                    pending.fetch_sub(1, Ordering::SeqCst);
                    return false;
                }
                true
            }
            MidiEvent::Started { sources, failed } => {
                // 期限切れが先に確定していたら、購読は停止済みなので Listening にしない。
                // 期限（単調時計）を過ぎてから届いた Started は成功にせず PENDING のまま残し、
                // 次の drive の期限切れ処理に確定させる。
                if started.elapsed() < deadline
                    && settle
                        .compare_exchange(
                            SETTLE_PENDING,
                            SETTLE_STARTED,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        )
                        .is_ok()
                {
                    send_update(&sender, generation, MidiUpdate::Started(sources, failed));
                }
                true
            }
            MidiEvent::Sources { sources, failed } => {
                send_update(&sender, generation, MidiUpdate::Sources(sources, failed));
                true
            }
            MidiEvent::Failed(e) => {
                send_update(&sender, generation, MidiUpdate::Failed(to_failure(&e)));
                true
            }
        }
    })
}

fn to_row(n: &NoteEvent) -> MidiNoteRow {
    MidiNoteRow {
        on: n.on,
        channel: n.channel,
        note: n.note,
        velocity: n.velocity,
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 1 フレームぶんの処理。要求の発送、開始の期限判定を行う。
fn drive(
    state: &MidiShowState,
    sender: &CompletionSender<MidiShowState>,
    input: &Tracked,
    session: &Session,
    deadline: Duration,
) {
    let Ok(mut inner) = session.inner.lock() else {
        return;
    };
    if let Some((command, generation)) = take_command(state)
        && inner.handled != generation
    {
        inner.handled = generation;
        let _ = sender.send(Box::new(move |s: &mut MidiShowState| {
            mark_command_taken(s, generation)
        }));
        match command {
            MidiCommand::Start => {
                let settle = Arc::new(AtomicU8::new(SETTLE_PENDING));
                let now = Instant::now();
                inner.starting = Some((generation, now, settle.clone()));
                let dropped = Arc::new(AtomicU64::new(0));
                inner.dropped = Some((generation, dropped.clone()));
                let sink = make_sink(sender.clone(), generation, settle, now, deadline, dropped);
                let (started, result) = input.start_tracked(sink);
                inner.started = Some(started);
                if let Err(e) = result {
                    inner.starting = None;
                    inner.started = None;
                    send_update(sender, generation, MidiUpdate::Failed(to_failure(&e)));
                }
            }
            MidiCommand::Stop => {
                inner.starting = None;
                inner.started = None;
                input.stop();
            }
        }
    }

    // 方式: 消去をドライバの集計と順序付ける。「消去」を見た時点の最新カウンタを基準として
    // 完了通知で返す（通知は届いた順に適用され、カウンタは単調増加）。画面側が最後に適用した値を
    // 基準にすると、受信スレッドで先に増えた超過分を消去後に再表示してしまう。
    // 通知に集計世代を持たせる案より、カウンタを触る場所が drive の 1 か所で済む。
    // 取りこぼしの読み取りと drive の間（同一フレーム内）の増分は消去前として扱う。
    if state.clear_epoch != inner.cleared_epoch {
        inner.cleared_epoch = state.clear_epoch;
        if let Some((g, d)) = inner.dropped.clone()
            && g == state.generation
        {
            send_update(sender, g, MidiUpdate::DroppedBase(d.load(Ordering::SeqCst)));
        }
    }

    let Some((generation, started, settle)) = inner.starting.clone() else {
        return;
    };
    if state.phase != MidiPhase::Starting || state.generation != generation {
        // 確定済み、または停止・差し替え済み。
        inner.starting = None;
        return;
    }
    let elapsed = started.elapsed();
    if elapsed >= deadline {
        inner.starting = None;
        // Started と排他で確定する。Started が先ならそれが勝ち（購読は生きていて画面も追従する）。
        if settle
            .compare_exchange(
                SETTLE_PENDING,
                SETTLE_EXPIRED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            let _ = sender.send(Box::new(move |s: &mut MidiShowState| {
                expire_start(s, generation)
            }));
            // 遅れて確定した購読を残さない。
            inner.started = None;
            input.stop();
        }
    } else {
        sender.request_repaint_after(deadline - elapsed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `midi_show` 画面用に配線される effect ドライバ。
pub fn midi_show_effect(state: &MidiShowState, sender: &CompletionSender<MidiShowState>) {
    register_teardown();
    drive(
        state,
        sender,
        tracked(),
        SESSION.get_or_init(Session::default),
        START_DEADLINE,
    );
}

/// DOM 出力の画面の `p`（状態・失敗・まとめ・受信したノートの 4 行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::midi_show::MidiShowState) -> Vec<String> {
    use fandhe_core::screens::midi_show::{error_text, events_text, status_text, summary_text};
    vec![
        status_text(s),
        error_text(s),
        summary_text(s),
        events_text(s),
    ]
}

/// `update` を当て、画面に出るボタンの並びが変わらなければ `true`（文だけを書き換えてよい、#844）。
/// 開始の確定・失敗ではボタンが入れ替わり、最初のノートで「消去」が出る。そのときは全再構築する。
#[cfg(any(target_arch = "wasm32", test))]
fn keeps_buttons(
    s: &mut fandhe_core::screens::midi_show::MidiShowState,
    update: impl FnOnce(&mut fandhe_core::screens::midi_show::MidiShowState),
) -> bool {
    use fandhe_core::Node;
    use fandhe_core::screens::midi_show::{MidiShowState, current_screen};
    fn labels(s: &MidiShowState) -> Vec<String> {
        let mut v = Vec::new();
        current_screen(s).visit_expanded(s, |n| {
            if let Node::Button { label, .. } = n {
                v.push(label.clone());
            }
        });
        v
    }
    let before = labels(s);
    update(s);
    labels(s) == before
}

// ---- Web の DOM 出力の画面（wasm32）---------------------------------------------------------

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面。マウントごとに [`crate::web`] の受信を 1 本持ち、
/// 停止・世代違い・`pagehide`・マウント破棄で閉じる。`pagehide` は利用者の停止と同じ扱いで、自動で再開しない。
///
/// 「消去」では開始確定前の保留ノートも捨て、保留の上限で捨てた累計を `DroppedBase` で返す。
/// ponytail: ノート 1 件ごとに `p` を書き換える。バーストで重ければ `requestAnimationFrame` でまとめる。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_core::screens::midi_show::{
        MidiCommand, MidiFailure, MidiPhase, MidiShowState, MidiUpdate, apply_update,
        mark_command_taken, stop, take_command,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use wasm_bindgen::prelude::*;

    use super::{keeps_buttons, paragraphs, to_failure, to_row};
    use crate::web::{self, Notice};

    type State = MidiShowState;

    #[derive(Default)]
    struct Entry {
        /// 発送済みの要求の世代（同じ要求を二重に始めない）。
        dispatched: Option<u64>,
        /// 最後に見た `clear_epoch`。
        epoch: Option<u64>,
        /// 動作中の受信（世代と受信の id）。
        session: Option<(u64, u64)>,
        /// pagehide はマウントが持つ（実行中の closure 自身を drop させないため）。
        pagehide: Option<Closure<dyn FnMut(web_sys::Event)>>,
    }

    thread_local! {
        /// マウントごとの状態（wasm32 は単一スレッド）。
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    fn with<R>(id: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|m| m.borrow_mut().get_mut(&id).map(f))
    }

    /// 受信を外して閉じる（冪等）。
    fn close(id: u64) {
        if let Some((_, session)) = with(id, |e| e.session.take()).flatten() {
            web::stop(session);
        }
    }

    /// 受信からの通知。マウントが生きていて、世代と受信の id が今のものと一致するときだけ当てる。
    fn on_notice(applier: &Applier<State>, id: u64, generation: u64, session: u64, n: Notice) {
        if !is_live(id) || with(id, |e| e.session) != Some(Some((generation, session))) {
            return;
        }
        match n {
            Notice::Started {
                sources,
                failed,
                held,
                dropped,
            } => {
                let rows: Vec<_> = held.iter().map(to_row).collect();
                applier.apply(move |s| {
                    apply_update(s, generation, MidiUpdate::Started(sources, failed));
                    if !rows.is_empty() {
                        apply_update(s, generation, MidiUpdate::Notes(rows, dropped));
                    }
                });
            }
            Notice::Sources { sources, failed } => {
                in_place(applier, MidiUpdate::Sources(sources, failed), generation);
            }
            Notice::Notes(notes, dropped) => {
                let rows: Vec<_> = notes.iter().map(to_row).collect();
                in_place(applier, MidiUpdate::Notes(rows, dropped), generation);
            }
            Notice::Failed(e) => {
                // 受信は閉じている。記録を外してから結果を届ける（契約表 2）。
                with(id, |x| x.session = None);
                let f = to_failure(&e);
                applier.apply(move |s| apply_update(s, generation, MidiUpdate::Failed(f)));
            }
        }
    }

    /// 受信中の値の反映。全再構築すると「停止」「消去」の click が成立しないため、ボタンの並びが変わらなければ
    /// 文だけを書き換える（#844）。受信中の値は effect の照合（フェーズ・世代・`clear_epoch`）を変えない。
    fn in_place(applier: &Applier<State>, update: MidiUpdate, generation: u64) {
        let keep = Rc::new(std::cell::Cell::new(false));
        let set = Rc::clone(&keep);
        applier.apply_in_place(
            move |s| set.set(keeps_buttons(s, |s| apply_update(s, generation, update))),
            move |root, s| {
                keep.get() && fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
            },
        );
    }

    /// window の pagehide を 1 マウントにつき 1 度だけ付ける。付けられなければ `false`。
    fn ensure_pagehide(applier: &Applier<State>, id: u64) -> bool {
        if with(id, |e| e.pagehide.is_some()) == Some(true) {
            return true;
        }
        let Some(w) = web_sys::window() else {
            return false;
        };
        let applier = applier.clone();
        let c = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            // 利用者の停止と同じ扱い（許可待ちも取り消す）。bfcache から戻ったら押し直す（契約表 1）。
            if with(id, |e| e.session.is_some()) == Some(true) {
                close(id);
                applier.apply(stop);
            }
        });
        if w.add_event_listener_with_callback("pagehide", c.as_ref().unchecked_ref())
            .is_err()
        {
            return false;
        }
        with(id, |e| e.pagehide = Some(c));
        true
    }

    fn start(applier: &Applier<State>, id: u64, generation: u64) {
        close(id);
        if !web::supported() {
            // 非対応は同期区間で確定する（effect 実行中の apply は退避される）。
            return applier.apply(move |s| {
                apply_update(s, generation, MidiUpdate::Failed(MidiFailure::Unsupported))
            });
        }
        if !ensure_pagehide(applier, id) {
            let f = to_failure(&crate::MidiError::Internal);
            return applier.apply(move |s| apply_update(s, generation, MidiUpdate::Failed(f)));
        }
        let session = {
            let applier = applier.clone();
            web::open(Rc::new(move |session, n| {
                on_notice(&applier, id, generation, session, n)
            }))
        };
        // 記録してから始める（届く通知を照合できるように）。
        with(id, |e| e.session = Some((generation, session)));
        web::begin(session);
    }

    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("midi", release_mount);
        let id = applier.mount_id();
        ENTRIES.with(|m| {
            m.borrow_mut().entry(id).or_default();
        });
        let active = matches!(
            state.phase,
            MidiPhase::Starting | MidiPhase::Listening { .. }
        );

        // 0. 「消去」。開始確定前の保留ノートも捨て、取りこぼし累計を基準として画面へ返す。
        let epoch_changed = with(id, |e| e.epoch.replace(state.clear_epoch))
            .flatten()
            .is_some_and(|p| p != state.clear_epoch);
        if epoch_changed
            && let Some(Some((g, session))) = with(id, |e| e.session)
            && g == state.generation
            && let Some(raw) = web::clear_held(session)
        {
            applier.apply(move |s| apply_update(s, g, MidiUpdate::DroppedBase(raw)));
        }

        // 1. 照合。停止・失敗・古い世代を 1 か所で吸収する。
        if with(id, |e| e.session)
            .flatten()
            .is_some_and(|(g, _)| !active || g != state.generation)
        {
            close(id);
        }

        // 2. 発送。Stop は照合で片付く。
        let Some((command, generation)) = take_command(state) else {
            return;
        };
        if with(id, |e| e.dispatched.replace(generation)).flatten() == Some(generation) {
            return;
        }
        applier.apply(move |s| mark_command_taken(s, generation));
        if command == MidiCommand::Start {
            start(applier, id, generation);
        }
    }

    /// マウント破棄時に受信・pagehide を外す。
    fn release_mount(mount_id: u64) {
        let Some(entry) = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id)) else {
            return;
        };
        if let Some((_, session)) = entry.session {
            web::stop(session);
        }
        if let (Some(c), Some(w)) = (entry.pagehide, web_sys::window()) {
            let _ = w.remove_event_listener_with_callback("pagehide", c.as_ref().unchecked_ref());
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect（`demo.rs` が渡す）。
#[cfg(target_arch = "wasm32")]
pub fn midi_show_effect(
    state: &fandhe_core::screens::midi_show::MidiShowState,
    applier: &fandhe_platform_web::Applier<fandhe_core::screens::midi_show::MidiShowState>,
) {
    register_teardown();
    web_screen::effect(state, applier);
}

/// アプリ終了時に購読を外す（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。
pub fn shutdown() {
    platform_midi().stop();
}

/// 終了処理・画面の破棄・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("midi")
        .on_exit(crate::shutdown)
        .on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    /// 受信中のノートの反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、
    /// #844）。最初のノートで「消去」が出るときは文だけにしない。
    #[test]
    fn notes_patch_matches_full_render() {
        use super::{keeps_buttons, paragraphs};
        use fandhe_core::render_headless;
        use fandhe_core::screens::midi_show::{
            MidiNoteRow, MidiShowState, MidiUpdate, apply_update, current_screen, start,
        };
        let row = |note| MidiNoteRow {
            on: true,
            channel: 1,
            note,
            velocity: 64,
        };
        let mut before = MidiShowState::default();
        start(&mut before);
        let g = before.generation;
        apply_update(&mut before, g, MidiUpdate::Started(1, 0));
        let mut first = before.clone();
        assert!(!keeps_buttons(&mut first, |s| {
            apply_update(s, g, MidiUpdate::Notes(vec![row(60)], 0))
        }));
        let before = first;
        let mut after = before.clone();
        assert!(keeps_buttons(&mut after, |s| {
            apply_update(s, g, MidiUpdate::Notes(vec![row(62)], 0))
        }));
        let texts = paragraphs(&after);
        assert_ne!(texts, paragraphs(&before));
        // `p` は文書順に書き換わり、ボタンの行は反映の前のまま残る。
        let mut rest = texts.iter().cloned();
        let patched: Vec<String> = render_headless(&current_screen(&before), &before)
            .into_iter()
            .enumerate()
            .map(|(i, l)| {
                if i == 0 || l.starts_with('(') {
                    l
                } else {
                    rest.next().unwrap_or_default()
                }
            })
            .collect();
        assert_eq!(rest.next(), None);
        assert_eq!(render_headless(&current_screen(&after), &after), patched);
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use super::*;
    use fandhe_core::screens::midi_show::{START_TIMEOUT, start, stop};
    use std::sync::mpsc;

    struct Fake {
        error: Mutex<Option<MidiError>>,
        auto_started: Option<usize>,
        sink: Mutex<Option<MidiSink>>,
        stops: AtomicUsize,
    }

    impl Fake {
        fn new(error: Option<MidiError>, auto_started: Option<usize>) -> Arc<Self> {
            Arc::new(Self {
                error: Mutex::new(error),
                auto_started,
                sink: Mutex::new(None),
                stops: AtomicUsize::new(0),
            })
        }
        fn sink(&self) -> MidiSink {
            self.sink.lock().unwrap().clone().expect("sink")
        }
    }

    impl MidiInput for Fake {
        fn start(&self, sink: MidiSink) -> Result<(), MidiError> {
            if let Some(e) = self.error.lock().unwrap().take() {
                return Err(e);
            }
            *self.sink.lock().unwrap() = Some(sink.clone());
            if let Some(n) = self.auto_started {
                sink(MidiEvent::Started {
                    sources: n,
                    failed: 0,
                });
            }
            Ok(())
        }
        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<MidiShowState>>;

    fn channel() -> (CompletionSender<MidiShowState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn pump(state: &mut MidiShowState, rx: &Rx) {
        while let Ok(c) = rx.try_recv() {
            c(state);
        }
    }

    fn note(n: u8) -> MidiEvent {
        MidiEvent::Notes(vec![NoteEvent::from_wire(0x9, 0, n, 100).unwrap()])
    }

    fn run(fake: &Arc<Fake>) -> (MidiShowState, CompletionSender<MidiShowState>, Rx, Session) {
        let (sender, rx) = channel();
        let mut state = MidiShowState::default();
        let session = Session::default();
        start(&mut state);
        let input = Tracked::new(fake.clone());
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        pump(&mut state, &rx);
        (state, sender, rx, session)
    }

    #[test]
    fn sync_started_becomes_listening_and_command_is_consumed() {
        let fake = Fake::new(None, Some(2));
        let (state, ..) = run(&fake);
        assert_eq!(
            state.phase,
            MidiPhase::Listening {
                sources: 2,
                failed: 0
            }
        );
        assert_eq!(take_command(&state), None);
    }

    #[test]
    fn errors_are_never_success() {
        for (e, expect_unsupported) in
            [(MidiError::Unsupported, true), (MidiError::Internal, false)]
        {
            let fake = Fake::new(Some(e), None);
            let (state, ..) = run(&fake);
            match state.phase {
                MidiPhase::Failed(MidiFailure::Unsupported) => assert!(expect_unsupported),
                MidiPhase::Failed(MidiFailure::Failed(_)) => assert!(!expect_unsupported),
                p => panic!("{p:?}"),
            }
        }
    }

    #[test]
    fn reset_lets_recreated_screen_start_again() {
        let fake = Fake::new(None, Some(0));
        let (sender, _rx) = channel();
        let session = Session::default();
        let input = Tracked::new(fake.clone());
        let mut state = MidiShowState::default();
        start(&mut state);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        // Activity 再生成: 画面状態だけ generation 0 に戻る。
        let mut state = MidiShowState::default();
        start(&mut state);
        *fake.sink.lock().unwrap() = None;
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        assert!(
            fake.sink.lock().unwrap().is_none(),
            "リセット無しでは飲み込まれる"
        );
        session.reset();
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        assert!(
            fake.sink.lock().unwrap().is_some(),
            "リセット後は処理される"
        );
    }

    /// 一覧へ戻って（`ProxyApp` の破棄）同じ画面を開き直すと、最初の「受信開始」から動く（#1741）。
    /// 画面が始めた購読は止める。
    #[test]
    fn screen_drop_reopens_from_first_start() {
        let fake = Fake::new(None, Some(0));
        let (sender, _rx) = channel();
        let session = Session::default();
        let input = Tracked::new(fake.clone());
        let mut state = MidiShowState::default();
        start(&mut state);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        release_screen_session(&session, &input);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1, "画面の購読を止める");
        let mut state = MidiShowState::default();
        start(&mut state);
        *fake.sink.lock().unwrap() = None;
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        assert!(
            fake.sink.lock().unwrap().is_some(),
            "開き直した画面の要求が通る"
        );
    }

    /// 画面が止めた後（購読なし）の破棄は、公開入口の購読を止めない。
    #[test]
    fn screen_drop_keeps_public_entry_subscription() {
        let fake = Fake::new(None, Some(0));
        let (sender, _rx) = channel();
        let session = Session::default();
        let input = Tracked::new(fake.clone());
        let mut state = MidiShowState::default();
        start(&mut state);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        stop(&mut state);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        release_screen_session(&session, &input);
        assert_eq!(
            fake.stops.load(Ordering::SeqCst),
            1,
            "画面の「停止」の 1 回だけ"
        );
    }

    /// 画面の購読中に公開入口が始め直した購読は、画面の破棄で止めない（世代が違う）。
    #[test]
    fn screen_drop_keeps_public_entry_restart() {
        let fake = Fake::new(None, Some(0));
        let (sender, _rx) = channel();
        let session = Session::default();
        let input = Tracked::new(fake.clone());
        let mut state = MidiShowState::default();
        start(&mut state);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        input.start(Arc::new(|_| true)).unwrap();
        release_screen_session(&session, &input);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
    }

    /// 非同期の失敗の後に公開入口が始めた購読も、画面の破棄で止めない。
    #[test]
    fn screen_drop_after_async_failure_keeps_public_entry() {
        let fake = Fake::new(None, None);
        let (sender, rx) = channel();
        let session = Session::default();
        let input = Tracked::new(fake.clone());
        let mut state = MidiShowState::default();
        start(&mut state);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        pump(&mut state, &rx);
        fake.sink()(MidiEvent::Failed(MidiError::PermissionDenied));
        pump(&mut state, &rx);
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        input.start(Arc::new(|_| true)).unwrap();
        release_screen_session(&session, &input);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
    }

    /// 同期の `Started`（macOS・iOS の `start`）を受けた sink の中で始め直しても戻ってくる（錠を取り直さない）。
    #[test]
    fn restart_inside_started_sink_returns() {
        let fake = Fake::new(None, Some(0));
        let input = Arc::new(Tracked::new(fake.clone()));
        let (done, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let again = input.clone();
            let sink: MidiSink = Arc::new(move |e| {
                if matches!(e, MidiEvent::Started { .. }) {
                    again.start(Arc::new(|_| true)).unwrap();
                }
                true
            });
            input.start(sink).unwrap();
            done.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("sink の中の start し直しが戻る");
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が [`SESSION`] の記録を初期値へ戻す。
    /// 購読は持たせない（OS 実装を呼ばない）。[`SESSION`] を触るのはこの試験だけ。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        SESSION
            .get_or_init(Session::default)
            .inner
            .lock()
            .unwrap()
            .handled = 2;
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(SESSION.get().unwrap().inner.lock().unwrap().handled, 0);
    }

    #[test]
    fn double_drive_before_mark_applied_starts_once() {
        let fake = Fake::new(None, Some(0));
        let (sender, rx) = channel();
        let mut state = MidiShowState::default();
        let session = Session::default();
        start(&mut state);
        let input = Tracked::new(fake.clone());
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        // mark が未適用のまま再実行
        *fake.sink.lock().unwrap() = None;
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        assert!(fake.sink.lock().unwrap().is_none(), "二重に start しない");
        pump(&mut state, &rx);
    }

    #[test]
    fn late_notes_from_old_sink_after_stop_are_dropped() {
        let fake = Fake::new(None, Some(1));
        let (mut state, sender, rx, session) = run(&fake);
        let old = fake.sink();
        stop(&mut state);
        let input = Tracked::new(fake.clone());
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        old(note(60));
        pump(&mut state, &rx);
        assert!(state.events.is_empty());
        assert_eq!(state.phase, MidiPhase::Idle);
    }

    #[test]
    fn pending_is_capped_and_overflow_is_counted() {
        let fake = Fake::new(None, Some(1));
        let (mut state, _sender, rx, _s) = run(&fake);
        let sink = fake.sink();
        for i in 0..300u32 {
            assert!(sink(note((i % 128) as u8)));
        }
        let mut applied = 0;
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
            applied += 1;
        }
        assert_eq!(applied, MAX_PENDING_BATCHES);
        assert_eq!(state.total, MAX_PENDING_BATCHES as u64);
        assert_eq!(state.dropped, 300 - MAX_PENDING_BATCHES as u64);
        // 適用後は再び受けられる
        assert!(sink(note(1)));
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn clear_hides_overflow_accumulated_before_clear() {
        use fandhe_core::screens::midi_show::clear;
        let fake = Fake::new(None, Some(1));
        let (mut state, sender, rx, session) = run(&fake);
        let sink = fake.sink();
        assert!(sink(note(1)));
        pump(&mut state, &rx);
        // 画面が知らない間に上限超過で 100 件増える。
        for _ in 0..(MAX_PENDING_BATCHES + 100) {
            sink(note(2));
        }
        pump(&mut state, &rx);
        let before = state.dropped;
        assert!(before >= 100);
        clear(&mut state);
        let input = Tracked::new(fake.clone());
        drive(&state, &sender, &input, &session, Duration::from_secs(5));
        pump(&mut state, &rx);
        assert_eq!(state.dropped, 0);
        // 消去後の通知に消去前の超過分は載らない。取りこぼしは数える。
        assert!(sink(note(3)));
        pump(&mut state, &rx);
        assert_eq!(state.dropped, 0);
        for _ in 0..(MAX_PENDING_BATCHES + 3) {
            sink(note(4));
        }
        pump(&mut state, &rx);
        assert_eq!(state.dropped, 3);
    }

    #[test]
    fn sink_returns_false_when_receiver_is_gone() {
        let fake = Fake::new(None, Some(1));
        let (_state, _sender, rx, _s) = run(&fake);
        let sink = fake.sink();
        drop(rx);
        assert!(!sink(note(60)));
    }

    #[test]
    fn start_deadline_fails_and_stops_input() {
        let fake = Fake::new(None, None); // Started が来ない
        let (sender, rx) = channel();
        let mut state = MidiShowState::default();
        let session = Session::default();
        start(&mut state);
        let input = Tracked::new(fake.clone());
        let d = Duration::from_millis(20);
        drive(&state, &sender, &input, &session, d);
        pump(&mut state, &rx);
        assert_eq!(state.phase, MidiPhase::Starting);
        std::thread::sleep(Duration::from_millis(40));
        drive(&state, &sender, &input, &session, d);
        pump(&mut state, &rx);
        assert!(matches!(
            &state.phase,
            MidiPhase::Failed(MidiFailure::Failed(m)) if m == START_TIMEOUT
        ));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn started_after_expiry_is_dropped() {
        let fake = Fake::new(None, None);
        let (sender, rx) = channel();
        let mut state = MidiShowState::default();
        let session = Session::default();
        start(&mut state);
        let input = Tracked::new(fake.clone());
        let d = Duration::from_millis(20);
        drive(&state, &sender, &input, &session, d);
        pump(&mut state, &rx);
        std::thread::sleep(Duration::from_millis(40));
        drive(&state, &sender, &input, &session, d);
        // 期限切れ確定の後に購読側が Started を返しても、Listening にしない。
        fake.sink()(MidiEvent::Started {
            sources: 1,
            failed: 0,
        });
        pump(&mut state, &rx);
        assert!(matches!(state.phase, MidiPhase::Failed(_)));
    }

    #[test]
    fn late_started_before_next_drive_is_expired() {
        let fake = Fake::new(None, None);
        let (sender, rx) = channel();
        let mut state = MidiShowState::default();
        let session = Session::default();
        start(&mut state);
        let input = Tracked::new(fake.clone());
        let d = Duration::from_millis(20);
        drive(&state, &sender, &input, &session, d);
        std::thread::sleep(Duration::from_millis(40));
        // 期限超過後・次の drive 前に届いた Started は成功にならない。
        fake.sink()(MidiEvent::Started {
            sources: 1,
            failed: 0,
        });
        drive(&state, &sender, &input, &session, d);
        pump(&mut state, &rx);
        assert!(matches!(state.phase, MidiPhase::Failed(_)));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn started_before_expiry_wins_and_is_not_stopped() {
        let fake = Fake::new(None, None);
        let (sender, rx) = channel();
        let mut state = MidiShowState::default();
        let session = Session::default();
        start(&mut state);
        let input = Tracked::new(fake.clone());
        let d = Duration::from_millis(20);
        drive(&state, &sender, &input, &session, d);
        fake.sink()(MidiEvent::Started {
            sources: 1,
            failed: 0,
        });
        std::thread::sleep(Duration::from_millis(40));
        // Started は未適用（state は Starting のまま）で期限を超えた状況。
        drive(&state, &sender, &input, &session, d);
        pump(&mut state, &rx);
        assert_eq!(
            state.phase,
            MidiPhase::Listening {
                sources: 1,
                failed: 0
            }
        );
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        let sink: MidiSink = Arc::new(|_| true);
        assert!(matches!(
            platform_midi().start(sink),
            Err(MidiError::Unsupported)
        ));
    }
}

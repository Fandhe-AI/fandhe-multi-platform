//! Phase 11 の拡充ループ（親 #167）型サンプル「スリープ・ロックの通知」（Issue #810）の effect ドライバ。
//! `fandhe_core::screens::sleep_lock_events_show`（端末依存ゼロ）の要求を `take_init` / `take_start` で
//! 観測し、`crate::contract::SleepLockEvents` を呼んで、結果を `CompletionSender` 経由で
//! 注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる
//! 契約、`app::EffectFn` 参照）。契約の SSOT は本 crate の `contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_sleep_lock_events`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `macos_sleep_lock_events`、Windows: `windows_sleep_lock_events`
//! （いずれも #810）、Android: `android_sleep_lock_events`（#811 が埋めるスタブ））。それ以外（iOS・Linux 等）は
//! `UnsupportedSleepLockEvents` 固定で、ダミーの成功実装へは倒さない。Web（#1507 で `fandhe-web-dom` から移した）は
//! [`platform_sleep_lock_events`] の wasm32 分岐が `web.rs` の実装を返し、DOM 出力の画面用に同名の wasm32 版
//! `sleep_lock_events_show_effect`（`fandhe_platform_web::Applier` を受け取る）を持つ。
//! OS のコールバックは [`register`] で得た `id` を持ち、[`fire`] を呼ぶ。macOS は `extern "C"` の
//! 受け口 `fandhe_rust_sleep_lock_events_fire` を使う。
//!
//! # 方式と並行性
//!
//! OS コールバックは出来事を受信順の列（[`ActiveSubscription::queue`]）へ積み、wake 用の空の完了を
//! 1 件だけ送る（`pending` で畳む）。取り出し・記録・OS への問い直しは UI スレッドのこの effect が行い、
//! 開始・停止・取り出しは全てこの 1 本に集約する（契約表 11）。共通コアは `fandhe-device` の型を持てず
//! effect は `&S` しか受け取れないため、購読と記録は [`ACTIVE`] に置く。停止は guard の drop で、
//! ロックの外で行う。ロック状態は覚えず、出来事が届くたびに `read_current` で OS へ問い直す。
//!
//! エラー文言・ログに OS のコード・メッセージを出さない（security.md A09）。

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedSleepLockEvents;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{CurrentState, EventLog, ScreenState, SubscriptionGuard};
use crate::contract::{EventSupport, LockState, OnSignal, Signal, SleepLockEvent, SleepLockEvents};
#[cfg(not(target_arch = "wasm32"))]
use crate::error::SleepLockEventsError;
use fandhe_core::screens::sleep_lock_events_show::{
    CurrentView, EventKind, LockView, ScreenView, SupportView,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::sleep_lock_events_show::{
    Phase, SleepLockEventsShowState, StartFailure, apply_init, apply_snapshot, finish_start,
    mark_failed, take_init, take_start,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

#[cfg(not(target_arch = "wasm32"))]
type Sender = CompletionSender<SleepLockEventsShowState>;

/// 現在のプラットフォームに応じた `SleepLockEvents` 実装を返す（状態を持たないため呼び出しごとに構築）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える。
pub fn platform_sleep_lock_events() -> Arc<dyn SleepLockEvents> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebSleepLockEvents)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        Arc::new(UnsupportedSleepLockEvents)
    }
}

// ---- 登録表（全 OS 共通）-------------------------------------------------------------------

type Callbacks = Mutex<HashMap<u64, OnSignal>>;
static CALLBACKS: std::sync::LazyLock<Callbacks> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// OS コールバックが引く `id` を発行して合図の送り先を登録する。OS 側は生ポインタではなく
/// この `id` だけを持ち、停止後に遅れて届いた呼び出しは [`fire`] が捨てる。
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        all(test, not(target_arch = "wasm32"))
    )),
    allow(dead_code)
)]
pub(crate) fn register(cb: OnSignal) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock(&CALLBACKS).insert(id, cb);
    id
}

/// 登録を外す。停止の最初に呼び、以後の [`fire`] は何もしない。
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        all(test, not(target_arch = "wasm32"))
    )),
    allow(dead_code)
)]
pub(crate) fn unregister(id: u64) {
    lock(&CALLBACKS).remove(&id);
}

/// 合図を送る。ロックの内側では呼ばず、登録表に無い `id`（停止後の遅れた呼び出し）は捨てる。
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        all(test, not(target_arch = "wasm32"))
    )),
    allow(dead_code)
)]
pub(crate) fn fire(id: u64, signal: Signal) {
    let cb = lock(&CALLBACKS).get(&id).cloned();
    if let Some(cb) = cb {
        cb(signal);
    }
}

// ---- 写像 ----------------------------------------------------------------------------------

fn kind_from_device(e: SleepLockEvent) -> EventKind {
    match e {
        SleepLockEvent::SystemWillSleep => EventKind::SystemWillSleep,
        SleepLockEvent::SystemDidWake => EventKind::SystemDidWake,
        SleepLockEvent::ScreenOff => EventKind::ScreenOff,
        SleepLockEvent::ScreenOn => EventKind::ScreenOn,
        SleepLockEvent::Locked => EventKind::Locked,
        SleepLockEvent::Unlocked => EventKind::Unlocked,
    }
}

fn support_view(s: EventSupport) -> SupportView {
    SupportView {
        events: s.events,
        lock: s.lock,
        screen: s.screen,
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// OS の読み出し結果を表示用へ写す。読めない OS は `NotAvailable`、読み取りの失敗は `ReadFailed`
/// （「ロックされていない」へ畳まない）。
fn current_view(
    support: EventSupport,
    result: Result<CurrentState, SleepLockEventsError>,
) -> CurrentView {
    match result {
        Ok(c) => CurrentView {
            lock: match c.lock {
                Some(LockState::Locked) => LockView::Locked,
                Some(LockState::Unlocked) => LockView::Unlocked,
                Some(LockState::Unknown) => LockView::Unknown,
                None => LockView::NotAvailable,
            },
            screen: match c.screen {
                Some(ScreenState::On) => ScreenView::On,
                Some(ScreenState::Off) => ScreenView::Off,
                Some(ScreenState::Unknown) => ScreenView::Unknown,
                None => ScreenView::NotAvailable,
            },
        },
        Err(_) => CurrentView {
            lock: if support.lock {
                LockView::ReadFailed
            } else {
                LockView::NotAvailable
            },
            screen: if support.screen {
                ScreenView::ReadFailed
            } else {
                ScreenView::NotAvailable
            },
        },
    }
}

// ---- ドライバ ------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
/// 実行中の購読 1 件。
struct ActiveSubscription {
    /// drop で OS の購読を解除する。
    _guard: Box<dyn SubscriptionGuard>,
    /// 開始要求の世代。
    generation: u64,
    /// OS コールバックが受信順に積む出来事の列。
    queue: Arc<Mutex<Vec<SleepLockEvent>>>,
    /// 取り出し待ちの出来事があるか（wake の畳み込み用）。
    pending: Arc<AtomicBool>,
    /// 実行中の失敗の合図。
    failed: Arc<AtomicBool>,
    /// 受信記録（UI スレッドだけが触る）。
    log: EventLog,
}

#[cfg(not(target_arch = "wasm32"))]
static ACTIVE: Mutex<Option<ActiveSubscription>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn wake(sender: &Sender) {
    // wake 用の空の完了。送信失敗（終了中）は無視してよい。
    let _ = sender.send(Box::new(|_: &mut SleepLockEventsShowState| {}));
}

#[cfg(not(target_arch = "wasm32"))]
fn snapshot_completion(sender: &Sender, generation: u64, log: &EventLog, current: CurrentView) {
    let (recent, counts) = log.snapshot();
    let recent: Vec<(u64, EventKind)> = recent
        .into_iter()
        .map(|(n, e)| (n, kind_from_device(e)))
        .collect();
    let _ = sender.send(Box::new(move |s: &mut SleepLockEventsShowState| {
        apply_snapshot(s, generation, recent, counts, Some(current))
    }));
}

#[cfg(not(target_arch = "wasm32"))]
/// 毎フレーム 1 回、UI スレッドで同期に処理する（テストから任意の実装を差し込めるよう切り出す）。
fn drive(
    state: &SleepLockEventsShowState,
    sender: &Sender,
    active: &Mutex<Option<ActiveSubscription>>,
    imp: &dyn SleepLockEvents,
) {
    // 1. 照合: 画面が受信中でない / 世代が違う購読は止める。利用者の停止、`Failed` の合図、
    //    Android の Activity 再生成後の初期 state、古い世代をここ 1 か所で吸収する。
    let stale = {
        let mut g = lock(active);
        let keep = g
            .as_ref()
            .is_some_and(|a| state.phase != Phase::Idle && state.generation == a.generation);
        if keep { None } else { g.take() }
    };
    drop(stale); // 解除の待ちはロックの外。

    // 2. 初回: OS が知らせる種類と今の状態を読む。
    if take_init(state) {
        let support = imp.support();
        let current = current_view(support, imp.read_current());
        let view = support_view(support);
        let _ = sender.send(Box::new(move |s: &mut SleepLockEventsShowState| {
            apply_init(s, view, current)
        }));
    }

    // 3. 開始（完了が届くまでの再実行で二重に起こさない）。
    if let Some(generation) = take_start(state)
        && lock(active).is_none()
    {
        do_start(sender, active, imp, generation);
    }

    // 4. 取り出し: 列を受信順に記録し、OS へ今の状態を問い直す。
    let mut failed = None;
    {
        let mut g = lock(active);
        if let Some(a) = g.as_mut() {
            if a.pending.swap(false, Ordering::SeqCst) {
                let events: Vec<SleepLockEvent> = std::mem::take(&mut *lock(&a.queue));
                for e in events {
                    a.log.record(e);
                }
                let current = current_view(imp.support(), imp.read_current());
                snapshot_completion(sender, a.generation, &a.log, current);
            }
            // 5. 実行中の失敗。
            if a.failed.swap(false, Ordering::SeqCst) {
                failed = g.take();
            }
        }
    }
    if let Some(a) = failed {
        let generation = a.generation;
        drop(a); // 解除はロックの外。
        let _ = sender.send(Box::new(move |s: &mut SleepLockEventsShowState| {
            mark_failed(s, generation)
        }));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn do_start(
    sender: &Sender,
    active: &Mutex<Option<ActiveSubscription>>,
    imp: &dyn SleepLockEvents,
    generation: u64,
) {
    let queue = Arc::new(Mutex::new(Vec::new()));
    let pending = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    let cb: OnSignal = {
        let (sender, queue, pending, failed) = (
            sender.clone(),
            queue.clone(),
            pending.clone(),
            failed.clone(),
        );
        Arc::new(move |sig| match sig {
            Signal::Event(e) => {
                // 列へ積んでから合図を立てる（取り出し側が合図を見たら列に必ずある）。
                lock(&queue).push(e);
                if !pending.swap(true, Ordering::SeqCst) {
                    wake(&sender);
                }
            }
            Signal::Failed => {
                failed.store(true, Ordering::SeqCst);
                wake(&sender);
            }
        })
    };
    match imp.start(cb) {
        Ok(guard) => {
            let log = EventLog::new();
            let current = current_view(imp.support(), imp.read_current());
            snapshot_completion_after_start(sender, generation, &log, current);
            *lock(active) = Some(ActiveSubscription {
                _guard: guard,
                generation,
                queue,
                pending,
                failed,
                log,
            });
        }
        Err(e) => {
            let failure = match e {
                SleepLockEventsError::Unsupported(_) => StartFailure::Unsupported,
                _ => StartFailure::Failed,
            };
            let _ = sender.send(Box::new(move |s: &mut SleepLockEventsShowState| {
                finish_start(s, generation, Err(failure))
            }));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 開始成功の完了と、その時点の今の状態を順に送る（完了は FIFO で届く）。
fn snapshot_completion_after_start(
    sender: &Sender,
    generation: u64,
    log: &EventLog,
    current: CurrentView,
) {
    let _ = sender.send(Box::new(move |s: &mut SleepLockEventsShowState| {
        finish_start(s, generation, Ok(()))
    }));
    snapshot_completion(sender, generation, log, current);
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `sleep_lock_events_show` 画面用に配線される effect ドライバ。
pub fn sleep_lock_events_show_effect(state: &SleepLockEventsShowState, sender: &Sender) {
    drive(
        state,
        sender,
        &ACTIVE,
        platform_sleep_lock_events().as_ref(),
    );
}

// ---- Web の DOM 出力の画面（wasm32）---------------------------------------------------------

/// DOM 出力の画面の effect が 1 回の再描画で取る動作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
enum Action {
    /// 世代で新規に開始する（既存の検知は先に閉じる）。
    Start(u64),
    /// 何もしない（実行中。再描画ループを防ぐ）。
    Keep,
    /// 検知を閉じる。
    Stop,
}

/// DOM 出力の画面の effect の判断。`receiving_gen` は `Receiving` のときだけ現在の世代、`session` は検知の世代。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn decide(start_gen: Option<u64>, receiving_gen: Option<u64>, session: Option<u64>) -> Action {
    if let Some(generation) = start_gen {
        return if session == Some(generation) {
            Action::Keep
        } else {
            Action::Start(generation)
        };
    }
    match receiving_gen {
        Some(g) if session == Some(g) => Action::Keep,
        _ => Action::Stop,
    }
}

/// Web の開始前の今の状態。`screenState` は開始前 null のため、使える環境のロックは「不明」。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_initial_current(available: bool) -> CurrentView {
    CurrentView {
        lock: if available {
            LockView::Unknown
        } else {
            LockView::NotAvailable
        },
        screen: ScreenView::NotAvailable,
    }
}

/// Web で読んだロック状態を表示用へ写す。`None`（null・未知の値）は読み取り失敗で、解除へ畳まない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_lock_view(v: Option<LockState>) -> CurrentView {
    CurrentView {
        lock: match v {
            Some(LockState::Locked) => LockView::Locked,
            Some(LockState::Unlocked) => LockView::Unlocked,
            Some(LockState::Unknown) => LockView::Unknown,
            None => LockView::ReadFailed,
        },
        screen: ScreenView::NotAvailable,
    }
}

/// DOM 出力の画面の `p`（状態・失敗の 2 行）に出す文。受信中の出来事の反映は全再構築せずこれだけを書き換える（#844）。
/// 反映はフェーズを変えないため、「停止」は入れ替わらない。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(
    s: &fandhe_core::screens::sleep_lock_events_show::SleepLockEventsShowState,
) -> Vec<String> {
    use fandhe_core::screens::sleep_lock_events_show::{error_text, status_text};
    vec![status_text(s), error_text(s)]
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面。マウントごとに [`crate::web`] の検知を 1 本持ち、
/// 停止・世代違い・`pagehide`・マウント破棄で閉じる。`pagehide` の後は自動で再開しない。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_core::screens::sleep_lock_events_show::{
        Phase, SleepLockEventsShowState, StartFailure, apply_init, apply_snapshot, finish_start,
        mark_left, take_init, take_start,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use wasm_bindgen::prelude::*;

    use super::{
        Action, decide, kind_from_device, paragraphs, support_view, web_initial_current,
        web_lock_view,
    };
    use crate::contract::{EventLog, SleepLockEvents};
    use crate::web::{self, Failure, Notice, WebSleepLockEvents};

    type State = SleepLockEventsShowState;

    #[derive(Default)]
    struct Entry {
        init_sent: bool,
        /// 動作中の検知（世代と検知の id）。
        session: Option<(u64, u64)>,
        log: EventLog,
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

    /// 検知を外して閉じる（冪等）。外した世代を返す。
    fn close(id: u64) -> Option<u64> {
        let (generation, session) = with(id, |e| e.session.take()).flatten()?;
        web::stop(session);
        Some(generation)
    }

    fn start_failure(f: Failure) -> StartFailure {
        match f {
            Failure::Unsupported => StartFailure::Unsupported,
            Failure::PermissionDenied => StartFailure::PermissionDenied,
            Failure::Failed => StartFailure::Failed,
        }
    }

    /// 検知からの通知。マウントが生きていて、世代と検知の id が今のものと一致するときだけ当てる。
    fn on_notice(applier: &Applier<State>, id: u64, generation: u64, session: u64, n: Notice) {
        if !is_live(id) || with(id, |e| e.session) != Some(Some((generation, session))) {
            return;
        }
        match n {
            Notice::Started(lock) => {
                let current = web_lock_view(Some(lock));
                applier.apply(move |s| {
                    finish_start(s, generation, Ok(()));
                    apply_snapshot(s, generation, Vec::new(), [0; 6], Some(current));
                });
            }
            Notice::Changed { lock, event } => {
                let Some((recent, counts)) = with(id, |e| {
                    if let Some(ev) = event {
                        e.log.record(ev);
                    }
                    e.log.snapshot()
                }) else {
                    return;
                };
                let recent: Vec<_> = recent
                    .into_iter()
                    .map(|(n, e)| (n, kind_from_device(e)))
                    .collect();
                let current = web_lock_view(lock);
                // 全再構築すると「停止」の click が成立しないため、文だけを書き換える（#844）。
                applier.apply_in_place(
                    move |s| apply_snapshot(s, generation, recent, counts, Some(current)),
                    |root, s| fandhe_platform_web::patch_paragraphs(root, &paragraphs(s)),
                );
            }
            Notice::Failed(f) => {
                // 検知は閉じている。記録を外してから結果を届ける（契約表 2）。
                with(id, |e| e.session = None);
                let failure = start_failure(f);
                applier.apply(move |s| finish_start(s, generation, Err(failure)));
            }
        }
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
        let c = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            if !ev.is_trusted() {
                return;
            }
            if let Some(generation) = close(id) {
                applier.apply(move |s| mark_left(s, generation));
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
        with(id, |e| e.log = EventLog::new());
        if !ensure_pagehide(applier, id) {
            return applier.apply(move |s| finish_start(s, generation, Err(StartFailure::Failed)));
        }
        let session = {
            let applier = applier.clone();
            web::open(Rc::new(move |session, n| {
                on_notice(&applier, id, generation, session, n)
            }))
        };
        // 記録してから始める（同期に届く失敗も照合できるように）。
        with(id, |e| e.session = Some((generation, session)));
        web::begin(session, true);
    }

    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("sleep_lock_events", release_mount);
        let id = applier.mount_id();
        ENTRIES.with(|m| {
            m.borrow_mut().entry(id).or_default();
        });
        // 1. 初回: 対応状況と開始前の状態。
        if take_init(state)
            && with(id, |e| !std::mem::replace(&mut e.init_sent, true)) == Some(true)
        {
            let support = WebSleepLockEvents.support();
            let (view, current) = (support_view(support), web_initial_current(support.lock));
            applier.apply(move |s| apply_init(s, view, current));
        }
        // 2. 開始 / 継続 / 停止。
        let receiving = (state.phase == Phase::Receiving).then_some(state.generation);
        let session = with(id, |e| e.session.map(|(g, _)| g)).flatten();
        match decide(take_start(state), receiving, session) {
            Action::Keep => {}
            Action::Stop => {
                close(id);
            }
            Action::Start(generation) => start(applier, id, generation),
        }
    }

    /// マウント破棄時に検知・pagehide を外す。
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
pub fn sleep_lock_events_show_effect(
    state: &fandhe_core::screens::sleep_lock_events_show::SleepLockEventsShowState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::sleep_lock_events_show::SleepLockEventsShowState,
    >,
) {
    web_screen::effect(state, applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use fandhe_core::screens::sleep_lock_events_show::{Outcome, RUNTIME_FAILED_TEXT, start, stop};

    /// 受信中の出来事の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    #[test]
    fn snapshot_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::sleep_lock_events_show::{
            EventKind, Phase, SleepLockEventsShowState, StartFailure, apply_snapshot,
            current_screen, finish_start,
        };
        let mut before = SleepLockEventsShowState::default();
        start(&mut before);
        let g = before.generation;
        finish_start(&mut before, g, Ok::<(), StartFailure>(()));
        assert_eq!(before.phase, Phase::Receiving);
        let mut after = before.clone();
        let mut counts = [0; 6];
        counts[0] = 1;
        apply_snapshot(
            &mut after,
            g,
            vec![(1, EventKind::SystemWillSleep)],
            counts,
            None,
        );
        let texts = paragraphs(&after);
        assert_ne!(texts, paragraphs(&before));
        let shown = render_headless(&current_screen(&before), &before);
        let mut patched = vec![shown[0].clone()];
        patched.extend(texts.iter().cloned());
        patched.extend(shown.into_iter().skip(1 + texts.len()));
        assert_eq!(render_headless(&current_screen(&after), &after), patched);
    }
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    struct FakeGuard(Arc<AtomicUsize>);
    impl SubscriptionGuard for FakeGuard {}
    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Fake {
        support: EventSupport,
        fail: Option<SleepLockEventsError>,
        read_fails: bool,
        cb: Mutex<Option<OnSignal>>,
        drops: Arc<AtomicUsize>,
        starts: AtomicUsize,
    }
    impl Fake {
        fn new() -> Self {
            Fake {
                support: EventSupport {
                    events: [true; 6],
                    lock: true,
                    screen: false,
                },
                fail: None,
                read_fails: false,
                cb: Mutex::new(None),
                drops: Arc::new(AtomicUsize::new(0)),
                starts: AtomicUsize::new(0),
            }
        }
        fn signal(&self, s: Signal) {
            let cb = lock(&self.cb).clone().expect("start 済み");
            cb(s);
        }
    }
    impl SleepLockEvents for Fake {
        fn support(&self) -> EventSupport {
            self.support
        }
        fn start(
            &self,
            on_signal: OnSignal,
        ) -> Result<Box<dyn SubscriptionGuard>, SleepLockEventsError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            match &self.fail {
                Some(SleepLockEventsError::Unsupported(n)) => {
                    Err(SleepLockEventsError::Unsupported(n))
                }
                Some(_) => Err(SleepLockEventsError::Internal("sleep_lock_events start")),
                None => {
                    *lock(&self.cb) = Some(on_signal);
                    Ok(Box::new(FakeGuard(self.drops.clone())))
                }
            }
        }
        fn read_current(&self) -> Result<CurrentState, SleepLockEventsError> {
            if self.read_fails {
                return Err(SleepLockEventsError::Internal("sleep_lock_events read"));
            }
            Ok(CurrentState {
                lock: Some(LockState::Unlocked),
                screen: None,
            })
        }
    }

    struct Env {
        active: Mutex<Option<ActiveSubscription>>,
        fake: Fake,
        state: SleepLockEventsShowState,
        sender: Sender,
        rx: mpsc::Receiver<fandhe_runtime::Completion<SleepLockEventsShowState>>,
    }
    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }
    impl Env {
        fn new(fake: Fake) -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                active: Mutex::new(None),
                fake,
                state: SleepLockEventsShowState::default(),
                sender: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
            }
        }
        fn tick(&mut self) {
            drive(&self.state, &self.sender, &self.active, &self.fake);
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
            }
        }
        fn receiving(fake: Fake) -> Self {
            let mut e = Self::new(fake);
            e.tick(); // 初回の読み出し
            start(&mut e.state);
            e.tick();
            assert_eq!(e.state.phase, Phase::Receiving);
            e
        }
        fn drops(&self) -> usize {
            self.fake.drops.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn init_reads_support_and_current() {
        let mut e = Env::new(Fake::new());
        e.tick();
        assert!(e.state.support.is_some());
        assert_eq!(e.state.current.lock, LockView::Unlocked);
        assert_eq!(e.state.current.screen, ScreenView::NotAvailable);
    }

    #[test]
    fn start_failure_leaves_nothing() {
        let mut fake = Fake::new();
        fake.fail = Some(SleepLockEventsError::Internal("x"));
        let mut e = Env::new(fake);
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, Phase::Idle);
        assert_eq!(e.state.outcome, Some(Outcome::StartFailed));
        assert!(lock(&e.active).is_none());
    }

    #[test]
    fn unsupported_start_is_reported_as_unsupported() {
        let mut fake = Fake::new();
        fake.fail = Some(SleepLockEventsError::Unsupported("sleep_lock_events"));
        let mut e = Env::new(fake);
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.outcome, Some(Outcome::Unsupported));
    }

    #[test]
    fn start_is_not_duplicated_before_completion() {
        let mut e = Env::new(Fake::new());
        start(&mut e.state);
        drive(&e.state, &e.sender, &e.active, &e.fake);
        drive(&e.state, &e.sender, &e.active, &e.fake);
        assert_eq!(e.fake.starts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn events_are_numbered_in_receive_order_and_wake_once() {
        let mut e = Env::receiving(Fake::new());
        e.fake.signal(Signal::Event(SleepLockEvent::ScreenOff));
        e.fake.signal(Signal::Event(SleepLockEvent::ScreenOn));
        e.fake.signal(Signal::Event(SleepLockEvent::Locked));
        // wake は 1 件だけ（pending で畳む）。
        let mut wakes = 0;
        while let Ok(_c) = e.rx.try_recv() {
            wakes += 1;
        }
        assert_eq!(wakes, 1);
        e.tick();
        let kinds: Vec<_> = e.state.recent.iter().map(|(n, k)| (*n, *k)).collect();
        assert_eq!(
            kinds,
            vec![
                (3, EventKind::Locked),
                (2, EventKind::ScreenOn),
                (1, EventKind::ScreenOff)
            ]
        );
        assert_eq!(e.state.counts[EventKind::Locked.index()], 1);
    }

    #[test]
    fn stop_drops_guard_and_late_signals_are_discarded() {
        let mut e = Env::receiving(Fake::new());
        stop(&mut e.state);
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(lock(&e.active).is_none());
        e.tick();
        assert!(e.state.recent.is_empty());
    }

    #[test]
    fn failed_signal_releases_guard_and_marks_failed() {
        let mut e = Env::receiving(Fake::new());
        e.fake.signal(Signal::Failed);
        e.tick();
        assert_eq!(e.drops(), 1);
        assert_eq!(e.state.phase, Phase::Idle);
        assert_eq!(e.state.outcome, Some(Outcome::RuntimeFailed));
        assert_eq!(
            fandhe_core::screens::sleep_lock_events_show::error_text(&e.state),
            RUNTIME_FAILED_TEXT
        );
    }

    #[test]
    fn read_failure_is_reported_as_read_failed() {
        let mut fake = Fake::new();
        fake.read_fails = true;
        let mut e = Env::new(fake);
        e.tick();
        assert_eq!(e.state.current.lock, LockView::ReadFailed);
        assert_eq!(e.state.current.screen, ScreenView::NotAvailable);
    }

    #[test]
    fn stale_generation_subscription_is_stopped() {
        let mut e = Env::receiving(Fake::new());
        // 画面が作り直された（Idle の初期 state）。
        e.state = SleepLockEventsShowState::default();
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(lock(&e.active).is_none());
    }

    #[test]
    fn registry_drops_unregistered_ids() {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let id = register(Arc::new(move |_| {
            h.fetch_add(1, Ordering::SeqCst);
        }));
        fire(id, Signal::Failed);
        unregister(id);
        fire(id, Signal::Failed);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn web_decide_starts_once_per_generation() {
        assert_eq!(decide(Some(1), None, None), Action::Start(1));
        assert_eq!(decide(Some(1), None, Some(1)), Action::Keep);
        assert_eq!(decide(Some(2), None, Some(1)), Action::Start(2));
    }

    #[test]
    fn web_decide_stops_when_not_current() {
        assert_eq!(decide(None, Some(4), Some(4)), Action::Keep);
        assert_eq!(decide(None, Some(5), Some(4)), Action::Stop);
        assert_eq!(decide(None, Some(5), None), Action::Stop);
        assert_eq!(decide(None, None, Some(4)), Action::Stop);
        assert_eq!(decide(None, None, None), Action::Stop);
    }

    #[test]
    fn web_lock_is_never_folded_into_unlocked() {
        let c = web_initial_current(true);
        assert_eq!(
            (c.lock, c.screen),
            (LockView::Unknown, ScreenView::NotAvailable)
        );
        assert_eq!(web_initial_current(false).lock, LockView::NotAvailable);
        assert_eq!(web_lock_view(None).lock, LockView::ReadFailed);
        assert_eq!(
            web_lock_view(Some(LockState::Locked)).lock,
            LockView::Locked
        );
        assert_eq!(
            web_lock_view(Some(LockState::Unlocked)).lock,
            LockView::Unlocked
        );
    }
}

//! Phase 11 の拡充ループ（親 #178）型サンプル「アプリの前面・背面」（Issue #893）の effect ドライバ。
//! `fandhe_core::screens::app_lifecycle_show`（端末依存ゼロ）の要求を `take_init` / `take_start` で
//! 観測し、`crate::contract::AppLifecycle` を呼んで、結果を `CompletionSender` 経由で
//! 注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる
//! 契約、`app::EffectFn` 参照）。契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_app_lifecycle`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `macos_app_lifecycle`、Windows: `windows_app_lifecycle`（いずれも #893）、
//! iOS: `ios_app_lifecycle`、Android: `android_app_lifecycle`）。それ以外（Linux 等）は `UnsupportedAppLifecycle` 固定で、ダミーの成功実装へは倒さない。
//! Web（#1507 で `fandhe-web-dom` から移した）は
//! [`platform_app_lifecycle`] の wasm32 分岐が `web.rs` の実装を返し、DOM 出力の画面用に同名の wasm32 版
//! `app_lifecycle_show_effect`（`fandhe_platform_web::Applier` を受け取る）を持つ。Web の購読は本ファイルの登録表を通らない。OS のコールバックは [`register`] で得た `id` を持ち、
//! [`fire`] を呼ぶ。macOS・iOS の `.m` は `extern "C"` の受け口 `fandhe_rust_app_lifecycle_fire` を使う。
//!
//! # 方式と並行性
//!
//! OS コールバックは出来事を受信順の列（[`ActiveSubscription::queue`]）へ積み、wake 用の空の完了を
//! 1 件だけ送る（`pending` で畳む）。取り出し・記録・OS への問い直しは UI スレッドのこの effect が行い、
//! 開始・停止・取り出しは全てこの 1 本に集約する（契約表 11）。共通コアは `fandhe-device` の型を持てず
//! effect は `&S` しか受け取れないため、購読と記録は [`ACTIVE`] に置く。停止は guard の drop で、
//! ロックの外で行う。画面破棄・終了時は `register_teardown` で登録した [`shutdown`] が外す。前面・見えているかは覚えず、出来事が届くたびに `read_current` で OS へ問い直す。
//! iOS は入力が無いと egui が描画しないため、[`wake`] が `request_repaint` で次フレームを起こす（契約表 4）。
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
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedAppLifecycle;
use crate::contract::{
    ActiveState, AppLifecycle, CurrentState, EventSupport, LifecycleEvent, OnSignal, Signal,
    VisibilityState,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{EventLog, SubscriptionGuard};
use crate::error::AppLifecycleError;
use fandhe_core::screens::app_lifecycle_show::{
    ActiveView, AppLifecycleShowState, CurrentView, EventKind, SupportView, VisibleView,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::app_lifecycle_show::{
    Phase, StartFailure, apply_init, apply_snapshot, finish_start, mark_failed, take_init,
    take_start,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

#[cfg(not(target_arch = "wasm32"))]
type Sender = CompletionSender<AppLifecycleShowState>;

/// 現在のプラットフォームに応じた `AppLifecycle` 実装を返す（状態を持たないため呼び出しごとに構築）。
///
/// 画面の状態型に依存しない入口で、フレームワークの外のアプリも契約を直接呼べる。
pub fn platform_app_lifecycle() -> Arc<dyn AppLifecycle> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebAppLifecycle)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        Arc::new(UnsupportedAppLifecycle)
    }
}

// ---- 登録表（全 OS 共通）-------------------------------------------------------------------

type Callbacks = Mutex<HashMap<u64, OnSignal>>;
#[allow(dead_code)] // 対象 OS（macOS・Windows・iOS・Android）以外では未使用。
static CALLBACKS: std::sync::LazyLock<Callbacks> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
#[allow(dead_code)] // 対象 OS 以外では未使用。
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// OS コールバックが引く `id` を発行して合図の送り先を登録する。OS 側は生ポインタではなく
/// この `id` だけを持ち、停止後に遅れて届いた呼び出しは [`fire`] が捨てる。
#[allow(dead_code)] // 対象 OS 以外では未使用。
pub(crate) fn register(cb: OnSignal) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock(&CALLBACKS).insert(id, cb);
    id
}

/// 登録を外す。停止の最初に呼び、以後の [`fire`] は何もしない。
#[allow(dead_code)] // 対象 OS 以外では未使用。
pub(crate) fn unregister(id: u64) {
    lock(&CALLBACKS).remove(&id);
}

/// 合図を送る。ロックの内側では呼ばず、登録表に無い `id`（停止後の遅れた呼び出し）は捨てる。
#[allow(dead_code)] // 対象 OS 以外では未使用。
pub(crate) fn fire(id: u64, signal: Signal) {
    let cb = lock(&CALLBACKS).get(&id).cloned();
    if let Some(cb) = cb {
        cb(signal);
    }
}

/// `.m`（macOS・iOS）のコールバックから呼ばれる受け口。`code` は `event_from_apple_code` の値。
/// 未知のコードは捨てる（出来事を捏造せず、失敗にもしない）。macOS・iOS の `.m` が使う。
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_app_lifecycle_fire(id: u64, code: i32) {
    if let Some(event) = crate::contract::event_from_apple_code(code) {
        fire(id, Signal::Event(event));
    }
}

// ---- 写像 ----------------------------------------------------------------------------------

fn kind_from_device(e: LifecycleEvent) -> EventKind {
    match e {
        LifecycleEvent::Activated => EventKind::Activated,
        LifecycleEvent::Deactivated => EventKind::Deactivated,
        LifecycleEvent::Hidden => EventKind::Hidden,
        LifecycleEvent::Shown => EventKind::Shown,
        LifecycleEvent::Frozen => EventKind::Frozen,
        LifecycleEvent::Unfrozen => EventKind::Unfrozen,
        LifecycleEvent::RestoredFromCache => EventKind::RestoredFromCache,
    }
}

fn support_view(s: EventSupport) -> SupportView {
    SupportView {
        events: s.events,
        active: s.active,
        visible: s.visible,
    }
}

/// OS の読み出し結果を表示用へ写す。読めない OS は `NotAvailable`、読み取りの失敗は `ReadFailed`
/// （操作の対象・見えているへ畳まない）。
fn current_view(
    support: EventSupport,
    result: Result<CurrentState, AppLifecycleError>,
) -> CurrentView {
    match result {
        Ok(c) => CurrentView {
            active: match c.active {
                Some(ActiveState::Active) => ActiveView::Active,
                Some(ActiveState::Inactive) => ActiveView::Inactive,
                Some(ActiveState::Unknown) => ActiveView::Unknown,
                None => ActiveView::NotAvailable,
            },
            visible: match c.visible {
                Some(VisibilityState::Visible) => VisibleView::Visible,
                Some(VisibilityState::Hidden) => VisibleView::Hidden,
                Some(VisibilityState::Unknown) => VisibleView::Unknown,
                None => VisibleView::NotAvailable,
            },
        },
        Err(_) => CurrentView {
            active: if support.active {
                ActiveView::ReadFailed
            } else {
                ActiveView::NotAvailable
            },
            visible: if support.visible {
                VisibleView::ReadFailed
            } else {
                VisibleView::NotAvailable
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
    queue: Arc<Mutex<Vec<LifecycleEvent>>>,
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
    let _ = sender.send(Box::new(|_: &mut AppLifecycleShowState| {}));
    // iOS は入力が無いと egui が描画しない。OS コールバックの直後に次フレームを起こす（契約表 4）。
    #[cfg(target_os = "ios")]
    fandhe_runtime::request_repaint();
}

#[cfg(not(target_arch = "wasm32"))]
fn snapshot_completion(sender: &Sender, generation: u64, log: &EventLog, current: CurrentView) {
    let (recent, counts) = log.snapshot();
    let recent: Vec<(u64, EventKind)> = recent
        .into_iter()
        .map(|(n, e)| (n, kind_from_device(e)))
        .collect();
    let _ = sender.send(Box::new(move |s: &mut AppLifecycleShowState| {
        apply_snapshot(s, generation, recent, counts, Some(current))
    }));
}

#[cfg(not(target_arch = "wasm32"))]
/// 毎フレーム 1 回、UI スレッドで同期に処理する（テストから任意の実装を差し込めるよう切り出す）。
fn drive(
    state: &AppLifecycleShowState,
    sender: &Sender,
    active: &Mutex<Option<ActiveSubscription>>,
    imp: &dyn AppLifecycle,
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
        let _ = sender.send(Box::new(move |s: &mut AppLifecycleShowState| {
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
                let events: Vec<LifecycleEvent> = std::mem::take(&mut *lock(&a.queue));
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
        let _ = sender.send(Box::new(move |s: &mut AppLifecycleShowState| {
            mark_failed(s, generation)
        }));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn do_start(
    sender: &Sender,
    active: &Mutex<Option<ActiveSubscription>>,
    imp: &dyn AppLifecycle,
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
                AppLifecycleError::Unsupported(_) => StartFailure::Unsupported,
                _ => StartFailure::Failed,
            };
            let _ = sender.send(Box::new(move |s: &mut AppLifecycleShowState| {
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
    let _ = sender.send(Box::new(move |s: &mut AppLifecycleShowState| {
        finish_start(s, generation, Ok(()))
    }));
    snapshot_completion(sender, generation, log, current);
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `app_lifecycle_show` 画面用に配線される effect ドライバ。
pub fn app_lifecycle_show_effect(state: &AppLifecycleShowState, sender: &Sender) {
    register_teardown();
    drive(state, sender, &ACTIVE, platform_app_lifecycle().as_ref());
}

/// 保持中の購読を止める（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。画面を離れる / 終了する
/// とき、停止ボタンや次回の `drive` を待たずに guard と OS の購読を解放する（Issue #934）。
/// 解除はロックの外で行う（OS コールバックが同じロックを取りうるため）。
///
/// wasm32 は購読をマウントが持ち、破棄は `on_mount_release` で行うため何もしない。
pub fn shutdown() {
    #[cfg(not(target_arch = "wasm32"))]
    take_active(&ACTIVE);
}

#[cfg(not(target_arch = "wasm32"))]
fn take_active(active: &Mutex<Option<ActiveSubscription>>) {
    let stale = lock(active).take();
    drop(stale);
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#934）。
/// effect の先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("app-lifecycle")
        .on_exit(shutdown)
        .on_screen_drop(shutdown);
    fandhe_runtime::teardown::register(t);
}

#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_core::screens::app_lifecycle_show::{
        AppLifecycleShowState, CurrentView, EventKind, Phase, StartFailure, apply_init,
        apply_snapshot, finish_start, status_text, take_init, take_start,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};

    use super::{current_view, kind_from_device, support_view};
    use crate::contract::{EventLog, LifecycleEvent};
    use crate::error::AppLifecycleError;

    type State = AppLifecycleShowState;

    /// マウントの購読 1 本（[`crate::web::subscribe`] の id と、その世代の受信記録）。
    struct ScreenSub {
        generation: u64,
        sub_id: u64,
        log: EventLog,
    }

    #[derive(Default)]
    struct Entry {
        init_sent: bool,
        sub: Option<ScreenSub>,
    }

    thread_local! {
        /// マウントごとの状態（wasm32 は単一スレッド）。
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    fn read_current() -> CurrentView {
        current_view(crate::web::support(), crate::web::read_current())
    }

    fn snapshot_of(id: u64) -> (Vec<(u64, EventKind)>, [u64; 7]) {
        ENTRIES.with(|m| {
            m.borrow()
                .get(&id)
                .and_then(|e| e.sub.as_ref())
                .map(|s| {
                    let (recent, counts) = s.log.snapshot();
                    (
                        recent
                            .into_iter()
                            .map(|(n, e)| (n, kind_from_device(e)))
                            .collect(),
                        counts,
                    )
                })
                .unwrap_or_default()
        })
    }

    /// 状態文（先頭の `p`）だけを既存の DOM へ直接書く。要素が無ければ `false`（全再構築へ倒す）。
    fn patch_status(root: &web_sys::Element, state: &State) -> bool {
        match root.query_selector("p") {
            Ok(Some(p)) => {
                p.set_text_content(Some(&status_text(state)));
                true
            }
            _ => false,
        }
    }

    fn on_event(applier: &Applier<State>, id: u64, generation: u64, event: LifecycleEvent) {
        if !is_live(id) {
            return;
        }
        // 記録は借用の内側、apply（同期で再描画と effect が走る）は借用を落としてから。
        let recorded = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            let sub = m.get_mut(&id)?.sub.as_mut()?;
            if sub.generation != generation {
                return None;
            }
            sub.log.record(event);
            Some(())
        });
        if recorded.is_none() {
            return;
        }
        let (recent, counts) = snapshot_of(id);
        let current = read_current();
        // 全再構築すると停止ボタンの DOM が mousedown と mouseup の間に除去され、click が
        // 成立しない（focus で戻った直後のクリック）。状態文だけを書き換えてボタンを残す。
        applier.apply_in_place(
            move |s| apply_snapshot(s, generation, recent, counts, Some(current)),
            patch_status,
        );
    }

    fn do_start(applier: &Applier<State>, id: u64, generation: u64) {
        let on = {
            let applier = applier.clone();
            Rc::new(move |e| on_event(&applier, id, generation, e))
        };
        match crate::web::subscribe(on) {
            Ok(sub_id) => {
                ENTRIES.with(|m| {
                    m.borrow_mut().entry(id).or_default().sub = Some(ScreenSub {
                        generation,
                        sub_id,
                        log: EventLog::new(),
                    });
                });
                // 開始完了前に届いた出来事を落とさないよう、記録と今の状態は反映時点で読む。
                applier.apply(move |s| {
                    finish_start(s, generation, Ok(()));
                    let (recent, counts) = snapshot_of(id);
                    apply_snapshot(s, generation, recent, counts, Some(read_current()));
                });
            }
            Err(e) => {
                let failure = match e {
                    AppLifecycleError::Unsupported(_) => StartFailure::Unsupported,
                    AppLifecycleError::Internal(_) => StartFailure::Failed,
                };
                applier.apply(move |s| finish_start(s, generation, Err(failure)));
            }
        }
    }

    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("app_lifecycle", release_mount);
        let id = applier.mount_id();
        // 1. 照合: 停止・世代違いの購読を畳む（契約表 2・10）。
        let stale = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.entry(id).or_default();
            let drop_it = e
                .sub
                .as_ref()
                .is_some_and(|s| state.phase == Phase::Idle || s.generation != state.generation);
            if drop_it { e.sub.take() } else { None }
        });
        if let Some(sub) = stale {
            crate::web::unsubscribe(sub.sub_id);
        }
        // 2. 初回: 対応状況と今の状態を読む。
        let init_sent = ENTRIES.with(|m| m.borrow().get(&id).is_some_and(|e| e.init_sent));
        if take_init(state) && !init_sent {
            ENTRIES.with(|m| m.borrow_mut().entry(id).or_default().init_sent = true);
            let support = support_view(crate::web::support());
            let current = read_current();
            applier.apply(move |s| apply_init(s, support, current));
        }
        // 3. 開始: 同じ世代で二重に登録しない。
        if let Some(generation) = take_start(state) {
            let has_sub = ENTRIES.with(|m| {
                m.borrow()
                    .get(&id)
                    .and_then(|e| e.sub.as_ref())
                    .is_some_and(|s| s.generation == generation)
            });
            if !has_sub {
                do_start(applier, id, generation);
            }
        }
    }

    fn release_mount(mount_id: u64) {
        let sub = ENTRIES
            .with(|m| m.borrow_mut().remove(&mount_id))
            .and_then(|e| e.sub);
        if let Some(sub) = sub {
            crate::web::unsubscribe(sub.sub_id);
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。マウントごとに
/// [`crate::web`] の購読を 1 本持ち、停止・世代違い・マウント破棄で外す。
#[cfg(target_arch = "wasm32")]
pub fn app_lifecycle_show_effect(
    state: &AppLifecycleShowState,
    applier: &fandhe_platform_web::Applier<AppLifecycleShowState>,
) {
    register_teardown();
    web_screen::effect(state, applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use fandhe_core::screens::app_lifecycle_show::{Outcome, RUNTIME_FAILED_TEXT, start, stop};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    /// 起床しないだけの口（受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    struct FakeGuard(Arc<AtomicUsize>);
    impl SubscriptionGuard for FakeGuard {}
    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Fake {
        support: EventSupport,
        fail: Option<AppLifecycleError>,
        read_fails: bool,
        cb: Mutex<Option<OnSignal>>,
        drops: Arc<AtomicUsize>,
        starts: AtomicUsize,
    }
    impl Fake {
        fn new() -> Self {
            Fake {
                support: EventSupport {
                    events: [true; 7],
                    active: true,
                    visible: false,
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
    impl AppLifecycle for Fake {
        fn support(&self) -> EventSupport {
            self.support
        }
        fn start(
            &self,
            on_signal: OnSignal,
        ) -> Result<Box<dyn SubscriptionGuard>, AppLifecycleError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            match &self.fail {
                Some(AppLifecycleError::Unsupported(n)) => Err(AppLifecycleError::Unsupported(n)),
                Some(_) => Err(AppLifecycleError::Internal("app_lifecycle start")),
                None => {
                    *lock(&self.cb) = Some(on_signal);
                    Ok(Box::new(FakeGuard(self.drops.clone())))
                }
            }
        }
        fn read_current(&self) -> Result<CurrentState, AppLifecycleError> {
            if self.read_fails {
                return Err(AppLifecycleError::Internal("app_lifecycle read"));
            }
            Ok(CurrentState {
                active: Some(ActiveState::Active),
                visible: None,
            })
        }
    }

    struct Env {
        active: Mutex<Option<ActiveSubscription>>,
        fake: Fake,
        state: AppLifecycleShowState,
        sender: Sender,
        rx: mpsc::Receiver<fandhe_runtime::Completion<AppLifecycleShowState>>,
    }
    impl Env {
        fn new(fake: Fake) -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                active: Mutex::new(None),
                fake,
                state: AppLifecycleShowState::default(),
                sender: CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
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

    /// 登録表の画面破棄・終了処理が、停止ボタンや次の `drive` を待たずに [`ACTIVE`] の購読を外す（#934）。
    /// [`ACTIVE`] を触るのはこの試験だけ（ほかは `Env::active` を使う）。
    #[test]
    fn teardown_releases_active_subscription() {
        let mut e = Env::new(Fake::new());
        let receive = |e: &mut Env| {
            drive(&e.state, &e.sender, &ACTIVE, &e.fake);
            start(&mut e.state);
            drive(&e.state, &e.sender, &ACTIVE, &e.fake);
            assert!(lock(&ACTIVE).is_some());
        };
        register_teardown();
        receive(&mut e);
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(e.drops(), 1);
        assert!(lock(&ACTIVE).is_none());

        let mut e = Env::new(Fake::new());
        receive(&mut e);
        fandhe_runtime::teardown::run_exit();
        assert_eq!(e.drops(), 1);
        assert!(lock(&ACTIVE).is_none());
    }

    #[test]
    fn init_reads_support_and_current() {
        let mut e = Env::new(Fake::new());
        e.tick();
        assert!(e.state.support.is_some());
        assert_eq!(e.state.current.active, ActiveView::Active);
        assert_eq!(e.state.current.visible, VisibleView::NotAvailable);
    }

    #[test]
    fn start_failure_leaves_nothing() {
        let mut fake = Fake::new();
        fake.fail = Some(AppLifecycleError::Internal("x"));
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
        fake.fail = Some(AppLifecycleError::Unsupported("app_lifecycle"));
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
        e.fake.signal(Signal::Event(LifecycleEvent::Hidden));
        e.fake.signal(Signal::Event(LifecycleEvent::Shown));
        e.fake.signal(Signal::Event(LifecycleEvent::Deactivated));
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
                (3, EventKind::Deactivated),
                (2, EventKind::Shown),
                (1, EventKind::Hidden)
            ]
        );
        assert_eq!(e.state.counts[EventKind::Deactivated.index()], 1);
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
            fandhe_core::screens::app_lifecycle_show::error_text(&e.state),
            RUNTIME_FAILED_TEXT
        );
    }

    #[test]
    fn read_failure_is_reported_as_read_failed() {
        let mut fake = Fake::new();
        fake.read_fails = true;
        let mut e = Env::new(fake);
        e.tick();
        assert_eq!(e.state.current.active, ActiveView::ReadFailed);
        assert_eq!(e.state.current.visible, VisibleView::NotAvailable);
    }

    #[test]
    fn stale_generation_subscription_is_stopped() {
        let mut e = Env::receiving(Fake::new());
        // 画面が作り直された（Idle の初期 state）。
        e.state = AppLifecycleShowState::default();
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(lock(&e.active).is_none());
    }

    #[test]
    fn kind_covers_all_events() {
        for (i, e) in crate::contract::ALL_EVENTS.iter().enumerate() {
            assert_eq!(kind_from_device(*e).index(), i);
        }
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
}

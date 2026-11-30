//! Phase 11 の拡充ループ（親 #125）型サンプル「無操作時間の検知」（Issue #631）の effect ドライバ。
//! `crate::contract::UserIdle` を 1 秒間隔で UI スレッドから同期 pull し、
//! `fandhe_core::screens::user_idle_show`（端末依存ゼロ）へ結果を `CompletionSender` 経由で渡す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、`app::EffectFn` 参照）。契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_user_idle`] の cfg 分岐が全対象 OS の最終形。macOS は `macos`、Windows は
//! `windows` が `implementation()` を持つ。iOS・Android は OS 全体の値を返す公開 API が
//! 無く対応表で `no` のため、fallback の `UnsupportedUserIdle`（常に `Unsupported`）が受け持ち、
//! 専用のスタブモジュールは置かない。Web（`web.rs`、#1507 で `fandhe-web-dom` から移した）でも wasm32 の
//! [`platform_user_idle`] は `UnsupportedUserIdle` のまま（経過秒は取れない）で、Web の値は
//! `platform_web_user_idle()` で読む。DOM 出力の画面用に同名の wasm32 版 `user_idle_show_effect`
//! （`fandhe_platform_web::Applier` を受け取る）を持ち、native の 1 秒間隔の pull（`Instant`）は wasm32 では外す。
//! ダミーの成功実装へは倒さない。
//!
//! # 再描画の予約（契約表 4）
//!
//! - 間隔未満・結果が前回と同じ・読み取り成功・一時失敗: どれも次回読み取り時刻に再描画を予約する
//!   （入力が無いと egui が描画せず、pull が止まるため）
//! - 非対応（`Unsupported`）だけは予約しない。恒久的で回復しないため

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use crate::contract::READ_INTERVAL;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::contract::UnsupportedUserIdle;
use crate::contract::{ScreenLock, UserIdle, UserPresence, WebIdleReading};
#[cfg(not(target_arch = "wasm32"))]
use crate::error::UserIdleError;
use crate::web::Failure;
use fandhe_core::screens::user_idle_show::{
    ReadFailure, ScreenLockView, UserIdleShowState, UserPresenceView, WebRequestKind,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::user_idle_show::{apply_read, elapsed_secs};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 直近の読み取り時刻（単調時計）。
/// ponytail: プロセス内 1 画面前提のグローバル。複数 Context が要るなら Context 単位へ移す。
#[cfg(not(target_arch = "wasm32"))]
static LAST_READ: Mutex<Option<Instant>> = Mutex::new(None);

/// 現在のプラットフォームに応じた `UserIdle` 実装を返す（状態を持たないため呼び出しごとに構築）。
pub fn platform_user_idle() -> Box<dyn UserIdle> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(UnsupportedUserIdle)
    }
}

/// wasm32 の同期の入口（`contract` の「Web（wasm32）」）。在席状態と画面ロックを読む。経過秒は
/// [`platform_user_idle`] でも取れない（常に `Unsupported`）。
#[cfg(target_arch = "wasm32")]
pub fn platform_web_user_idle() -> crate::WebUserIdle {
    crate::WebUserIdle
}

/// 読み取りの失敗を画面用の理由へ写す。画面へは固定文言のみ（OS の生コードは出さない、
/// security.md A09）。
#[cfg(not(target_arch = "wasm32"))]
fn to_failure(e: UserIdleError) -> ReadFailure {
    match e {
        UserIdleError::Unsupported => ReadFailure::Unsupported,
        UserIdleError::PermissionDenied => ReadFailure::PermissionDenied,
        other => ReadFailure::Failed(other.to_string()),
    }
}

/// 現在の画面状態が `result` と同じ内容か（同じなら送らない）。
#[cfg(not(target_arch = "wasm32"))]
fn unchanged(state: &UserIdleShowState, result: &Result<Duration, ReadFailure>) -> bool {
    let mut probe = state.clone();
    apply_read(&mut probe, result.clone());
    probe.view == state.view
}

/// 1 回分の処理。戻り値は予約した再描画の遅延（テスト用。予約しなければ `None`）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &UserIdleShowState,
    sender: &CompletionSender<UserIdleShowState>,
    idle: &dyn UserIdle,
    now: Instant,
    last: &mut Option<Instant>,
) -> Option<Duration> {
    // 非対応が確定済みなら間隔判定より先に止める（再描画・再読み取りを予約しない）。
    if matches!(
        state.view,
        fandhe_core::screens::user_idle_show::IdleView::Unsupported
    ) {
        return None;
    }
    if let Some(prev) = *last {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < READ_INTERVAL {
            let remaining = READ_INTERVAL - elapsed;
            sender.request_repaint_after(remaining);
            return Some(remaining);
        }
    }
    *last = Some(now);

    let result = idle.idle_for().map_err(to_failure);
    // 経過秒は 1 秒未満の差を捨てた秒で比べる（同じ秒なら送らない）。
    let same_secs = matches!((&result, elapsed_secs(state)), (Ok(d), Some(s)) if d.as_secs() == s);
    if !same_secs && !unchanged(state, &result) {
        // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
        let r = result.clone();
        let _ = sender.send(Box::new(move |s: &mut UserIdleShowState| apply_read(s, r)));
    }
    if matches!(result, Err(ReadFailure::Unsupported)) {
        return None;
    }
    sender.request_repaint_after(READ_INTERVAL);
    Some(READ_INTERVAL)
}

/// `registry.rs` の `effect` 区画から `user_idle_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn user_idle_show_effect(
    state: &UserIdleShowState,
    sender: &CompletionSender<UserIdleShowState>,
) {
    let mut last = LAST_READ
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    drive(
        state,
        sender,
        platform_user_idle().as_ref(),
        Instant::now(),
        &mut last,
    );
}

// ---- Web（wasm32）の DOM 出力の画面 ---------------------------------------------------------

/// 開始失敗の固定文言（core の `error_text` が「失敗しました: 」を前に付ける）。
const FAILED_START: &str = "離席検知の開始";
/// 開始の時間切れの固定文言。
const FAILED_TIMEOUT: &str = "離席検知の開始（時間切れ）";
/// 状態が読めなかったときの固定文言。
const FAILED_READ: &str = "在席状態の読み取り";

/// Web の失敗を画面用の理由へ写す。種類ごとに固定文言（例外の `message` は出さない、security.md A09）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn failure_view(f: Failure) -> ReadFailure {
    match f {
        Failure::Unsupported => ReadFailure::Unsupported,
        Failure::PermissionDenied => ReadFailure::PermissionDenied,
        Failure::Start => ReadFailure::Failed(FAILED_START.to_string()),
        Failure::Timeout => ReadFailure::Failed(FAILED_TIMEOUT.to_string()),
        Failure::Read => ReadFailure::Failed(FAILED_READ.to_string()),
    }
}

/// Web の値を表示用へ写す。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn reading_view(r: WebIdleReading) -> fandhe_core::screens::user_idle_show::WebIdleReading {
    fandhe_core::screens::user_idle_show::WebIdleReading {
        user: match r.user {
            UserPresence::Active => UserPresenceView::Active,
            UserPresence::Idle => UserPresenceView::Idle,
        },
        screen: match r.screen {
            ScreenLock::Locked => ScreenLockView::Locked,
            ScreenLock::Unlocked => ScreenLockView::Unlocked,
        },
    }
}

/// effect が 1 回の再描画で取る動作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
enum Action {
    /// 世代と種別で新規に開始する（既存の検知は先に畳む）。
    Start(u64, WebRequestKind),
    /// 何もしない（実行中。再描画ループを防ぐ）。
    Keep,
    /// 検知を畳む。
    Stop,
}

/// effect の判断。`watching_gen` は `Watching` のときだけ現在の世代。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn decide(
    pending: Option<(u64, WebRequestKind)>,
    watching_gen: Option<u64>,
    entry_session: Option<u64>,
) -> Action {
    if let Some((generation, kind)) = pending {
        return if entry_session == Some(generation) {
            Action::Keep
        } else {
            Action::Start(generation, kind)
        };
    }
    match watching_gen {
        Some(g) if entry_session == Some(g) => Action::Keep,
        _ => Action::Stop,
    }
}

/// 検知中の値の変化を反映する。検知中のまま値だけが変わったら `true`（ボタンは出ず、effect の照合も変わらないため
/// 文だけを書き換えてよい、#844）。許可待ち・再開待ちからの確定は `false` で全再構築し、effect に観測させる。
#[cfg(any(target_arch = "wasm32", test))]
fn apply_change(
    s: &mut fandhe_core::screens::user_idle_show::UserIdleShowState,
    generation: u64,
    r: fandhe_core::screens::user_idle_show::WebIdleReading,
) -> bool {
    use fandhe_core::screens::user_idle_show::{IdleView, apply_web_change};
    let was = matches!(s.view, IdleView::Watching(_));
    apply_web_change(s, generation, r);
    was && matches!(s.view, IdleView::Watching(_))
}

/// DOM 出力の画面の `p`（状態・経過・在席・画面ロック・失敗・注記の 6 行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::user_idle_show::UserIdleShowState) -> Vec<String> {
    use fandhe_core::screens::user_idle_show::{
        NOTE, elapsed_text, error_text, presence_text, screen_lock_text, status_text,
    };
    vec![
        status_text(s),
        elapsed_text(s),
        presence_text(s),
        screen_lock_text(s),
        error_text(s),
        NOTE.to_string(),
    ]
}

#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_core::screens::user_idle_show::{
        IdleView, UserIdleShowState, WebRequestKind, finish_request, pause_web, pending_request,
        resume_web,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use wasm_bindgen::prelude::*;

    use super::{
        Action, FAILED_START, apply_change, decide, failure_view, paragraphs, reading_view,
    };
    use crate::web::{self, Notice};

    type State = UserIdleShowState;

    /// マウントごとの状態。検知は [`crate::web`] の 1 本を世代ごとに開き直す。
    struct Entry {
        /// 動作中の要求の世代。
        session: Option<u64>,
        /// その世代の検知の id。
        sub: Option<u64>,
        lifecycle_registered: bool,
        on_pagehide: Closure<dyn FnMut(web_sys::Event)>,
        on_pageshow: Closure<dyn FnMut(web_sys::Event)>,
    }

    thread_local! {
        /// マウントごとの状態（wasm32 は単一スレッド）。
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 既存の Entry にだけ作用する。破棄済みマウントでは `None`（再生成して漏らさない）。
    fn with<R>(id: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|m| m.borrow_mut().get_mut(&id).map(f))
    }

    /// 検知を閉じて世代を外す（冪等）。
    fn teardown(id: u64) {
        if let Some(Some(sub)) = with(id, |e| {
            e.session = None;
            e.sub.take()
        }) {
            web::stop(sub);
        }
    }

    fn new_entry(applier: &Applier<State>, id: u64) -> Entry {
        let on_pagehide = {
            let applier = applier.clone();
            Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                if !ev.is_trusted() {
                    return;
                }
                applier.apply(pause_web);
                teardown(id);
            })
        };
        let on_pageshow = {
            let applier = applier.clone();
            Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                let persisted = ev
                    .dyn_ref::<web_sys::PageTransitionEvent>()
                    .is_some_and(|e| e.persisted());
                if ev.is_trusted() && persisted {
                    applier.apply(resume_web);
                }
            })
        };
        Entry {
            session: None,
            sub: None,
            lifecycle_registered: false,
            on_pagehide,
            on_pageshow,
        }
    }

    /// window の pagehide / pageshow を 1 マウントにつき 1 度だけ登録する。失敗時は付けた分を外す。
    fn install_lifecycle(id: u64) -> bool {
        let Some(w) = web_sys::window() else {
            return false;
        };
        with(id, |e| {
            if e.lifecycle_registered {
                return true;
            }
            if w.add_event_listener_with_callback(
                "pagehide",
                e.on_pagehide.as_ref().unchecked_ref(),
            )
            .is_err()
            {
                return false;
            }
            if w.add_event_listener_with_callback(
                "pageshow",
                e.on_pageshow.as_ref().unchecked_ref(),
            )
            .is_err()
            {
                let _ = w.remove_event_listener_with_callback(
                    "pagehide",
                    e.on_pagehide.as_ref().unchecked_ref(),
                );
                return false;
            }
            e.lifecycle_registered = true;
            true
        })
        .unwrap_or(false)
    }

    fn on_notice(applier: &Applier<State>, id: u64, generation: u64, sub: u64, notice: Notice) {
        // 現在の世代の検知か（世代の進んだ・破棄済みマウントへの通知は捨てる）。
        let current = is_live(id)
            && with(id, |e| e.session == Some(generation) && e.sub == Some(sub)).unwrap_or(false);
        if !current {
            return;
        }
        match notice {
            Notice::Started(r) => {
                let r = reading_view(r);
                applier.apply(move |s| finish_request(s, generation, Ok(r)));
            }
            Notice::Changed(r) => {
                let r = reading_view(r);
                // 検知中の値の変化は全再構築せず文だけを書き換える（#844。他の機能と同じ経路に揃える。
                // 検知中の画面はボタンを出さないため、click の取りこぼしはこの機能では起きない）。
                let keep = Rc::new(std::cell::Cell::new(false));
                let set = Rc::clone(&keep);
                applier.apply_in_place(
                    move |s| set.set(apply_change(s, generation, r)),
                    move |root, s| {
                        keep.get() && fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                    },
                );
            }
            Notice::Failed(f) => {
                // 検知は web 側で閉じている。状態の確定を通知より先に行う（契約表 2・3）。
                with(id, |e| {
                    e.session = None;
                    e.sub = None;
                });
                let f = failure_view(f);
                applier.apply(move |s| finish_request(s, generation, Err(f)));
            }
        }
    }

    fn start(applier: &Applier<State>, id: u64, generation: u64, kind: WebRequestKind) {
        let on: Rc<dyn Fn(u64, Notice)> = {
            let applier = applier.clone();
            Rc::new(move |sub, n| on_notice(&applier, id, generation, sub, n))
        };
        // 開いてから id を記録し、その後で始める（同期に届く失敗も照合できるように）。
        // しきい値は表示の文言（「60 秒以上操作なし」）と同じ画面の値を渡す。
        let sub = web::open(on, fandhe_core::screens::user_idle_show::IDLE_THRESHOLD);
        if with(id, |e| e.sub = Some(sub)).is_none() {
            web::stop(sub);
            return;
        }
        web::begin(sub, kind == WebRequestKind::Permission);
    }

    /// `mount_with_effect` へ渡す effect。実行中は `Keep` で何もしない（再描画ループ防止）。
    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("user_idle", release_mount);
        let id = applier.mount_id();
        let pending = pending_request(state);
        let watching_gen = matches!(state.view, IdleView::Watching(_)).then_some(state.generation);
        let session = ENTRIES.with(|m| {
            m.borrow_mut()
                .entry(id)
                .or_insert_with(|| new_entry(applier, id))
                .session
        });
        match decide(pending, watching_gen, session) {
            Action::Keep => {}
            Action::Stop => teardown(id),
            Action::Start(generation, kind) => {
                teardown(id);
                with(id, |e| e.session = Some(generation));
                if !install_lifecycle(id) {
                    teardown(id);
                    let f = super::ReadFailure::Failed(FAILED_START.to_string());
                    applier.apply(move |s| finish_request(s, generation, Err(f)));
                    return;
                }
                start(applier, id, generation, kind);
            }
        }
    }

    fn release_mount(mount_id: u64) {
        let Some(entry) = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id)) else {
            return;
        };
        if let Some(sub) = entry.sub {
            web::stop(sub);
        }
        if entry.lifecycle_registered
            && let Some(w) = web_sys::window()
        {
            let _ = w.remove_event_listener_with_callback(
                "pagehide",
                entry.on_pagehide.as_ref().unchecked_ref(),
            );
            let _ = w.remove_event_listener_with_callback(
                "pageshow",
                entry.on_pageshow.as_ref().unchecked_ref(),
            );
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。`pending_request` を観測して
/// [`crate::web`] の検知をマウントごとに 1 本開き、結果を `finish_request` / `apply_web_change` で返す。
/// `pagehide` で一時停止し、`pageshow`（`persisted`）で許可を求めずに開始し直す。
#[cfg(target_arch = "wasm32")]
pub fn user_idle_show_effect(
    state: &UserIdleShowState,
    applier: &fandhe_platform_web::Applier<UserIdleShowState>,
) {
    web_screen::effect(state, applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// 検知中の値の変化を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（#844）。
    /// 再開待ちからの確定は文だけにしない（effect が検知中を観測する）。
    #[test]
    fn change_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::user_idle_show::{
            IdleView, ScreenLockView, UserIdleShowState, UserPresenceView, WebIdleReading,
            current_screen,
        };
        let reading = |user| WebIdleReading {
            user,
            screen: ScreenLockView::Unlocked,
        };
        let mut before = UserIdleShowState {
            view: IdleView::Resuming,
            ..Default::default()
        };
        let g = before.generation;
        assert!(!apply_change(
            &mut before,
            g,
            reading(UserPresenceView::Active)
        ));
        let mut after = before.clone();
        assert!(apply_change(&mut after, g, reading(UserPresenceView::Idle)));
        let texts = paragraphs(&after);
        assert_ne!(texts, paragraphs(&before));
        let shown = render_headless(&current_screen(&before), &before);
        let mut patched = vec![shown[0].clone()];
        patched.extend(texts.iter().cloned());
        patched.extend(shown.into_iter().skip(1 + texts.len()));
        assert_eq!(render_headless(&current_screen(&after), &after), patched);
    }

    #[test]
    fn failure_view_is_fixed_text() {
        assert_eq!(failure_view(Failure::Unsupported), ReadFailure::Unsupported);
        assert_eq!(
            failure_view(Failure::PermissionDenied),
            ReadFailure::PermissionDenied
        );
        for (f, t) in [
            (Failure::Start, FAILED_START),
            (Failure::Timeout, FAILED_TIMEOUT),
            (Failure::Read, FAILED_READ),
        ] {
            assert_eq!(failure_view(f), ReadFailure::Failed(t.to_string()));
        }
    }

    #[test]
    fn decide_starts_once_per_generation() {
        let p = WebRequestKind::Permission;
        assert_eq!(decide(Some((1, p)), None, None), Action::Start(1, p));
        assert_eq!(decide(Some((1, p)), None, Some(1)), Action::Keep);
        assert_eq!(decide(Some((2, p)), None, Some(1)), Action::Start(2, p));
        assert_eq!(
            decide(Some((3, WebRequestKind::Resume)), None, Some(2)),
            Action::Start(3, WebRequestKind::Resume)
        );
    }

    #[test]
    fn decide_watching_and_idle_states() {
        assert_eq!(decide(None, Some(4), Some(4)), Action::Keep);
        assert_eq!(decide(None, Some(5), Some(4)), Action::Stop);
        assert_eq!(decide(None, Some(5), None), Action::Stop);
        // Paused・PermissionDenied・Unsupported・Failed・AwaitingRequest は pending も watching も無い。
        assert_eq!(decide(None, None, Some(4)), Action::Stop);
        assert_eq!(decide(None, None, None), Action::Stop);
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use fandhe_core::screens::user_idle_show::IdleView;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Mock {
        count: AtomicUsize,
        f: Box<dyn Fn() -> Result<Duration, UserIdleError> + Send + Sync>,
    }

    impl UserIdle for Mock {
        fn idle_for(&self) -> Result<Duration, UserIdleError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            (self.f)()
        }
    }

    fn mock(f: impl Fn() -> Result<Duration, UserIdleError> + Send + Sync + 'static) -> Mock {
        Mock {
            count: AtomicUsize::new(0),
            f: Box::new(f),
        }
    }

    fn channel() -> (
        CompletionSender<UserIdleShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<UserIdleShowState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn apply(
        rx: &std::sync::mpsc::Receiver<fandhe_runtime::Completion<UserIdleShowState>>,
    ) -> UserIdleShowState {
        let mut s = UserIdleShowState::default();
        (rx.recv().expect("完了が送られる"))(&mut s);
        s
    }

    #[test]
    fn first_read_sends_and_schedules() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(Duration::from_secs(3)));
        let mut last = None;
        let d = drive(
            &UserIdleShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        assert_eq!(d, Some(READ_INTERVAL));
        assert_eq!(apply(&rx).view, IdleView::Elapsed(3));
    }

    #[test]
    fn within_interval_does_not_read_but_schedules_remaining() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(Duration::from_secs(3)));
        let t0 = Instant::now();
        let mut last = Some(t0);
        let d = drive(
            &UserIdleShowState::default(),
            &sender,
            &ps,
            t0 + Duration::from_millis(400),
            &mut last,
        );
        assert_eq!(d, Some(Duration::from_millis(600)));
        assert_eq!(ps.count.load(Ordering::SeqCst), 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn same_second_is_not_sent_but_repaint_is_scheduled() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(Duration::from_millis(3400)));
        let mut state = UserIdleShowState::default();
        apply_read(&mut state, Ok(Duration::from_secs(3)));
        let mut last = None;
        let d = drive(&state, &sender, &ps, Instant::now(), &mut last);
        assert_eq!(d, Some(READ_INTERVAL));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn unsupported_sends_and_stops_repaint() {
        let (sender, rx) = channel();
        let ps = mock(|| Err(UserIdleError::Unsupported));
        let mut last = None;
        let d = drive(
            &UserIdleShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        assert_eq!(d, None);
        assert_eq!(apply(&rx).view, IdleView::Unsupported);
    }

    #[test]
    fn unsupported_state_stops_before_interval_check() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(Duration::from_secs(1)));
        let mut state = UserIdleShowState::default();
        apply_read(&mut state, Err(ReadFailure::Unsupported));
        let t0 = Instant::now();
        let mut last = Some(t0);
        let d = drive(
            &state,
            &sender,
            &ps,
            t0 + Duration::from_millis(400),
            &mut last,
        );
        assert_eq!(d, None);
        assert_eq!(ps.count.load(Ordering::SeqCst), 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn internal_error_sends_failed_and_keeps_polling() {
        let (sender, rx) = channel();
        let ps = mock(|| Err(UserIdleError::Internal));
        let mut last = None;
        let d = drive(
            &UserIdleShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        assert_eq!(d, Some(READ_INTERVAL));
        assert!(matches!(apply(&rx).view, IdleView::Failed(_)));
    }

    #[test]
    fn permission_denied_is_not_shown_as_active() {
        let (sender, rx) = channel();
        let ps = mock(|| Err(UserIdleError::PermissionDenied));
        let mut last = None;
        drive(
            &UserIdleShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        let s = apply(&rx);
        assert_eq!(s.view, IdleView::PermissionDenied);
        assert_eq!(
            fandhe_core::screens::user_idle_show::presence_text(&s),
            "在席: 判定できません"
        );
    }

    #[test]
    fn success_then_failure_drops_previous_value() {
        let (sender, rx) = channel();
        let ps = mock(|| Err(UserIdleError::Internal));
        let mut state = UserIdleShowState::default();
        apply_read(&mut state, Ok(Duration::from_secs(5)));
        let mut last = None;
        drive(&state, &sender, &ps, Instant::now(), &mut last);
        (rx.recv().expect("完了が送られる"))(&mut state);
        assert_eq!(elapsed_secs(&state), None);
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn fallback_platform_is_unsupported() {
        assert!(matches!(
            platform_user_idle().idle_for(),
            Err(UserIdleError::Unsupported)
        ));
    }
}

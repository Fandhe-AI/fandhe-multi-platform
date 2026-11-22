//! Phase 11（親 #127）型サンプル「ウィンドウ管理」（Issue #636）の effect ドライバ。
//! `fandhe_core::screens::window_management_show`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::WindowManager` で位置・大きさ・最前面の変更を依頼して、
//! 毎フレーム読み戻した実際の状態が目標に一致したら成功として `CompletionSender` 経由で返す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`app::EffectFn` 参照）。
//! 契約（依頼と完了の分離・全画面中の拒否・エラー種別・守る範囲）の SSOT は
//! `contract` のモジュール doc。
//!
//! Web（wasm32）は `web.rs` の `WebWindowManager`（#638。#1485 で `fandhe-web-dom` から移した）を返す。
//! wasm32 の画面 effect は DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、毎フレームの
//! 描画ループが無いため、確認待ちと平常時の読み直しを `web.rs` の `setTimeout` で刻み、期限は `performance.now()` で測る
//! （`std::time::Instant` は wasm32 で panic するため、下の `drive` は native に限る）。判定（`plan`・`reached`・`confirm_step`）と写像（`observed_from`・`to_failure`）は共有する。
//!
//! # 実装
//!
//! 書き込みと viewport 情報の読み戻しは描画層の口（`HostView::request_window` / `window_state`、
//! Issue #1326）で行う（[`ViewportWindowManager`]）。その口に無い「最前面の読み戻し」と「今いる画面の
//! 作業領域」だけを OS 別の [`NativeReads`] が読む（macOS は `macos.rs`、
//! Windows は `windows.rs`）。
//! [`platform_window_management`] は全 OS の最終形で、後続の子は触らない。iOS・Android は対応表で `n-a` のため
//! `UnsupportedWindowManager` 固定。
//!
//! # スレッド・再描画
//!
//! デスクトップは UI スレッド（egui の update ループ）、Web は JS のメインスレッド（effect と `setTimeout`）で同期に呼び、ワーカーは作らない。
//! 確認待ち中は [`request_slot::POLL_INTERVAL`] で次フレームを予約する（契約表 4）。平常時は
//! 外部変化（ドラッグ・外部からの最前面変更）を拾うため 1 秒後の読み直しだけを予約し、
//! 再描画ループは作らない。座標・画面の大きさはログへ出さない。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
use crate::contract::UnsupportedWindowManager;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use crate::contract::WindowFrame;
use crate::contract::{WindowManager, WindowOp, WindowSnapshot, WindowSupport, reached};
use crate::error::WindowManagementError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::window_management_show::WindowPhase;
use fandhe_core::screens::window_management_show::{
    CONFIRM_TIMEOUT_SECS, DEFAULT_INNER_SIZE, NOT_APPLIED_REASON, UNREADABLE_REASON, WindowAction,
    WindowFailure, WindowManagementState, WindowObserved, WindowSupportView, apply_observed,
    apply_support, finish, mark_applying, take_request,
};
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use fandhe_runtime::{WindowCommand, WindowRect, WindowState};

use fandhe_runtime::CompletionSender;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::request_slot;

/// 平常時に外部変化を読み直す間隔。
#[cfg(not(target_arch = "wasm32"))]
const IDLE_REFRESH: Duration = Duration::from_secs(1);

/// egui の viewport 情報に無い 2 つの読み取り（OS 別実装）。Windows は #637 が実装するまで使われない。
#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) trait NativeReads: Send + Sync {
    /// ウィンドウが最前面か。読めなければ `None`。
    fn always_on_top(&self) -> Option<bool>;
    /// 今いる画面の作業領域（左上原点・egui point）。読めなければ `None`。
    fn work_area(&self, window: &WindowState) -> Option<WindowFrame>;
}

/// 描画層の口（`HostView`）で変更し、`window_state` と [`NativeReads`] で読み戻す実装。
/// `WindowManager` は `Send + Sync` を要求するため `&dyn HostView` ではなく `CompletionSender` を持ち、
/// 呼ぶたびに `host_view()` を引く。
#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct ViewportWindowManager<'a, S, R: NativeReads> {
    pub(crate) sender: &'a CompletionSender<S>,
    pub(crate) reads: R,
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn frame_from_rect(r: WindowRect) -> WindowFrame {
    WindowFrame {
        x: f64::from(r.x),
        y: f64::from(r.y),
        width: f64::from(r.width),
        height: f64::from(r.height),
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl<S, R: NativeReads> WindowManager for ViewportWindowManager<'_, S, R> {
    fn support(&self) -> WindowSupport {
        WindowSupport {
            move_resize: true,
            always_on_top: true,
        }
    }

    fn snapshot(&self) -> WindowSnapshot {
        let w = self.sender.host_view().window_state();
        // 最小化中は位置・大きさが実際と食い違うため読めない扱いにする。
        let readable = w.minimized != Some(true);
        WindowSnapshot {
            outer: w.outer.filter(|_| readable).map(frame_from_rect),
            inner: w.inner.filter(|_| readable).map(frame_from_rect),
            always_on_top: self.reads.always_on_top(),
            fullscreen: w.fullscreen,
        }
    }

    fn target(&self) -> Result<WindowFrame, WindowManagementError> {
        self.reads
            .work_area(&self.sender.host_view().window_state())
            .ok_or(WindowManagementError::Internal(
                "window-management work area",
            ))
    }

    fn request(&self, op: WindowOp) -> Result<(), WindowManagementError> {
        // OS へ渡す前に有限性と正の大きさを検査する（A03）。
        let cmd = match op {
            WindowOp::MoveTo { x, y } if x.is_finite() && y.is_finite() => {
                WindowCommand::OuterPosition {
                    x: x as f32,
                    y: y as f32,
                }
            }
            WindowOp::ResizeInner { width, height }
                if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 =>
            {
                WindowCommand::InnerSize {
                    width: width as f32,
                    height: height as f32,
                }
            }
            WindowOp::SetAlwaysOnTop(on) => WindowCommand::AlwaysOnTop(on),
            _ => return Err(WindowManagementError::Internal("window-management input")),
        };
        self.sender.host_view().request_window(cmd);
        Ok(())
    }
}

/// 現在のプラットフォームに応じた `WindowManager` 実装を返す。全 OS の最終形（後続の子は触らない）。
/// iOS・Android は対応表で `n-a`。Web は `web.rs` の `WebWindowManager`（#638、#1485）。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(unused_variables)
)]
pub fn platform_window_management<S>(sender: &CompletionSender<S>) -> Box<dyn WindowManager + '_> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation(sender)
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation(sender)
    }
    #[cfg(target_arch = "wasm32")]
    {
        Box::new(crate::web::WebWindowManager)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
    {
        Box::new(UnsupportedWindowManager)
    }
}

/// 確認が確定した結果（`finish` へ渡す値）。`RequestSlot` に置いて `poll_and_finish` で画面へ返す。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct Outcome {
    generation: u64,
    result: Result<(), WindowFailure>,
    observed: WindowObserved,
}

/// 要求の追跡（採番・結果・完了処理）は共通部品 `RequestSlot` / `poll_and_finish` に任せる。
/// 本機能は OS が結果を push しないため、毎フレームの読み戻しが目標に一致するか期限が来た時点で
/// 自分で `deliver` する。
#[cfg(not(target_arch = "wasm32"))]
static SLOT: request_slot::RequestSlot<Outcome> = request_slot::RequestSlot::new();

/// 読み戻しと期限判定に要る確認条件（`SLOT` の要求 id に紐づく）。
#[cfg(not(target_arch = "wasm32"))]
struct Watch {
    request_id: u64,
    generation: u64,
    op: WindowOp,
    started: Instant,
}

// ponytail: 1 プロセス 1 ウィンドウ前提の static。複数 Context を扱うなら `ctx.data` へ移す。
// 読み書きは UI スレッドからだけ。
#[cfg(not(target_arch = "wasm32"))]
static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

/// `WindowManagementError` を画面の失敗種別へ写す。`Unsupported` 以外は `Display` の文言のみを転送する
/// （OS のエラーコードを画面・ログへ出さない、security.md A09）。
fn to_failure(e: WindowManagementError) -> WindowFailure {
    match e {
        WindowManagementError::Unsupported => WindowFailure::Unsupported,
        other => WindowFailure::Failed(other.to_string()),
    }
}

fn observed_from(s: &WindowSnapshot) -> WindowObserved {
    WindowObserved {
        position: s.outer.map(|f| (f.x, f.y)),
        inner_size: s.inner.map(|f| (f.width, f.height)),
        always_on_top: s.always_on_top,
        fullscreen: s.fullscreen,
    }
}

fn support_view(s: WindowSupport) -> WindowSupportView {
    WindowSupportView {
        move_resize: Some(s.move_resize),
        always_on_top: Some(s.always_on_top),
        in_browser_tab: false,
    }
}

/// 画面の操作を依頼する `WindowOp` へ変換する（失敗は依頼を出さない理由）。
fn plan(
    action: WindowAction,
    support: WindowSupport,
    snap: &WindowSnapshot,
    mgr: &dyn WindowManager,
) -> Result<WindowOp, WindowFailure> {
    let supported = match action {
        WindowAction::SetAlwaysOnTop(_) => support.always_on_top,
        _ => support.move_resize,
    };
    if !supported {
        return Err(WindowFailure::Unsupported);
    }
    // 全画面中・全画面の状態が読めないときは OS へ依頼を出さない。
    match snap.fullscreen {
        Some(true) => return Err(WindowFailure::FullscreenRefused),
        Some(false) => {}
        None => return Err(WindowFailure::Failed(UNREADABLE_REASON.to_string())),
    }
    match action {
        WindowAction::MoveTopLeft => {
            let area = mgr.target().map_err(to_failure)?;
            Ok(WindowOp::MoveTo {
                x: area.x,
                y: area.y,
            })
        }
        WindowAction::ResetSize => Ok(WindowOp::ResizeInner {
            width: f64::from(DEFAULT_INNER_SIZE[0]),
            height: f64::from(DEFAULT_INNER_SIZE[1]),
        }),
        WindowAction::SetAlwaysOnTop(on) => Ok(WindowOp::SetAlwaysOnTop(on)),
    }
}

/// 期限の判定を一致の判定より先に行う確認待ちの 1 ステップ（native の `drive` と wasm32 の tick が共有する）。
/// 完了時刻が取れないため、期限後に確認できた変化は成功にせず失敗で確定する。`None` は続行。
fn confirm_step(
    elapsed: Duration,
    op: &WindowOp,
    snap: &WindowSnapshot,
) -> Option<Result<(), WindowFailure>> {
    if elapsed >= Duration::from_secs(CONFIRM_TIMEOUT_SECS) {
        return Some(Err(WindowFailure::Failed(NOT_APPLIED_REASON.to_string())));
    }
    reached(op, snap).then_some(Ok(()))
}

/// 1 フレーム分の処理（テストから実装と時刻を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &WindowManagementState,
    sender: &CompletionSender<WindowManagementState>,
    mgr: &dyn WindowManager,
    now: Instant,
) {
    let mut watch = WATCH.lock().unwrap_or_else(|p| p.into_inner());

    if let Some(req) = take_request(state) {
        let generation = req.generation;
        let snap = mgr.snapshot();
        let observed = observed_from(&snap);
        let outcome = plan(req.action, mgr.support(), &snap, mgr)
            .and_then(|op| mgr.request(op).map(|()| op).map_err(to_failure));
        match outcome {
            Err(failure) => {
                *watch = None;
                SLOT.reset();
                let _ = sender.send(Box::new(move |s: &mut WindowManagementState| {
                    finish(s, generation, Err(failure), observed);
                }));
            }
            Ok(op) => {
                *watch = Some(Watch {
                    request_id: SLOT.begin(),
                    generation,
                    op,
                    started: now,
                });
                let _ = sender.send(Box::new(mark_applying));
            }
        }
        return;
    }

    if let Some(w) = watch.as_ref() {
        if state.phase != WindowPhase::Applying || state.generation != w.generation {
            // 古い世代・完了済みの確認待ちは捨てる。
            *watch = None;
            SLOT.reset();
        } else {
            let snap = mgr.snapshot();
            // 期限後に確認できた変化は失敗で確定し、observed で実表示を反映する。
            let result = confirm_step(now.saturating_duration_since(w.started), &w.op, &snap);
            if let Some(result) = result {
                SLOT.deliver(
                    w.request_id,
                    Outcome {
                        generation: w.generation,
                        result,
                        observed: observed_from(&snap),
                    },
                );
                *watch = None;
            }
        }
    }
    drop(watch);

    // 確認待ちの再描画予約と、確定結果の画面反映（共通部品）。
    request_slot::poll_and_finish(
        &SLOT,
        sender,
        |_| {},
        |s: &mut WindowManagementState, o: Outcome| {
            finish(s, o.generation, o.result, o.observed);
            true
        },
    );
    if SLOT.snapshot().is_some() {
        return;
    }

    // 外部変化の追従。変化が無いときは送らない。
    if state.phase == WindowPhase::Idle {
        let observed = observed_from(&mgr.snapshot());
        if observed != state.observed {
            let _ = sender.send(Box::new(move |s: &mut WindowManagementState| {
                apply_observed(s, observed);
            }));
        }
        let support = support_view(mgr.support());
        if support != state.support {
            let _ = sender.send(Box::new(move |s: &mut WindowManagementState| {
                apply_support(s, support);
            }));
        }
        // ドラッグ・外部からの最前面変更を拾うため、1 秒後に読み直す（再描画ループにはしない）。
        sender.request_repaint_after(IDLE_REFRESH);
    }
}

/// `registry.rs` の `effect` 区画から `window_management_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn window_management_show_effect(
    state: &WindowManagementState,
    sender: &CompletionSender<WindowManagementState>,
) {
    drive(
        state,
        sender,
        platform_window_management(sender).as_ref(),
        Instant::now(),
    );
}

/// 画面へ渡す提供範囲。Web はブラウザのタブかどうかも出す。
#[cfg(target_arch = "wasm32")]
fn web_support_view((support, in_tab): (WindowSupport, bool)) -> WindowSupportView {
    WindowSupportView {
        in_browser_tab: in_tab,
        ..support_view(support)
    }
}

/// DOM 出力用（`fandhe-web-dom` の `demo.rs`）。マウント時の提供範囲と観測値を入れた初期状態
/// （DOM 出力の `mount` はボタン構成を組み直さないため、読んだ値で画面を作る）。
#[cfg(target_arch = "wasm32")]
pub fn web_initial_state() -> WindowManagementState {
    WindowManagementState {
        support: web_support_view(crate::web::read_support()),
        observed: observed_from(&crate::web::read_snapshot()),
        ..WindowManagementState::default()
    }
}

/// 確認待ちの要求を確定する。先に記録から取り出して確定し、そのあと結果を届ける（契約表 2）。
#[cfg(target_arch = "wasm32")]
fn web_complete(
    applier: &fandhe_platform_web::Applier<WindowManagementState>,
    id: u64,
    result: Result<(), WindowFailure>,
    snap: WindowSnapshot,
) {
    crate::web::with_entry(id, |e| e.last_snapshot = Some(snap));
    let Some(p) = crate::web::take_pending(id) else {
        return;
    };
    let generation = p.generation;
    let observed = observed_from(&snap);
    applier.apply(move |s| {
        mark_applying(s);
        finish(s, generation, result, observed);
    });
}

/// 確認待ちなら期限と一致を判定し、平常時は外部変化（観測値・提供範囲）を追従して、次の tick を予約する。
#[cfg(target_arch = "wasm32")]
fn web_tick(applier: &fandhe_platform_web::Applier<WindowManagementState>, id: u64) {
    use crate::web::{CONFIRM_POLL_MS, IDLE_REFRESH_MS};
    let snap = crate::web::read_snapshot();
    if let Some((op, elapsed_ms)) = crate::web::pending_elapsed(id) {
        // `performance.now()` の差分は有限。念のため非有限・負は 0 として扱う（期限が来ず成功にもならない）。
        let elapsed = Duration::try_from_secs_f64(elapsed_ms / 1000.0).unwrap_or_default();
        if let Some(result) = confirm_step(elapsed, &op, &snap) {
            web_complete(applier, id, result, snap);
        }
    } else {
        let support = crate::web::read_support();
        let (snap_changed, sup_changed) = crate::web::with_entry(id, |e| {
            let o = e.last_snapshot != Some(snap);
            let s = e.last_support != Some(support);
            e.last_snapshot = Some(snap);
            e.last_support = Some(support);
            (o, s)
        })
        .unwrap_or((false, false));
        if snap_changed {
            let observed = observed_from(&snap);
            applier.apply(move |s| apply_observed(s, observed));
        }
        if sup_changed {
            let view = web_support_view(support);
            applier.apply(move |s| apply_support(s, view));
        }
    }
    // 確認待ちが残っていれば短い間隔、なければ平常間隔で次回を予約する。
    let still_pending = crate::web::pending_elapsed(id).is_some();
    crate::web::schedule(
        id,
        if still_pending {
            CONFIRM_POLL_MS
        } else {
            IDLE_REFRESH_MS
        },
    );
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。マウントごとに 1 度だけ記録と
/// tick を用意し、要求の世代ごとに 1 度だけ `plan` → `WebWindowManager::request` で依頼する。期限の起点は依頼の直前で、
/// 先に確認待ちを登録し、以降の全経路を `web_complete` で 1 度だけ確定する。要求が無ければ何もしない（再描画ループ防止）。
#[cfg(target_arch = "wasm32")]
pub fn window_management_show_effect(
    state: &WindowManagementState,
    applier: &fandhe_platform_web::Applier<WindowManagementState>,
) {
    use crate::web::{CONFIRM_POLL_MS, IDLE_REFRESH_MS, Pending, WebWindowManager};
    let id = applier.mount_id();
    let tick_applier = applier.clone();
    if crate::web::install(id, move || web_tick(&tick_applier, id)) {
        let support = crate::web::read_support();
        let snap = crate::web::read_snapshot();
        crate::web::with_entry(id, |e| {
            e.last_support = Some(support);
            e.last_snapshot = Some(snap);
        });
        crate::web::schedule(id, IDLE_REFRESH_MS);
        let view = web_support_view(support);
        let observed = observed_from(&snap);
        applier.apply(move |s| {
            apply_support(s, view);
            apply_observed(s, observed);
        });
    }
    let Some(req) = take_request(state) else {
        return;
    };
    let generation = req.generation;
    let fresh = crate::web::with_entry(id, |e| {
        let fresh = e.started != Some(generation);
        e.started = Some(generation);
        fresh
    })
    .unwrap_or(false);
    if !fresh {
        return;
    }
    let mgr = WebWindowManager;
    let snap = mgr.snapshot();
    let op = match plan(req.action, mgr.support(), &snap, &mgr) {
        Ok(op) => op,
        Err(failure) => {
            let observed = observed_from(&snap);
            applier.apply(move |s| {
                mark_applying(s);
                finish(s, generation, Err(failure), observed);
            });
            return;
        }
    };
    crate::web::set_pending(
        id,
        Pending {
            generation,
            op,
            began_ms: crate::web::now_ms(),
        },
    );
    if let Err(e) = mgr.request(op) {
        web_complete(applier, id, Err(to_failure(e)), snap);
        return;
    }
    applier.apply(mark_applying);
    crate::web::schedule(id, CONFIRM_POLL_MS);
}

// native の `drive` と共有の判定のテスト。wasm32 の道は `web.rs` の純関数のテストが受け持つ。
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedWindowManager;
    use fandhe_core::screens::window_management_show::{
        FAILED_PREFIX, FRAME_UNKNOWN_STATUS, FULLSCREEN_REFUSED_REASON, UNSUPPORTED_STATUS,
        always_on_top_off, always_on_top_on, frame_text, move_top_left, reset_size,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::Receiver;

    /// `SLOT` / `WATCH` が static のため、テストは直列化してから初期化する。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn guard() -> std::sync::MutexGuard<'static, ()> {
        let g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        *WATCH.lock().unwrap_or_else(|p| p.into_inner()) = None;
        SLOT.reset();
        g
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _: Duration) {}
    }

    type Rx = Receiver<fandhe_runtime::Completion<WindowManagementState>>;

    fn sender_with_channel() -> (CompletionSender<WindowManagementState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    const AREA: WindowFrame = WindowFrame {
        x: 0.0,
        y: 25.0,
        width: 1440.0,
        height: 875.0,
    };

    /// 実 OS の代わりに内部状態を持つ偽実装。
    struct Fake {
        snap: Mutex<WindowSnapshot>,
        /// `Ok` を返すのに状態を変えない（嘘の成功の再現）。
        ignore: bool,
        fail: bool,
        target_ok: bool,
        requests: AtomicUsize,
    }

    impl WindowManager for Fake {
        fn support(&self) -> WindowSupport {
            WindowSupport {
                move_resize: true,
                always_on_top: true,
            }
        }
        fn snapshot(&self) -> WindowSnapshot {
            *self.snap.lock().unwrap()
        }
        fn target(&self) -> Result<WindowFrame, WindowManagementError> {
            if self.target_ok {
                Ok(AREA)
            } else {
                Err(WindowManagementError::Internal(
                    "window-management work area",
                ))
            }
        }
        fn request(&self, op: WindowOp) -> Result<(), WindowManagementError> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(WindowManagementError::Internal("window-management"));
            }
            if self.ignore {
                return Ok(());
            }
            let mut s = self.snap.lock().unwrap();
            match op {
                WindowOp::MoveTo { x, y } => {
                    let o = s.outer.as_mut().unwrap();
                    o.x = x;
                    o.y = y;
                }
                WindowOp::ResizeInner { width, height } => {
                    let i = s.inner.as_mut().unwrap();
                    i.width = width;
                    i.height = height;
                }
                WindowOp::SetAlwaysOnTop(on) => s.always_on_top = Some(on),
            }
            Ok(())
        }
    }

    fn base_snapshot() -> WindowSnapshot {
        WindowSnapshot {
            outer: Some(WindowFrame {
                x: 300.0,
                y: 200.0,
                width: 480.0,
                height: 390.0,
            }),
            inner: Some(WindowFrame {
                x: 300.0,
                y: 230.0,
                width: 600.0,
                height: 400.0,
            }),
            always_on_top: Some(false),
            fullscreen: Some(false),
        }
    }

    fn fake(ignore: bool, fail: bool) -> Fake {
        Fake {
            snap: Mutex::new(base_snapshot()),
            ignore,
            fail,
            target_ok: true,
            requests: AtomicUsize::new(0),
        }
    }

    fn apply_all(state: &mut WindowManagementState, rx: &Rx) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            c(state);
            n += 1;
        }
        n
    }

    /// 平常時の 1 フレームを回して support と観測値を画面へ入れる。
    fn settle(state: &mut WindowManagementState, mgr: &dyn WindowManager) {
        let (sender, rx) = sender_with_channel();
        drive(state, &sender, mgr, Instant::now());
        apply_all(state, &rx);
    }

    /// 要求を出して依頼し、確認待ち 1 フレームを回す。
    fn run(
        state: &mut WindowManagementState,
        mgr: &dyn WindowManager,
        on: impl Fn(&mut WindowManagementState),
        wait: Duration,
    ) {
        let (sender, rx) = sender_with_channel();
        let t0 = Instant::now();
        on(state);
        drive(state, &sender, mgr, t0);
        apply_all(state, &rx);
        drive(state, &sender, mgr, t0 + wait);
        apply_all(state, &rx);
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1485）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Box::new(crate::web::", "WebWindowManager)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    /// Web の提供範囲（移動・サイズ変更はできるが最前面はできない）で最前面を頼むと、依頼を出さずに非対応で返す（#1485）。
    #[test]
    fn plan_refuses_always_on_top_when_only_move_resize_is_supported() {
        let snap = WindowSnapshot {
            fullscreen: Some(false),
            ..Default::default()
        };
        let support = WindowSupport {
            move_resize: true,
            always_on_top: false,
        };
        assert_eq!(
            plan(
                WindowAction::SetAlwaysOnTop(true),
                support,
                &snap,
                &UnsupportedWindowManager
            ),
            Err(WindowFailure::Unsupported)
        );
    }

    /// 期限を一致より先に判定し、期限後の一致は失敗、読めない値は一致しない（#1485 で Web の経路から共有へ移した）。
    #[test]
    fn confirm_step_checks_deadline_before_match() {
        let frame = |x, y, w, h| WindowFrame {
            x,
            y,
            width: w,
            height: h,
        };
        let op = WindowOp::MoveTo { x: 10.0, y: 20.0 };
        let snap = WindowSnapshot {
            outer: Some(frame(10.0, 20.0, 500.0, 420.0)),
            inner: Some(frame(10.0, 20.0, 480.0, 360.0)),
            always_on_top: None,
            fullscreen: Some(false),
        };
        let early = Duration::from_millis(100);
        assert_eq!(confirm_step(early, &op, &snap), Some(Ok(())));
        assert_eq!(
            confirm_step(early, &WindowOp::MoveTo { x: 99.0, y: 0.0 }, &snap),
            None
        );
        assert!(matches!(
            confirm_step(Duration::from_secs(CONFIRM_TIMEOUT_SECS), &op, &snap),
            Some(Err(WindowFailure::Failed(_)))
        ));
        assert_eq!(confirm_step(early, &op, &WindowSnapshot::default()), None);
    }

    #[test]
    fn no_request_and_no_change_sends_nothing() {
        let _g = guard();
        let mgr = fake(false, false);
        let mut state = WindowManagementState::default();
        settle(&mut state, &mgr);
        let (sender, rx) = sender_with_channel();
        drive(&state, &sender, &mgr, Instant::now());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn move_reset_and_top_round_trip_succeed_with_read_back_values() {
        let _g = guard();
        let mgr = fake(false, false);
        let mut state = WindowManagementState::default();
        settle(&mut state, &mgr);
        run(&mut state, &mgr, move_top_left, Duration::ZERO);
        assert_eq!(state.error, "");
        assert_eq!(state.observed.position, Some((0.0, 25.0)));
        run(&mut state, &mgr, reset_size, Duration::ZERO);
        assert_eq!(state.error, "");
        assert_eq!(state.observed.inner_size, Some((480.0, 360.0)));
        run(&mut state, &mgr, always_on_top_on, Duration::ZERO);
        assert_eq!(state.observed.always_on_top, Some(true));
        run(&mut state, &mgr, always_on_top_off, Duration::ZERO);
        assert_eq!(state.observed.always_on_top, Some(false));
        assert_eq!(state.error, "");
        assert_eq!(state.phase, WindowPhase::Idle);
    }

    #[test]
    fn ok_without_effect_waits_then_fails_at_timeout() {
        let _g = guard();
        let mgr = fake(true, false);
        let mut state = WindowManagementState::default();
        run(&mut state, &mgr, move_top_left, Duration::from_secs(1));
        assert_eq!(state.phase, WindowPhase::Applying, "期限前は確定しない");
        let (sender, rx) = sender_with_channel();
        drive(
            &state,
            &sender,
            &mgr,
            Instant::now() + Duration::from_secs(10),
        );
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, WindowPhase::Idle);
        assert_eq!(state.error, format!("{FAILED_PREFIX}{NOT_APPLIED_REASON}"));
    }

    #[test]
    fn match_after_deadline_is_failure_with_observed_state() {
        let _g = guard();
        let mgr = fake(true, false);
        let mut state = WindowManagementState::default();
        let (sender, rx) = sender_with_channel();
        let t0 = Instant::now();
        move_top_left(&mut state);
        drive(&state, &sender, &mgr, t0);
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, WindowPhase::Applying);
        mgr.snap.lock().unwrap().outer.as_mut().unwrap().x = 0.0;
        mgr.snap.lock().unwrap().outer.as_mut().unwrap().y = 25.0;
        drive(
            &state,
            &sender,
            &mgr,
            t0 + Duration::from_secs(CONFIRM_TIMEOUT_SECS + 1),
        );
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, WindowPhase::Idle);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(
            state.observed.position,
            Some((0.0, 25.0)),
            "実表示は反映する"
        );
    }

    #[test]
    fn fullscreen_refuses_all_ops_without_calling_os() {
        let _g = guard();
        for on in [
            move_top_left as fn(&mut WindowManagementState),
            reset_size,
            always_on_top_on,
        ] {
            let mgr = fake(false, false);
            mgr.snap.lock().unwrap().fullscreen = Some(true);
            let mut state = WindowManagementState::default();
            run(&mut state, &mgr, on, Duration::ZERO);
            assert_eq!(mgr.requests.load(Ordering::SeqCst), 0);
            assert_eq!(
                state.error,
                format!("{FAILED_PREFIX}{FULLSCREEN_REFUSED_REASON}")
            );
            assert_eq!(state.phase, WindowPhase::Idle);
        }
    }

    #[test]
    fn unknown_fullscreen_does_not_request_and_fails() {
        let _g = guard();
        let mgr = fake(false, false);
        mgr.snap.lock().unwrap().fullscreen = None;
        let mut state = WindowManagementState::default();
        run(&mut state, &mgr, move_top_left, Duration::ZERO);
        assert_eq!(mgr.requests.load(Ordering::SeqCst), 0);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
    }

    #[test]
    fn minimized_unreadable_frame_never_succeeds() {
        let _g = guard();
        let mgr = fake(false, false);
        // 最小化中を模す: 依頼後の読み戻しで位置が読めない。
        let mut state = WindowManagementState::default();
        let (sender, rx) = sender_with_channel();
        let t0 = Instant::now();
        move_top_left(&mut state);
        drive(&state, &sender, &mgr, t0);
        apply_all(&mut state, &rx);
        mgr.snap.lock().unwrap().outer = None;
        drive(&state, &sender, &mgr, t0 + Duration::from_secs(1));
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, WindowPhase::Applying);
        drive(&state, &sender, &mgr, t0 + Duration::from_secs(10));
        apply_all(&mut state, &rx);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(frame_text(&state), FRAME_UNKNOWN_STATUS);
    }

    #[test]
    fn unsupported_manager_never_succeeds() {
        let _g = guard();
        for on in [
            move_top_left as fn(&mut WindowManagementState),
            reset_size,
            always_on_top_on,
        ] {
            let (sender, rx) = sender_with_channel();
            let mut state = WindowManagementState::default();
            on(&mut state);
            drive(&state, &sender, &UnsupportedWindowManager, Instant::now());
            apply_all(&mut state, &rx);
            assert_eq!(state.error, UNSUPPORTED_STATUS);
            assert_eq!(state.phase, WindowPhase::Idle);
        }
    }

    #[test]
    fn internal_error_is_failure_with_prefix() {
        let _g = guard();
        let mut state = WindowManagementState::default();
        run(
            &mut state,
            &fake(false, true),
            move_top_left,
            Duration::ZERO,
        );
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(state.phase, WindowPhase::Idle);
    }

    #[test]
    fn unreadable_work_area_does_not_request_move() {
        let _g = guard();
        let mut mgr = fake(false, false);
        mgr.target_ok = false;
        let mut state = WindowManagementState::default();
        run(&mut state, &mgr, move_top_left, Duration::ZERO);
        assert_eq!(mgr.requests.load(Ordering::SeqCst), 0);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
    }

    #[test]
    fn stale_pending_is_dropped_without_finish() {
        let _g = guard();
        let (sender, rx) = sender_with_channel();
        *WATCH.lock().unwrap() = Some(Watch {
            request_id: SLOT.begin(),
            generation: 7,
            op: WindowOp::SetAlwaysOnTop(true),
            started: Instant::now(),
        });
        let mut state = WindowManagementState::default();
        move_top_left(&mut state);
        mark_applying(&mut state);
        drive(&state, &sender, &fake(false, false), Instant::now());
        assert!(WATCH.lock().unwrap().is_none());
        assert!(SLOT.snapshot().is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn external_change_is_applied_once() {
        let _g = guard();
        let mgr = fake(false, false);
        let mut state = WindowManagementState::default();
        settle(&mut state, &mgr);
        mgr.snap.lock().unwrap().always_on_top = Some(true);
        let (sender, rx) = sender_with_channel();
        drive(&state, &sender, &mgr, Instant::now());
        assert_eq!(apply_all(&mut state, &rx), 1);
        drive(&state, &sender, &mgr, Instant::now());
        assert_eq!(apply_all(&mut state, &rx), 0);
        assert_eq!(state.observed.always_on_top, Some(true));
    }

    struct NoReads;
    impl NativeReads for NoReads {
        fn always_on_top(&self) -> Option<bool> {
            None
        }
        fn work_area(&self, _window: &WindowState) -> Option<WindowFrame> {
            None
        }
    }

    #[test]
    fn viewport_manager_without_viewport_info_does_not_succeed() {
        let _g = guard();
        let (sender, _rx) = sender_with_channel();
        let mgr = ViewportWindowManager {
            sender: &sender,
            reads: NoReads,
        };
        let mut state = WindowManagementState::default();
        run(&mut state, &mgr, reset_size, Duration::from_secs(10));
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(state.phase, WindowPhase::Idle);
    }

    #[test]
    fn viewport_manager_rejects_invalid_input() {
        let (sender, _rx) = sender_with_channel();
        let mgr = ViewportWindowManager {
            sender: &sender,
            reads: NoReads,
        };
        for op in [
            WindowOp::MoveTo {
                x: f64::NAN,
                y: 0.0,
            },
            WindowOp::ResizeInner {
                width: f64::INFINITY,
                height: 360.0,
            },
            WindowOp::ResizeInner {
                width: 0.0,
                height: 360.0,
            },
        ] {
            assert!(matches!(
                mgr.request(op),
                Err(WindowManagementError::Internal(_))
            ));
        }
        assert!(matches!(
            mgr.target(),
            Err(WindowManagementError::Internal(
                "window-management work area"
            ))
        ));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        let (sender, _rx) = sender_with_channel();
        assert!(matches!(
            platform_window_management(&sender).request(WindowOp::SetAlwaysOnTop(true)),
            Err(WindowManagementError::Unsupported)
        ));
    }
}

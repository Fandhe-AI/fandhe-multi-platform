//! Phase 11（親 #1133）型サンプル「全画面表示」（Issue #1312）の effect ドライバ。
//! `fandhe_core::screens::fullscreen_toggle`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::Fullscreen` で切り替えを依頼して、毎フレーム
//! 読み戻した実際の状態が目標に一致したら成功として `CompletionSender` 経由で返す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`app::EffectFn` 参照）。
//! 契約（依頼と完了の分離・エラー種別・守る範囲）の SSOT は `contract` のモジュール doc。
//!
//! Web は本 crate の `web.rs` が Fullscreen API を呼ぶ（下の「Web（wasm32）」）。
//!
//! # 実装
//!
//! macOS / Windows は描画層の口（`HostView::request_window(WindowCommand::Fullscreen)` と
//! `window_state().fullscreen` の読み戻し、Issue #1334）で足りるため、FFI・新規依存・`unsafe` は無い（`ViewportFullscreen`）。macOS はネイティブ全画面で
//! メニューバーと Dock が、Windows は枠なし全画面でタスクバーが隠れる。
//! iOS（#1313）/ Android（#1314）は OS 別モジュールの実装を返す。
//! dispatch（[`platform_fullscreen_immersive`]）は全 OS の最終形。
//! 他の OS（Linux 等）は `UnsupportedFullscreen` 固定。
//!
//! # スレッド・再描画
//!
//! 全 OS とも UI スレッド（egui の update ループ）で同期に呼び、ワーカーは作らない。
//! 確認待ち中は [`fandhe_runtime::request_slot::POLL_INTERVAL`] で次フレームを予約する（契約表 4）。変化が無い
//! 平常時は何も送らず、再描画ループを作らない。
//!
//! # Web（wasm32）
//!
//! [`platform_fullscreen_immersive`] の wasm32 分岐が `web.rs` の実装を返し（`sender` は使わない。#1512 で `fandhe-web-dom` から移した）、
//! DOM 出力の画面用の同名の wasm32 版 `fullscreen_toggle_effect`（`fandhe_platform_web::Applier` を受け取る）も
//! 同じ呼び出し（`web::prepare`・`web::observed`）を使う。ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を使うため
//! wasm32 では外し、wasm32 版の期限は `setTimeout` で測る（`contract` の「Web（wasm32）」）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use crate::contract::Fullscreen;
#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedFullscreen;
#[cfg(not(target_arch = "wasm32"))]
use crate::error::FullscreenImmersiveError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::fullscreen_toggle::{
    CONFIRM_TIMEOUT_SECS, FullscreenFailure, FullscreenPhase, FullscreenToggleState,
    NOT_SWITCHED_REASON, apply_observed, finish, mark_applying, take_request,
};

use fandhe_runtime::CompletionSender;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::request_slot;

/// 描画層の口で全画面を切り替える実装（macOS / Windows）。`Fullscreen` は `Send + Sync` を要求するため、
/// `&dyn HostView` ではなく `&CompletionSender`（`Send + Sync`）を持ち、使うたびに `host_view()` を引く。
#[cfg(any(target_os = "macos", target_os = "windows", test))]
struct ViewportFullscreen<'a, S> {
    sender: &'a CompletionSender<S>,
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl<S> Fullscreen for ViewportFullscreen<'_, S> {
    fn request(&self, on: bool) -> Result<(), FullscreenImmersiveError> {
        self.sender
            .host_view()
            .request_window(fandhe_runtime::WindowCommand::Fullscreen(on));
        Ok(())
    }

    fn is_fullscreen(&self) -> Option<bool> {
        self.sender.host_view().window_state().fullscreen
    }
}

/// 現在のプラットフォームに応じた `Fullscreen` 実装を返す。全 OS の最終形（後続の子は触らない）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(unused_variables)
)]
pub fn platform_fullscreen_immersive<S>(sender: &CompletionSender<S>) -> Arc<dyn Fullscreen + '_> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        Arc::new(ViewportFullscreen { sender })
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
        crate::web::implementation()
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        Arc::new(UnsupportedFullscreen)
    }
}

/// 確認が確定した結果（`finish` へ渡す値）。`RequestSlot` に置いて `poll_and_finish` で画面へ返す。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct Outcome {
    generation: u64,
    result: Result<(), FullscreenFailure>,
    observed: Option<bool>,
}

/// 要求の追跡（採番・結果・完了処理）は共通部品 `RequestSlot` / `poll_and_finish` に任せる。
/// 本機能は OS が結果を push しないため、毎フレームの読み戻しが目標に一致するか期限が来た時点で
/// 自分で `deliver` する。
#[cfg(not(target_arch = "wasm32"))]
static SLOT: request_slot::RequestSlot<Outcome> = request_slot::RequestSlot::new();

/// 読み戻しと期限判定に要る、全画面固有の確認条件（`SLOT` の要求 id に紐づく）。
#[cfg(not(target_arch = "wasm32"))]
struct Watch {
    request_id: u64,
    generation: u64,
    on: bool,
    started: Instant,
}

// ponytail: 1 プロセス 1 ウィンドウ前提の static。複数 Context を扱うなら `ctx.data` へ移す。
// 読み書きは UI スレッドからだけ。
#[cfg(not(target_arch = "wasm32"))]
static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

/// `FullscreenImmersiveError` を画面の失敗種別へ写す。`Unsupported` 以外は `Display` の文言のみを転送する
/// （OS のエラーコードを画面・ログへ出さない、security.md A09）。
#[cfg(not(target_arch = "wasm32"))]
fn to_failure(e: FullscreenImmersiveError) -> FullscreenFailure {
    match e {
        FullscreenImmersiveError::Unsupported => FullscreenFailure::Unsupported,
        other => FullscreenFailure::Failed(other.to_string()),
    }
}

/// 1 フレーム分の処理（テストから実装と時刻を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &FullscreenToggleState,
    sender: &CompletionSender<FullscreenToggleState>,
    ctl: &dyn Fullscreen,
    now: Instant,
) {
    let mut watch = WATCH.lock().unwrap_or_else(|p| p.into_inner());

    if let Some(req) = take_request(state) {
        let generation = req.generation;
        match ctl.request(req.on) {
            Err(e) => {
                *watch = None;
                SLOT.reset();
                let observed = ctl.is_fullscreen();
                let failure = to_failure(e);
                let _ = sender.send(Box::new(move |s: &mut FullscreenToggleState| {
                    finish(s, generation, Err(failure), observed);
                }));
            }
            Ok(()) => {
                *watch = Some(Watch {
                    request_id: SLOT.begin(),
                    generation,
                    on: req.on,
                    started: now,
                });
                let _ = sender.send(Box::new(mark_applying));
            }
        }
        return;
    }

    if let Some(w) = watch.as_ref() {
        if state.phase != FullscreenPhase::Applying || state.generation != w.generation {
            // 古い世代・完了済みの確認待ちは捨てる。
            *watch = None;
            SLOT.reset();
        } else {
            let observed = ctl.is_fullscreen();
            // 期限判定を一致判定より先に行う。完了時刻が取れないため、期限後に
            // 確認できた切り替えは成功にせず失敗で確定し、observed で実表示を反映する。
            let result = if now.saturating_duration_since(w.started)
                >= Duration::from_secs(CONFIRM_TIMEOUT_SECS)
            {
                Some(Err(FullscreenFailure::Failed(
                    NOT_SWITCHED_REASON.to_string(),
                )))
            } else if observed == Some(w.on) {
                Some(Ok(()))
            } else {
                None
            };
            if let Some(result) = result {
                SLOT.deliver(
                    w.request_id,
                    Outcome {
                        generation: w.generation,
                        result,
                        observed,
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
        |s: &mut FullscreenToggleState, o: Outcome| {
            finish(s, o.generation, o.result, o.observed);
            true
        },
    );
    if SLOT.snapshot().is_some() {
        return;
    }

    // 外部変化（緑ボタン等）の追従。変化が無いときは送らない（再描画ループを作らない）。
    if state.phase == FullscreenPhase::Idle {
        let observed = ctl.is_fullscreen();
        if observed != state.fullscreen {
            let _ = sender.send(Box::new(move |s: &mut FullscreenToggleState| {
                apply_observed(s, observed);
            }));
        }
    }
}

/// `registry.rs` の `effect` 区画から `fullscreen_toggle` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn fullscreen_toggle_effect(
    state: &FullscreenToggleState,
    sender: &CompletionSender<FullscreenToggleState>,
) {
    drive(
        state,
        sender,
        platform_fullscreen_immersive(sender).as_ref(),
        Instant::now(),
    );
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 挙動は移す前の `fandhe-web-dom` と同じ: 呼び出しは effect の同期区間で行い（transient activation を保つ）、
/// `fullscreenchange` で目標に届いたら成功、Promise の reject・`fullscreenerror`・同期例外は失敗、
/// 呼び出し開始から `CONFIRM_TIMEOUT_SECS` 秒で未到達なら確定する。マウントごとの発送済み世代で二重に発送しない
/// （effect はマイクロタスクへ退避された書き戻しの後にも同じ世代を観測する）。
#[cfg(target_arch = "wasm32")]
pub fn fullscreen_toggle_effect(
    state: &fandhe_core::screens::fullscreen_toggle::FullscreenToggleState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::fullscreen_toggle::FullscreenToggleState,
    >,
) {
    dom::effect(state, applier);
}

/// wasm32 版 effect の中身。購読・タイマー・保留中の要求をマウントごとに持ち、破棄時に解放する。
#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_core::screens::fullscreen_toggle::{
        CONFIRM_TIMEOUT_SECS, FullscreenFailure, FullscreenToggleState, apply_observed, finish,
        mark_applying, take_request,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use js_sys::Promise;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    use crate::error::FullscreenImmersiveError;
    use crate::web::{Listeners, Timer, observed, prepare, reached};

    type State = FullscreenToggleState;

    /// 拒否・例外時の固定文言（移す前と同じ）。
    const REJECTED: &str = "ブラウザが全画面への切り替えを拒否しました";
    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "fullscreen-immersive";

    struct Pending {
        generation: u64,
        target: bool,
        _timer: Timer,
    }

    struct Entry {
        /// 発送済みの世代（同じ世代を二度渡さない）。
        started: Option<u64>,
        pending: Option<Pending>,
        _listeners: Listeners,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 既存の Entry にだけ作用する。破棄済みマウントでは `None`（再生成して漏らさない）。
    fn with<R>(id: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|e| e.borrow_mut().get_mut(&id).map(f))
    }

    fn failed() -> Result<(), FullscreenFailure> {
        Err(FullscreenFailure::Failed(REJECTED.to_string()))
    }

    /// 保留中の要求を確定する。タイマーを止めてから結果を届ける（状態確定 → 通知の順、契約表 2・9）。
    fn complete(applier: &Applier<State>, id: u64, result: Result<(), FullscreenFailure>) {
        let Some(Some(p)) = with(id, |e| e.pending.take()) else {
            return;
        };
        let generation = p.generation;
        drop(p);
        applier.apply(move |s| finish(s, generation, result, observed()));
    }

    /// マウントごとに 1 度だけ購読を登録し、初期値を反映する。
    fn install(applier: &Applier<State>, id: u64) {
        if ENTRIES.with(|e| e.borrow().contains_key(&id)) {
            return;
        }
        let a = applier.clone();
        let on_change = move || {
            let obs = observed();
            a.apply(move |s| apply_observed(s, obs));
            let done = with(id, |e| {
                e.pending.as_ref().is_some_and(|p| reached(p.target, obs))
            })
            .unwrap_or(false);
            if done {
                complete(&a, id, Ok(()));
            }
        };
        let a = applier.clone();
        let on_error = move || complete(&a, id, failed());
        let Some(listeners) = Listeners::add(on_change, on_error) else {
            return;
        };
        ENTRIES.with(|e| {
            e.borrow_mut().insert(
                id,
                Entry {
                    started: None,
                    pending: None,
                    _listeners: listeners,
                },
            )
        });
        let obs = observed();
        applier.apply(move |s| apply_observed(s, obs));
    }

    /// マウント破棄時にリスナーとタイマーを解放する（`Listeners`・`Timer` の drop）。全画面は解かない。
    fn release_mount(mount_id: u64) {
        ENTRIES.with(|e| e.borrow_mut().remove(&mount_id));
    }

    /// 要求が無ければ何もしない（再描画ループ防止）。
    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release(RELEASE_KEY, release_mount);
        let id = applier.mount_id();
        install(applier, id);
        let Some(req) = take_request(state) else {
            return;
        };
        let generation = req.generation;
        let fresh =
            with(id, |e| e.started.replace(generation) != Some(generation)).unwrap_or(false);
        if !fresh {
            return;
        }
        let call = match prepare(req.on) {
            Ok(Some(call)) => call,
            other => {
                let res = match other {
                    Ok(_) => Ok(()),
                    Err(FullscreenImmersiveError::Unsupported) => {
                        Err(FullscreenFailure::Unsupported)
                    }
                    Err(FullscreenImmersiveError::Internal) => failed(),
                };
                applier.apply(move |s| {
                    mark_applying(s);
                    finish(s, generation, res, observed());
                });
                return;
            }
        };
        // 期限は呼び出し開始が起点。先に予約して、以降の全経路を complete で一度だけ確定する。
        let a = applier.clone();
        let Some(timer) = Timer::after((CONFIRM_TIMEOUT_SECS * 1000) as i32, move || {
            complete(&a, id, Ok(()))
        }) else {
            applier.apply(move |s| {
                mark_applying(s);
                finish(s, generation, failed(), observed());
            });
            return;
        };
        with(id, |e| {
            e.pending = Some(Pending {
                generation,
                target: req.on,
                _timer: timer,
            })
        });
        // transient activation を保つため、ここ（同期）で呼ぶ。
        applier.apply(mark_applying);
        let ret = match call.invoke() {
            Ok(r) => r,
            Err(_) => {
                complete(applier, id, failed());
                return;
            }
        };
        if let Ok(p) = ret.dyn_into::<Promise>() {
            let a = applier.clone();
            let target = req.on;
            wasm_bindgen_futures::spawn_local(async move {
                let ok = JsFuture::from(p).await.is_ok();
                // 再開後も同じ要求かを確かめる（契約表 2）。
                let current = is_live(id)
                    && with(id, |e| {
                        e.pending
                            .as_ref()
                            .is_some_and(|p| p.generation == generation)
                    })
                    .unwrap_or(false);
                if !current {
                    return;
                }
                if !ok {
                    complete(&a, id, failed());
                } else if reached(target, observed()) {
                    complete(&a, id, Ok(()));
                }
                // 未到達なら fullscreenchange か期限を待つ。
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedFullscreen;
    use fandhe_core::screens::fullscreen_toggle::{
        FAILED_PREFIX, FULLSCREEN_STATUS, UNKNOWN_STATUS, UNSUPPORTED_STATUS, WINDOWED_STATUS,
        enter, exit, status_text,
    };
    use std::sync::atomic::{AtomicU8, Ordering};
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

    type Rx = Receiver<fandhe_runtime::Completion<FullscreenToggleState>>;

    fn sender_with_channel() -> (CompletionSender<FullscreenToggleState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 0 = 通常, 1 = 全画面, 2 = 読めない。
    struct Fake {
        mode: AtomicU8,
        /// `Ok` を返すのに状態を変えない（嘘の成功の再現）。
        ignore: bool,
        fail: bool,
    }

    impl Fullscreen for Fake {
        fn request(&self, on: bool) -> Result<(), FullscreenImmersiveError> {
            if self.fail {
                return Err(FullscreenImmersiveError::Internal);
            }
            if !self.ignore {
                self.mode.store(u8::from(on), Ordering::SeqCst);
            }
            Ok(())
        }
        fn is_fullscreen(&self) -> Option<bool> {
            match self.mode.load(Ordering::SeqCst) {
                2 => None,
                m => Some(m == 1),
            }
        }
    }

    fn fake(ignore: bool, fail: bool) -> Fake {
        Fake {
            mode: AtomicU8::new(0),
            ignore,
            fail,
        }
    }

    fn apply_all(state: &mut FullscreenToggleState, rx: &Rx) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            c(state);
            n += 1;
        }
        n
    }

    /// 要求を出して依頼し、確認待ち 1 フレームを回す。
    fn run(
        state: &mut FullscreenToggleState,
        ctl: &dyn Fullscreen,
        on: impl Fn(&mut FullscreenToggleState),
        wait: Duration,
    ) {
        let (sender, rx) = sender_with_channel();
        let t0 = Instant::now();
        on(state);
        drive(state, &sender, ctl, t0);
        apply_all(state, &rx);
        drive(state, &sender, ctl, t0 + wait);
        apply_all(state, &rx);
    }

    #[test]
    fn no_request_and_no_change_sends_nothing() {
        let _g = guard();
        let (sender, rx) = sender_with_channel();
        let state = FullscreenToggleState {
            fullscreen: Some(false),
            ..Default::default()
        };
        drive(&state, &sender, &fake(false, false), Instant::now());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn round_trip_enter_then_exit() {
        let _g = guard();
        let ctl = fake(false, false);
        let mut state = FullscreenToggleState::default();
        run(&mut state, &ctl, enter, Duration::ZERO);
        assert_eq!(status_text(&state), FULLSCREEN_STATUS);
        run(&mut state, &ctl, exit, Duration::ZERO);
        assert_eq!(status_text(&state), WINDOWED_STATUS);
        assert_eq!(state.error, "");
    }

    #[test]
    fn ok_without_effect_waits_then_fails_at_timeout() {
        let _g = guard();
        let ctl = fake(true, false);
        let mut state = FullscreenToggleState::default();
        run(&mut state, &ctl, enter, Duration::from_secs(1));
        assert_eq!(state.phase, FullscreenPhase::Applying, "期限前は確定しない");
        let (sender, rx) = sender_with_channel();
        drive(
            &state,
            &sender,
            &ctl,
            Instant::now() + Duration::from_secs(10),
        );
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, FullscreenPhase::Idle);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_ne!(status_text(&state), FULLSCREEN_STATUS);
    }

    #[test]
    fn match_after_deadline_is_failure_with_observed_state() {
        let _g = guard();
        let ctl = fake(true, false);
        let mut state = FullscreenToggleState::default();
        let (sender, rx) = sender_with_channel();
        let t0 = Instant::now();
        enter(&mut state);
        drive(&state, &sender, &ctl, t0);
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, FullscreenPhase::Applying);
        ctl.mode.store(1, Ordering::SeqCst);
        drive(
            &state,
            &sender,
            &ctl,
            t0 + Duration::from_secs(CONFIRM_TIMEOUT_SECS + 1),
        );
        apply_all(&mut state, &rx);
        assert_eq!(state.phase, FullscreenPhase::Idle);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(state.fullscreen, Some(true), "実表示は反映する");
    }

    #[test]
    fn unreadable_viewport_is_failure_not_success() {
        let _g = guard();
        let (sender, _rx) = sender_with_channel();
        let ctl = ViewportFullscreen { sender: &sender };
        let mut state = FullscreenToggleState::default();
        run(&mut state, &ctl, enter, Duration::from_secs(10));
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(status_text(&state), UNKNOWN_STATUS);
    }

    #[test]
    fn unsupported_is_failure_not_success() {
        let _g = guard();
        let (sender, rx) = sender_with_channel();
        let mut state = FullscreenToggleState::default();
        enter(&mut state);
        drive(&state, &sender, &UnsupportedFullscreen, Instant::now());
        apply_all(&mut state, &rx);
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert_eq!(state.fullscreen, None);
    }

    #[test]
    fn internal_error_is_failure_with_prefix() {
        let _g = guard();
        let mut state = FullscreenToggleState::default();
        run(&mut state, &fake(false, true), enter, Duration::ZERO);
        assert!(state.error.starts_with(FAILED_PREFIX), "{}", state.error);
        assert_eq!(state.phase, FullscreenPhase::Idle);
    }

    #[test]
    fn stale_pending_is_dropped_without_finish() {
        let _g = guard();
        let (sender, rx) = sender_with_channel();
        *WATCH.lock().unwrap() = Some(Watch {
            request_id: SLOT.begin(),
            generation: 7,
            on: true,
            started: Instant::now(),
        });
        let mut state = FullscreenToggleState::default();
        enter(&mut state);
        mark_applying(&mut state);
        drive(&state, &sender, &fake(false, false), Instant::now());
        assert!(WATCH.lock().unwrap().is_none());
        assert!(SLOT.snapshot().is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn external_change_is_applied_once() {
        let _g = guard();
        let ctl = fake(false, false);
        let (sender, rx) = sender_with_channel();
        let mut state = FullscreenToggleState {
            fullscreen: Some(false),
            ..Default::default()
        };
        ctl.mode.store(1, Ordering::SeqCst);
        drive(&state, &sender, &ctl, Instant::now());
        assert_eq!(apply_all(&mut state, &rx), 1);
        drive(&state, &sender, &ctl, Instant::now());
        assert_eq!(apply_all(&mut state, &rx), 0);
        assert_eq!(status_text(&state), FULLSCREEN_STATUS);
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    )))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        let (sender, _rx) = sender_with_channel();
        assert!(matches!(
            platform_fullscreen_immersive(&sender).request(true),
            Err(FullscreenImmersiveError::Unsupported)
        ));
    }
}

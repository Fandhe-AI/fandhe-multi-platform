//! Phase 11 の拡充ループ（親 #106、Issue #458）「ライト（トーチ）」の effect ドライバ。
//! `fandhe_core::screens::flashlight_toggle`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::Flashlight` で OS へ点灯 / 消灯を要求して結果を注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる）。
//!
//! # 流れ
//!
//! 1. `Requested`: `set_on` を呼ぶ（Windows はワーカー、他は同期）。成功なら `Confirming` へ、
//!    失敗なら読み戻した値つきで `finish`
//! 2. `Confirming`: `CONFIRM_POLL` ごとに `is_on` を読み、要求どおりなら成功。
//!    `CONFIRM_TIMEOUT`（最初に観測したフレームを起点に `Instant` で測る）を過ぎたら、
//!    `set_on` が成功でも失敗にする（嘘の成功の禁止）。期限後に届いた点灯は成功扱いにせず、
//!    次の定期 pull が状態として出すだけ
//! 3. `Idle`: `READ_INTERVAL` ごとに `is_on` を pull して反映（外部の点け消しへの追従）。
//!    送信を省く分岐でも次回の再描画を必ず予約する（契約表 4）
//!
//! dispatch（[`platform_flashlight`]）は全対象 OS の最終形。iOS は AVFoundation の torch 実装（#460）、Android は #461、Windows は
//! #459（本実装）。それ以外は `UnsupportedFlashlight` 固定（Web は下の「Web（wasm32）」）。
//!
//! Windows は最小化を検知したら（専用ウォッチャースレッドが HWND の `IsIconic` を定期確認する。
//! 描画フレームに依存しない）、ワーカーで `set_on(false)` を直列に実行する。最小化中は
//! eframe が次フレームを描かないため、状態経由（次フレームの `take_request`）にすると消灯が
//! 復帰まで遅れる。ワーカーは常に 1 本（`WIN`）。点灯処理中（Requested / Applying）に最小化を
//! 観測したら保留として記録し、その点灯ワーカーが終わった直後に同じスレッドで消灯する。
//! 消灯に失敗したら読み戻した値と失敗を状態へ通知し、最小化が続く間は `READ_INTERVAL` ごとに
//! ワーカー自身が再試行する（フレームに依存しない）。戻っても点け直さない。
//!
//! # Web（wasm32）
//!
//! 公開入口の [`begin_flashlight`] / [`poll_flashlight`] / [`discard_flashlight`] / [`flashlight_is_on`] と、
//! DOM 出力の画面用の同名の wasm32 版 `flashlight_toggle_effect`（`fandhe_platform_web::Applier` を受け取る）が
//! 本 crate の `web.rs`（#1512 で `fandhe-web-dom` から移した）を使う。両者はトラックと slot を共有しない。ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を使うため
//! wasm32 では外す（`contract` の「Web（wasm32）」）。

#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use crate::contract::Flashlight;
#[cfg(not(any(target_os = "ios", target_os = "android", target_os = "windows")))]
use crate::contract::UnsupportedFlashlight;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{CONFIRM_POLL, CONFIRM_TIMEOUT, READ_INTERVAL};
use crate::error::FlashlightError;
use fandhe_core::screens::flashlight_toggle::{
    FlashlightFailure, FlashlightPhase, FlashlightToggleState, apply_read,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::flashlight_toggle::{
    confirm_target, finish, mark_applying, mark_confirming, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す（プロセス全体で 1 個）。Web（wasm32）は `Unsupported` で、
/// [`begin_flashlight`] 系と [`flashlight_is_on`] を使う（点灯の成否が Promise でしか分からないため）。
pub fn platform_flashlight() -> Arc<dyn Flashlight> {
    static IMPL: OnceLock<Arc<dyn Flashlight>> = OnceLock::new();
    IMPL.get_or_init(|| {
        #[cfg(target_os = "ios")]
        {
            crate::ios::implementation()
        }
        #[cfg(target_os = "android")]
        {
            crate::android::implementation()
        }
        #[cfg(target_os = "windows")]
        {
            crate::windows::implementation()
        }
        #[cfg(not(any(target_os = "ios", target_os = "android", target_os = "windows")))]
        {
            Arc::new(UnsupportedFlashlight)
        }
    })
    .clone()
}

/// `FlashlightError` を画面の失敗種別へ写す。`Display` は機能名だけで OS のコードを含まない
/// （security.md A09）。
#[cfg(not(target_arch = "wasm32"))]
fn to_failure(e: FlashlightError) -> FlashlightFailure {
    match e {
        FlashlightError::Unsupported => FlashlightFailure::Unsupported,
        other => FlashlightFailure::Failed(other.to_string()),
    }
}

/// 確認待ち 1 件の時刻記録。
#[cfg(not(target_arch = "wasm32"))]
struct Confirm {
    generation: u64,
    started: Instant,
    last_poll: Option<Instant>,
    /// 完了を送信済み。画面が反映するまでの間に二重送信しない。
    finished: bool,
}

/// 時刻の記録（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Timing {
    last_read: Option<Instant>,
    confirm: Option<Confirm>,
}

#[cfg(not(target_arch = "wasm32"))]
static TIMING: Mutex<Timing> = Mutex::new(Timing {
    last_read: None,
    confirm: None,
});

/// Windows のライト操作ワーカーの直列化状態（`active`: 走行中、`pending`: 走行中に最小化を観測）。
#[cfg(target_os = "windows")]
struct WinSync {
    active: bool,
    pending: bool,
}

#[cfg(target_os = "windows")]
static WIN: Mutex<WinSync> = Mutex::new(WinSync {
    active: false,
    pending: false,
});

/// 最後に観測した最小化状態（ウォッチャーが `IsIconic` で更新し、ワーカーが読む）。
#[cfg(target_os = "windows")]
static MINIMIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "windows")]
fn win_lock() -> std::sync::MutexGuard<'static, WinSync> {
    WIN.lock().unwrap_or_else(|p| p.into_inner())
}

/// ワーカーの実行権を取る。走行中なら `false`（呼び出し側は次フレームで再試行する）。
#[cfg(target_os = "windows")]
fn win_begin() -> bool {
    let mut w = win_lock();
    !std::mem::replace(&mut w.active, true)
}

/// 点灯ワーカーの終了処理。走行中に最小化を観測していたなら `true`（実行権は保持したまま、
/// 呼び出し側が消灯する）。判定と `active` の解放は同じロック内で行う。
#[cfg(target_os = "windows")]
fn win_end_set() -> bool {
    let mut w = win_lock();
    let again = std::mem::take(&mut w.pending) || MINIMIZED.load(Ordering::Acquire);
    if !again {
        w.active = false;
    }
    again
}

/// 最小化消灯の結果を状態へ反映する。読み戻した値をそのまま `apply_read` に渡すので、
/// `Unsupported`・読み取り失敗は成功値で上書きされない。消灯失敗かつ消灯未確認なら失敗を表示する。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn apply_minimize_off(
    s: &mut FlashlightToggleState,
    set_ok: bool,
    read: Result<Option<bool>, FlashlightFailure>,
) {
    let still_on = !set_ok && read != Ok(Some(false));
    apply_read(s, read);
    if still_on {
        s.error = format!(
            "{}{}",
            fandhe_core::screens::flashlight_toggle::FAILED_PREFIX,
            fandhe_core::screens::flashlight_toggle::OFF_FAILED
        );
    }
}

/// 最小化消灯の結果（保留時点の要求世代, 消灯 `set_on` の成否, 読み戻した値）。
/// 世代が変わった（新しい要求が始まった）結果は古いので適用時に捨てる（契約表 2）。
type DeferredOff = (u64, bool, Result<Option<bool>, FlashlightFailure>);

/// 点灯の確認待ち（Idle 以外）に届いた最小化消灯の結果の保留枠（最新のみ）。
/// 捨てると、消灯失敗が点灯成功の裏で表示されなくなる（契約表 2）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
static DEFERRED_OFF: Mutex<Option<DeferredOff>> = Mutex::new(None);

/// Idle なら即反映し、進行中の要求があれば保留する（要求完了後に [`take_deferred_off`] で反映）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn apply_or_defer_minimize_off(
    s: &mut FlashlightToggleState,
    set_ok: bool,
    read: Result<Option<bool>, FlashlightFailure>,
) {
    if s.phase == FlashlightPhase::Idle {
        apply_minimize_off(s, set_ok, read);
    } else {
        *DEFERRED_OFF.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((s.generation, set_ok, read));
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn take_deferred_off() -> Option<DeferredOff> {
    DEFERRED_OFF
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
}

/// 最小化中の消灯（実行権を保持して呼ぶ）。失敗は読み戻した値つきで状態へ通知し、
/// 最小化が続く間は `READ_INTERVAL` ごとに再試行する。終わったら実行権を手放す。
#[cfg(target_os = "windows")]
fn minimize_off(light: &dyn Flashlight, sender: &CompletionSender<FlashlightToggleState>) {
    loop {
        // 成功時も読み戻した値を通知する（Lamp 未保持の成功で確定済みの Unsupported を消さない）。
        // 消灯を発行する時点の世代を確定し、適用時に照合する（古い消灯結果を新しい要求へ適用しない）。
        let issued = LATEST_GEN.load(Ordering::Acquire);
        let set_ok = light.set_on(false).is_ok();
        let read = light.is_on().map_err(to_failure);
        let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
            if s.generation == issued {
                apply_or_defer_minimize_off(s, set_ok, read.clone());
            }
        }));
        if set_ok {
            break;
        }
        sender.request_repaint_after(READ_INTERVAL);
        std::thread::sleep(READ_INTERVAL);
        if !MINIMIZED.load(Ordering::Acquire) {
            break;
        }
    }
    let mut w = win_lock();
    w.active = false;
    w.pending = false;
}

/// `set_on` を呼んで結果を送る。Windows ではワーカー、他の OS では UI スレッドから呼ばれる。
#[cfg(not(target_arch = "wasm32"))]
fn run_set(
    light: &dyn Flashlight,
    sender: &CompletionSender<FlashlightToggleState>,
    generation: u64,
    on: bool,
) {
    match light.set_on(on) {
        Ok(()) => {
            let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
                mark_confirming(s, generation)
            }));
        }
        Err(e) => {
            // 失敗しても表示は読み戻した値で決める。読めなければ分からないまま（None）。
            let read = light.is_on().ok().flatten();
            let failure = to_failure(e);
            let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
                finish(s, generation, Err(failure.clone()), read)
            }));
        }
    }
}

/// 要求の発送・確認・定期 pull を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &FlashlightToggleState,
    sender: &CompletionSender<FlashlightToggleState>,
    light: Arc<dyn Flashlight>,
    now: Instant,
    timing: &mut Timing,
) {
    if let Some(req) = take_request(state) {
        // Windows は最小化消灯ワーカーが走行中なら発送を見送り、次フレームで再試行する。
        #[cfg(target_os = "windows")]
        if !win_begin() {
            // 古い `MINIMIZED`（周期更新）で要求を捨てない。復帰後の操作を落とさず、次フレームで再試行する。
            sender.request_repaint_after(CONFIRM_POLL);
            return;
        }
        // 次のフレームから `take_request` が `None` になり、二重に OS へ渡さない。
        let _ = sender.send(Box::new(mark_applying));
        #[cfg(target_os = "windows")]
        {
            let worker_sender = sender.clone();
            let worker_light = light.clone();
            let spawned = std::thread::Builder::new()
                .name("flashlight-set".to_string())
                .spawn(move || {
                    run_set(
                        worker_light.as_ref(),
                        &worker_sender,
                        req.generation,
                        req.on,
                    );
                    // 点灯処理中に最小化されていたら、同じスレッドで直列に消灯する。
                    if win_end_set() {
                        minimize_off(worker_light.as_ref(), &worker_sender);
                    }
                });
            if spawned.is_err() {
                win_lock().active = false;
                let failure = FlashlightFailure::Failed(
                    FlashlightError::Internal("flashlight worker").to_string(),
                );
                let generation = req.generation;
                let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
                    finish(s, generation, Err(failure.clone()), None)
                }));
            }
        }
        #[cfg(not(target_os = "windows"))]
        run_set(light.as_ref(), sender, req.generation, req.on);
        return;
    }

    if let Some(req) = confirm_target(state) {
        let confirm = match &mut timing.confirm {
            Some(c) if c.generation == req.generation => c,
            slot => slot.insert(Confirm {
                generation: req.generation,
                started: now,
                last_poll: None,
                finished: false,
            }),
        };
        if !confirm.finished {
            let timed_out = now.saturating_duration_since(confirm.started) >= CONFIRM_TIMEOUT;
            let poll_due = confirm
                .last_poll
                .is_none_or(|p| now.saturating_duration_since(p) >= CONFIRM_POLL);
            if poll_due || timed_out {
                confirm.last_poll = Some(now);
                let generation = req.generation;
                let outcome = match light.is_on() {
                    Err(e) => Some((Err(to_failure(e)), None)),
                    // 期限判定を一致判定より先に行う。期限後に届いた点灯は成功にせず、
                    // 読み戻した値だけ状態表示へ反映する（契約表 3）。
                    Ok(other) if timed_out => Some((
                        Err(FlashlightFailure::Failed(
                            fandhe_core::screens::flashlight_toggle::NOT_CONFIRMED_REASON
                                .to_string(),
                        )),
                        other,
                    )),
                    Ok(Some(v)) if v == req.on => Some((Ok(()), Some(v))),
                    Ok(_) => None,
                };
                if let Some((result, read)) = outcome {
                    confirm.finished = true;
                    let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
                        finish(s, generation, result.clone(), read)
                    }));
                }
            }
        }
        sender.request_repaint_after(CONFIRM_POLL);
        return;
    }

    if state.phase != fandhe_core::screens::flashlight_toggle::FlashlightPhase::Idle {
        // Applying（Windows ワーカー実行中）。完了通知が再描画を起こす。
        return;
    }

    // 確認待ち中に届いた最小化消灯の結果を、要求完了（Idle）後の最初のフレームで反映する。
    #[cfg(target_os = "windows")]
    if let Some((generation, set_ok, read)) = take_deferred_off() {
        let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
            // 適用時点（UI 状態の内側）で世代を照合し、新しい要求が始まっていたら捨てる。
            if s.generation == generation && s.phase == FlashlightPhase::Idle {
                apply_minimize_off(s, set_ok, read.clone())
            }
        }));
    }

    let due = timing
        .last_read
        .is_none_or(|prev| now.saturating_duration_since(prev) >= READ_INTERVAL);
    let result = if due {
        timing.last_read = Some(now);
        Some(light.is_on().map_err(to_failure))
    } else {
        None
    };
    // 送信を省く分岐でも次回の読み取りを予約する（契約表 4）。
    let since_read = timing
        .last_read
        .map_or(Duration::ZERO, |p| now.saturating_duration_since(p));
    sender.request_repaint_after(READ_INTERVAL.saturating_sub(since_read));

    let Some(result) = result else { return };
    let mut next = state.clone();
    apply_read(&mut next, result.clone());
    // 失敗状態のまま毎フレーム送らない。
    if next == *state {
        return;
    }
    let _ = sender.send(Box::new(move |s: &mut FlashlightToggleState| {
        apply_read(s, result.clone())
    }));
}

/// 最小化中に消灯を要求すべきか。消灯を確認できている（`Idle` で `Some(false)`）とき以外は要求する。
/// `None`（読み取り不能）は消灯の確認ではないため、Lamp を保持したまま点灯している場合に備えて試行する。
/// 進行中の点灯（Requested / Applying / Confirming）は結果が点灯になりうるため。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn should_turn_off_on_minimize(state: &FlashlightToggleState, minimized: bool) -> bool {
    minimized && !(state.phase == FlashlightPhase::Idle && state.on == Some(false))
}

/// `registry.rs` の `effect` 区画から `flashlight_toggle` 画面用に配線される effect ドライバ。
/// `Instant::now()`（wasm32 で panic する）を使うため wasm32 では外し、同名の Web 版を置く。
#[cfg(not(target_arch = "wasm32"))]
pub fn flashlight_toggle_effect(
    state: &FlashlightToggleState,
    sender: &CompletionSender<FlashlightToggleState>,
) {
    let mut timing = TIMING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 世代と消灯確認済みの判定は、ワーカーを起動する `drive` より前に公開する
    // （後だと新世代のワーカー起動直後の最小化消灯が旧世代を取得し、失敗通知が捨てられる）。
    // 最小化の検知はフレームに依存させない（最小化中は eframe が描画を止め、この関数が呼ばれない）。
    #[cfg(target_os = "windows")]
    {
        LATEST_GEN.store(state.generation, Ordering::Release);
        CONFIRMED_OFF.store(!should_turn_off_on_minimize(state, true), Ordering::Release);
    }
    drive(
        state,
        sender,
        platform_flashlight(),
        Instant::now(),
        &mut timing,
    );
    #[cfg(target_os = "windows")]
    start_minimize_watcher(sender);
}

/// effect が最後に観測した要求世代（消灯発行時の世代確定に使う）。
#[cfg(target_os = "windows")]
static LATEST_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 最小化消灯ワーカーの起動を試みる。走行中のワーカーがあれば保留として記録して `true`、
/// 新規に起動できても `true`、起動に失敗したら `false`（呼び出し側が次回再試行する）。
#[cfg(target_os = "windows")]
fn request_minimize_off(sender: &CompletionSender<FlashlightToggleState>) -> bool {
    let mut w = win_lock();
    if w.active {
        w.pending = true;
        return true;
    }
    w.active = true;
    drop(w);
    let worker_sender = sender.clone();
    let light = platform_flashlight();
    let spawned = std::thread::Builder::new()
        .name("flashlight-minimize-off".to_string())
        .spawn(move || minimize_off(light.as_ref(), &worker_sender));
    if spawned.is_err() {
        win_lock().active = false;
        let _ = sender.send(Box::new(|s: &mut FlashlightToggleState| {
            if s.phase == FlashlightPhase::Idle {
                apply_read(s, Err(FlashlightFailure::Failed(String::new())));
            }
        }));
        return false;
    }
    true
}

/// 最後のフレームで消灯を確認できていたか。ウォッチャーが最小化の立ち上がりで消灯を省く判定に使う
/// （[`should_turn_off_on_minimize`] と同じ条件。最小化中はフレームが止まるため静的に持つ）。
#[cfg(target_os = "windows")]
static CONFIRMED_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 最小化ウォッチャー（プロセスに 1 本）を起動する。HWND の `IsIconic` を `READ_INTERVAL` 未満の
/// 間隔でポーリングするため、eframe の描画停止に左右されない。最小化の立ち上がりごとに
/// [`request_minimize_off`] を呼ぶ（以降の再試行は消灯ワーカー自身が `MINIMIZED` を見て行う）。
/// ウィンドウ未取得なら何もせず、次フレームで再度試みる。
#[cfg(target_os = "windows")]
fn start_minimize_watcher(sender: &CompletionSender<FlashlightToggleState>) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if fandhe_platform_windows::window().is_none() || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let sender = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("flashlight-minimize-watch".to_string())
        .spawn(move || {
            let mut was_minimized = false;
            loop {
                if let Some(minimized) = crate::windows::main_window_minimized() {
                    MINIMIZED.store(minimized, Ordering::Release);
                    if minimized && !was_minimized && !CONFIRMED_OFF.load(Ordering::Acquire) {
                        // 起動に失敗したら立ち上がりを消費せず、次の周期で再試行する。
                        was_minimized = request_minimize_off(&sender);
                    } else {
                        was_minimized = minimized;
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    if spawned.is_err() {
        STARTED.store(false, Ordering::Release);
    }
}

/// DOM 出力の画面の固定文言（移す前の `fandhe-web-dom` と同じ）。
#[cfg(any(target_arch = "wasm32", test))]
mod web_text {
    /// 許可拒否。
    pub(super) const PERMISSION_DENIED: &str = "カメラの許可がありません";
    /// 点灯失敗（使用中・過熱・例外）。
    pub(super) const SET_FAILED: &str = "ライトを点けられませんでした";
    /// 状態の読み取り失敗（画面側は `READ_FAILED` へ置き換える）。
    pub(super) const READ_ERROR: &str = "状態を読み取れませんでした";
    /// 点灯の途中で背景へ回った・破棄された・消灯が先に来た。
    pub(super) const HIDDEN_REASON: &str = "点灯を中断しました";
    /// 対応可否が未判定のまま消灯を求められた。
    pub(super) const SUPPORT_UNKNOWN: &str = "ライトの対応を確認できていません";
}

/// `web.rs` の失敗を画面の失敗種別へ写す（画面の型を参照するのは `driver` だけ、`consumer-app-structure.md` §8.1）。
/// `Internal` は `web.rs` の識別子で文言を選び、例外の `message` は受け取らない。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_failure(e: FlashlightError) -> FlashlightFailure {
    use crate::web;
    let text = match e {
        FlashlightError::Unsupported => return FlashlightFailure::Unsupported,
        FlashlightError::PermissionDenied => web_text::PERMISSION_DENIED,
        FlashlightError::Internal(web::READ_FAILED) => web_text::READ_ERROR,
        FlashlightError::Internal(web::ABORTED) => web_text::HIDDEN_REASON,
        FlashlightError::Internal(web::NOT_CONFIRMED) => {
            fandhe_core::screens::flashlight_toggle::NOT_CONFIRMED_REASON
        }
        FlashlightError::Internal(web::SUPPORT_UNKNOWN) => web_text::SUPPORT_UNKNOWN,
        FlashlightError::Internal(_) | FlashlightError::Cancelled => web_text::SET_FAILED,
    };
    FlashlightFailure::Failed(text.to_string())
}

/// 公開入口の要求の記録（pull 型、`RequestSlot` の facade。Web だけに置く）。
///
/// 画面と共有しない公開入口だけの slot（`consumer-app-structure.md` §8.2 の例外）。ホストのテストでも slot の扱いを
/// 確かめるため、`test` でもコンパイルする。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::error::FlashlightError;
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 公開入口の結果。`poll_flashlight` がそのまま返す。
    pub(crate) type Outcome = Result<(), FlashlightError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面は slot を使わないため、`PublicEntry::begin` へ渡す画面の印は常に空。
    static NO_SCREEN: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 開始。途中の要求と未取得の結果があれば `Err(Internal)`（busy）。登録できたら `start` でブラウザへ依頼し、
    /// 依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), FlashlightError>,
    ) -> Result<u64, FlashlightError> {
        let request_id = PUBLIC
            .begin(&SLOT, &NO_SCREEN)
            .ok_or(FlashlightError::Internal("flashlight"))?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 要求が確定したときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済みなら置かずに slot を空ける。
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }
}

/// 公開入口の依頼（wasm32）。記録を作り（背景遷移の購読はページの寿命まで）、`getUserMedia` を同期区間で呼んでから戻る。
/// 確定したら結果を slot へ置いて再描画を起こす。背景遷移の消灯でも再描画を起こす（`flashlight_is_on` を読み直させる）。
#[cfg(target_arch = "wasm32")]
fn start_public(request_id: u64, on: bool) -> Result<(), FlashlightError> {
    use crate::web::{self, PUBLIC_KEY, Step};
    if !web::has_api() {
        return Err(FlashlightError::Unsupported);
    }
    web::ensure(
        PUBLIC_KEY,
        std::rc::Rc::new(fandhe_runtime::request_repaint),
        None,
    );
    let settle = move |(result, _read): web::Confirmed| {
        bridge::settle_public(request_id, result);
        fandhe_runtime::request_repaint();
    };
    if !on {
        settle(web::turn_off(PUBLIC_KEY));
        return Ok(());
    }
    // 点灯の途中は予約しておき、`flashlight_is_on()` の読み取りが途中のストリームを捨てないようにする。
    // 公開入口の並行は slot が busy で止めるため、予約は必ず取れる。
    web::reserve(PUBLIC_KEY);
    let finish = move |outcome: web::Confirmed| {
        web::end(PUBLIC_KEY, outcome.1);
        settle(outcome);
    };
    match web::start_on(PUBLIC_KEY, || {}) {
        Ok(Step::Done(outcome)) => finish(outcome),
        Ok(Step::Wait(wait)) => {
            wasm_bindgen_futures::spawn_local(async move { finish(wait.await) })
        }
        Err(e) => {
            web::end(PUBLIC_KEY, None);
            return Err(e);
        }
    }
    Ok(())
}

/// Web の公開入口。`on = true` で点灯、`false` で消灯の要求を出して要求 id を返す（`contract` の「Web（wasm32）」）。
/// `getUserMedia` は同期区間で呼んでから戻る。secure context の外・`navigator.mediaDevices.getUserMedia` が無い →
/// `Err(Unsupported)`、同期例外 → `Err(Internal)`（どちらも結果は届かない）。公開入口の要求が途中・結果が未取得なら
/// `Err(Internal)`（busy）。結果は [`poll_flashlight`] で 1 度だけ受け取る。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_flashlight`] を使う）。
pub fn begin_flashlight(on: bool) -> Result<u64, FlashlightError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(|request_id| start_public(request_id, on))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = on;
        Err(FlashlightError::Unsupported)
    }
}

/// [`begin_flashlight`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// 点灯の成功は `getSettings().torch` の読み戻しが期限までに真になったとき。写像は `contract` の「Web（wasm32）」。
/// wasm32 以外は常に `None`。
pub fn poll_flashlight(request_id: u64) -> Option<Result<(), FlashlightError>> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || {
            Err(FlashlightError::Internal("flashlight"))
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_flashlight`] の要求を捨てる。捨てたら `true`。途中の点灯は取り消す（届いたストリームは点けずに止め、
/// ライトを残さない）。確定まで次の begin は busy で、確定した結果は id で照合して捨てる。点灯が済んだ後の discard は
/// ライトを消さない（消灯は `begin_flashlight(false)`）。wasm32 以外は常に `false`。
pub fn discard_flashlight(request_id: u64) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let discarded = bridge::PUBLIC.discard(&bridge::SLOT, request_id);
        if discarded {
            crate::web::abandon(crate::web::PUBLIC_KEY);
        }
        discarded
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// 公開入口のライトのいまの点灯状態（[`Flashlight::is_on`] の Web 版）。公開入口のトラックの `getSettings().torch` で答え、
/// トラックが無い・外から止められた → `Ok(Some(false))`、読めない → `Err(Internal)`、非対応と分かっている → `Err(Unsupported)`。
/// 画面のトラックは見ない。wasm32 以外は `Err(Unsupported)`（同期の [`platform_flashlight`] の `is_on` を使う）。
pub fn flashlight_is_on() -> Result<Option<bool>, FlashlightError> {
    #[cfg(target_arch = "wasm32")]
    {
        crate::web::state(crate::web::PUBLIC_KEY)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(FlashlightError::Unsupported)
    }
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 挙動は移す前の `fandhe-web-dom` と同じ: マウントごとにトラックを持ち、`READ_INTERVAL` ごとに読み直す。点灯・消灯の途中は
/// 次の要求を始めない（終わった後の再描画で観測し直す）。マウント破棄でトラックとリスナー・タイマーを解放する（`on_mount_release`）。
#[cfg(target_arch = "wasm32")]
pub fn flashlight_toggle_effect(
    state: &FlashlightToggleState,
    applier: &fandhe_platform_web::Applier<FlashlightToggleState>,
) {
    use crate::web::{self, Step};
    use fandhe_core::screens::flashlight_toggle::{
        finish, mark_applying, mark_confirming, take_request,
    };
    use std::rc::Rc;

    fandhe_platform_web::on_mount_release("flashlight", web::forget);
    let id = applier.mount_id();
    let on_bg = applier.clone();
    let on_read = applier.clone();
    let first = web::ensure(
        id,
        Rc::new(move || on_bg.apply(|s| apply_read(s, Ok(Some(false))))),
        Some(Rc::new(move |r: web::Read| {
            on_read.apply(move |s| apply_read(s, r.map_err(web_failure)))
        })),
    );
    if let Some(first) = first {
        applier.apply(move |s| apply_read(s, first.map_err(web_failure)));
    }
    // 要求が無ければ何もしない（再描画ループ防止）。
    let Some(req) = take_request(state) else {
        return;
    };
    if !web::reserve(id) {
        return;
    }
    let applier = applier.clone();
    wasm_bindgen_futures::spawn_local(async move {
        applier.apply(mark_applying);
        let (res, read) = if req.on {
            let a = applier.clone();
            let generation = req.generation;
            match web::start_on(id, move || a.apply(move |s| mark_confirming(s, generation))) {
                Ok(Step::Done(outcome)) => outcome,
                Ok(Step::Wait(wait)) => wait.await,
                Err(FlashlightError::Unsupported) => (Err(FlashlightError::Unsupported), None),
                Err(e) => (Err(e), Some(false)),
            }
        } else {
            web::turn_off(id)
        };
        // 状態を確定させてから結果を届ける（契約表 2）。
        web::end(id, read);
        let res = res.map_err(web_failure);
        applier.apply(move |s| finish(s, req.generation, res, read));
    });
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedFlashlight as Unsupported;
    use fandhe_core::screens::flashlight_toggle::{
        FAILED_PREFIX, FlashlightPhase, NOT_CONFIRMED_REASON, ON_STATUS, UNSUPPORTED_STATUS,
        error_text, status_text, turn_off, turn_on,
    };
    use std::collections::VecDeque;

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<FlashlightToggleState>>;

    #[derive(Clone, Copy)]
    enum Rd {
        Val(Option<bool>),
        Fail,
        Unsupported,
    }

    /// `set` の結果を差し込み、`is_on` は列を順に返して最後の要素を繰り返す。
    struct Fake {
        set: fn(bool) -> Result<(), FlashlightError>,
        reads: Mutex<VecDeque<Rd>>,
        read_count: Mutex<usize>,
    }

    impl Fake {
        fn new(set: fn(bool) -> Result<(), FlashlightError>, reads: &[Rd]) -> Arc<Self> {
            Arc::new(Self {
                set,
                reads: Mutex::new(reads.iter().copied().collect()),
                read_count: Mutex::new(0),
            })
        }
        fn count(&self) -> usize {
            *self.read_count.lock().unwrap()
        }
    }

    impl Flashlight for Fake {
        fn set_on(&self, on: bool) -> Result<(), FlashlightError> {
            (self.set)(on)
        }
        fn is_on(&self) -> Result<Option<bool>, FlashlightError> {
            *self.read_count.lock().unwrap() += 1;
            let mut q = self.reads.lock().unwrap();
            let r = if q.len() > 1 {
                q.pop_front().unwrap()
            } else {
                *q.front().unwrap()
            };
            match r {
                Rd::Val(v) => Ok(v),
                Rd::Fail => Err(FlashlightError::Internal("flashlight")),
                Rd::Unsupported => Err(FlashlightError::Unsupported),
            }
        }
    }

    fn ok(_: bool) -> Result<(), FlashlightError> {
        Ok(())
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    struct Harness {
        state: FlashlightToggleState,
        tx: CompletionSender<FlashlightToggleState>,
        rx: Rx,
        timing: Timing,
        t0: Instant,
    }

    impl Harness {
        fn new() -> Self {
            let (tx, rx) = std::sync::mpsc::channel();
            Self {
                state: FlashlightToggleState::default(),
                tx: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
                timing: Timing::default(),
                t0: Instant::now(),
            }
        }
        /// 1 フレーム: drive して届いた完了を適用し、送信数を返す。
        fn frame(&mut self, light: &Arc<Fake>, at_ms: u64) -> usize {
            let l: Arc<dyn Flashlight> = light.clone();
            drive(
                &self.state,
                &self.tx,
                l,
                self.t0 + Duration::from_millis(at_ms),
                &mut self.timing,
            );
            let mut n = 0;
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
                n += 1;
            }
            n
        }
    }

    #[test]
    fn minimize_off_failure_during_confirming_is_deferred_and_shown() {
        let mut s = FlashlightToggleState::default();
        fandhe_core::screens::flashlight_toggle::turn_on(&mut s);
        mark_applying(&mut s);
        let g = s.generation;
        mark_confirming(&mut s, g);
        // 点灯の確認待ち中に、消灯失敗（まだ点灯のまま）が届く。
        apply_or_defer_minimize_off(&mut s, false, Ok(Some(true)));
        assert_eq!(s.error, "");
        // 点灯が確認されて成功で完了した後、保留分を反映すると失敗が表示される。
        finish(&mut s, g, Ok(()), Some(true));
        assert_eq!(s.error, "");
        let (r#gen, ok, read) = take_deferred_off().expect("保留されている");
        assert_eq!(r#gen, g);
        apply_minimize_off(&mut s, ok, read);
        assert!(
            s.error
                .starts_with(fandhe_core::screens::flashlight_toggle::FAILED_PREFIX)
        );
        assert!(take_deferred_off().is_none());
    }

    #[test]
    fn minimize_off_keeps_unsupported_after_success() {
        let mut s = FlashlightToggleState::default();
        apply_read(&mut s, Err(FlashlightFailure::Unsupported));
        apply_minimize_off(&mut s, true, Err(FlashlightFailure::Unsupported));
        assert!(s.unsupported);
        assert_eq!(s.on, None);
    }

    #[test]
    fn on_then_off_roundtrip() {
        let mut h = Harness::new();
        let light = Fake::new(ok, &[Rd::Val(Some(true)), Rd::Val(Some(false))]);
        turn_on(&mut h.state);
        h.frame(&light, 0);
        assert_eq!(h.state.phase, FlashlightPhase::Confirming);
        h.frame(&light, 10);
        assert_eq!(h.state.phase, FlashlightPhase::Idle);
        assert_eq!(status_text(&h.state), ON_STATUS);
        turn_off(&mut h.state);
        h.frame(&light, 2000);
        h.frame(&light, 2010);
        assert_eq!(h.state.phase, FlashlightPhase::Idle);
        assert_eq!(h.state.on, Some(false));
        assert_eq!(error_text(&h.state), "");
    }

    #[test]
    fn ok_but_never_lights_fails_at_timeout_and_late_value_is_not_success() {
        let mut h = Harness::new();
        let light = Fake::new(ok, &[Rd::Val(Some(false))]);
        turn_on(&mut h.state);
        h.frame(&light, 0);
        for ms in (0..=900).step_by(100) {
            h.frame(&light, ms);
            assert_eq!(h.state.phase, FlashlightPhase::Confirming, "at {ms}");
        }
        h.frame(&light, 1000);
        assert_eq!(h.state.phase, FlashlightPhase::Idle);
        let expected = format!("{FAILED_PREFIX}{NOT_CONFIRMED_REASON}");
        assert_eq!(error_text(&h.state), expected);
        assert_ne!(status_text(&h.state), ON_STATUS);
        // 期限後に点灯が見えても、状態として出るだけで失敗は残る。
        let late = Fake::new(ok, &[Rd::Val(Some(true))]);
        h.frame(&late, 3000);
        assert_eq!(h.state.on, Some(true));
        assert_eq!(error_text(&h.state), expected);
    }

    #[test]
    fn match_on_first_poll_after_deadline_is_failure() {
        let mut h = Harness::new();
        let light = Fake::new(ok, &[Rd::Val(Some(false)), Rd::Val(Some(true))]);
        turn_on(&mut h.state);
        h.frame(&light, 0);
        h.frame(&light, 10);
        assert_eq!(h.state.phase, FlashlightPhase::Confirming);
        // 期限後の最初の確認で点灯が見えても成功にしない。
        h.frame(&light, 1100);
        assert_eq!(h.state.phase, FlashlightPhase::Idle);
        assert_eq!(h.state.on, Some(true));
        let expected = format!("{FAILED_PREFIX}{NOT_CONFIRMED_REASON}");
        assert_eq!(error_text(&h.state), expected);
    }

    #[test]
    fn set_failures_are_failures_with_read_back_value() {
        let cases: [fn(bool) -> Result<(), FlashlightError>; 3] = [
            |_| Err(FlashlightError::PermissionDenied),
            |_| Err(FlashlightError::Cancelled),
            |_| Err(FlashlightError::Internal("flashlight")),
        ];
        for set in cases {
            let mut h = Harness::new();
            let light = Fake::new(set, &[Rd::Val(Some(false))]);
            turn_on(&mut h.state);
            h.frame(&light, 0);
            assert_eq!(h.state.phase, FlashlightPhase::Idle);
            assert!(error_text(&h.state).starts_with(FAILED_PREFIX));
            assert_eq!(h.state.on, Some(false));
            assert_ne!(status_text(&h.state), ON_STATUS);
        }
    }

    #[test]
    fn confirm_read_error_is_failure() {
        let mut h = Harness::new();
        let light = Fake::new(ok, &[Rd::Fail]);
        turn_on(&mut h.state);
        h.frame(&light, 0);
        h.frame(&light, 10);
        assert_eq!(h.state.phase, FlashlightPhase::Idle);
        assert!(error_text(&h.state).starts_with(FAILED_PREFIX));
        assert_eq!(h.state.on, None);
    }

    #[test]
    fn unsupported_is_not_success() {
        let mut h = Harness::new();
        let light = Fake::new(|_| Err(FlashlightError::Unsupported), &[Rd::Unsupported]);
        turn_on(&mut h.state);
        h.frame(&light, 0);
        assert_eq!(status_text(&h.state), UNSUPPORTED_STATUS);
        // 実際の Unsupported 実装でも同じ。
        let mut h2 = Harness::new();
        turn_on(&mut h2.state);
        let l: Arc<dyn Flashlight> = Arc::new(Unsupported);
        drive(&h2.state, &h2.tx, l, h2.t0, &mut h2.timing);
        while let Ok(c) = h2.rx.try_recv() {
            c(&mut h2.state);
        }
        assert_eq!(status_text(&h2.state), UNSUPPORTED_STATUS);
    }

    #[test]
    fn idle_pulls_on_interval_and_skips_send_when_unchanged() {
        let mut h = Harness::new();
        let light = Fake::new(ok, &[Rd::Val(Some(true))]);
        assert_eq!(h.frame(&light, 0), 1);
        assert_eq!(h.state.on, Some(true));
        // 間隔の途中は読まない・送らない。
        assert_eq!(h.frame(&light, 500), 0);
        assert_eq!(light.count(), 1);
        // 間隔が来たら読むが、値が同じなら送らない。
        assert_eq!(h.frame(&light, 1000), 0);
        assert_eq!(light.count(), 2);
    }

    #[test]
    fn idle_read_failure_drops_value() {
        let mut h = Harness::new();
        let light = Fake::new(ok, &[Rd::Val(Some(true)), Rd::Fail]);
        h.frame(&light, 0);
        h.frame(&light, 1000);
        assert_eq!(h.state.on, None);
        assert!(error_text(&h.state).starts_with(FAILED_PREFIX));
    }

    #[test]
    fn minimize_turns_off_unless_idle_and_confirmed_off() {
        let st = |phase, on| FlashlightToggleState {
            phase,
            on,
            ..FlashlightToggleState::default()
        };
        let idle_on = st(FlashlightPhase::Idle, Some(true));
        assert!(should_turn_off_on_minimize(&idle_on, true));
        assert!(!should_turn_off_on_minimize(&idle_on, false));
        for phase in [
            FlashlightPhase::Requested,
            FlashlightPhase::Applying,
            FlashlightPhase::Confirming,
        ] {
            assert!(should_turn_off_on_minimize(&st(phase, Some(false)), true));
            assert!(!should_turn_off_on_minimize(&st(phase, Some(false)), false));
        }
        assert!(!should_turn_off_on_minimize(
            &st(FlashlightPhase::Idle, Some(false)),
            true
        ));
        // 読み取り不能（None）でも最小化時は消灯を試みる
        assert!(should_turn_off_on_minimize(
            &st(FlashlightPhase::Idle, None),
            true
        ));
    }

    #[test]
    fn default_impl_on_host_is_unsupported() {
        #[cfg(not(any(target_os = "ios", target_os = "android", target_os = "windows")))]
        {
            let f = platform_flashlight();
            assert!(matches!(f.set_on(true), Err(FlashlightError::Unsupported)));
            assert!(matches!(f.is_on(), Err(FlashlightError::Unsupported)));
        }
    }

    #[test]
    fn web_failure_matches_the_dom_screen_before_the_move() {
        use crate::web;
        let failed = |t: &str| FlashlightFailure::Failed(t.to_string());
        for (e, want) in [
            (FlashlightError::Unsupported, FlashlightFailure::Unsupported),
            (
                FlashlightError::PermissionDenied,
                failed(web_text::PERMISSION_DENIED),
            ),
            (
                FlashlightError::Internal(web::SET_FAILED),
                failed(web_text::SET_FAILED),
            ),
            (
                FlashlightError::Internal(web::READ_FAILED),
                failed(web_text::READ_ERROR),
            ),
            (
                FlashlightError::Internal(web::ABORTED),
                failed(web_text::HIDDEN_REASON),
            ),
            (
                FlashlightError::Internal(web::NOT_CONFIRMED),
                failed(NOT_CONFIRMED_REASON),
            ),
            (
                FlashlightError::Internal(web::SUPPORT_UNKNOWN),
                failed(web_text::SUPPORT_UNKNOWN),
            ),
            (FlashlightError::Cancelled, failed(web_text::SET_FAILED)),
        ] {
            assert_eq!(web_failure(e), want, "{e:?}");
        }
    }

    #[test]
    fn public_entry_is_unsupported_off_the_web() {
        assert!(matches!(
            begin_flashlight(true),
            Err(FlashlightError::Unsupported)
        ));
        assert!(poll_flashlight(0).is_none());
        assert!(!discard_flashlight(0));
        assert!(matches!(
            flashlight_is_on(),
            Err(FlashlightError::Unsupported)
        ));
    }

    #[test]
    fn public_start_failure_frees_the_slot() {
        assert!(matches!(
            bridge::begin_public(|_| Err(FlashlightError::Unsupported)),
            Err(FlashlightError::Unsupported)
        ));
        // 依頼自体の失敗で slot が空いているので、次の begin は通る。
        let id = bridge::begin_public(|_| Ok(())).expect("slot は空いている");
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        bridge::settle_public(id, Ok(()));
        assert!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(())).is_none());
    }
}

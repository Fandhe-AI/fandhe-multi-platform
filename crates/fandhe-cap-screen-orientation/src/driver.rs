//! Phase 11 の拡充ループ（親 #128、Issue #655）「画面の向き」の effect ドライバ。
//! `crate::contract::ScreenOrientation` へ固定・解除を依頼し、読み戻しを
//! `fandhe_core::screens::screen_orientation_show`（端末依存ゼロ）へ注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる。ワーカーは作らない）。
//! 契約（依頼と完了の分離・エラー種別・守る範囲）の SSOT は `contract` のモジュール doc。
//!
//! 固定・解除は依頼だけでは確定せず、毎フレーム読み戻して「実際の向きが固定した種類に入り、OS 側の
//! 希望も一致した」ときに成功を `RequestSlot` 経由で返す。期限（`CONFIRM_TIMEOUT`、起点は依頼の
//! 開始、`Instant` で測る）が来たら、結果を届ける前に固定の希望を直前の値へ戻す依頼を出し、失敗で
//! 確定する（契約表 2・3）。要求が無いときは `READ_INTERVAL` ごと、またはビューポートの大きさが
//! 変わったときに読み戻す間隔つき pull で、次の読み取りまでの再描画を必ず予約する（契約表 4）。
//! 読み取りに失敗・非対応のときは予約しない（失敗状態で再描画し続けない）。
//!
//! Web は本 crate の `web.rs` が Screen Orientation API を呼ぶ（下の「Web（wasm32）」）。
//!
//! dispatch（[`platform_screen_orientation`]）は全対象 OS の最終形。iOS は `ios.rs`（#656）、
//! Android は `android.rs`（#657）、Web は `web.rs`（#658）が返す。macOS は `n-a`、Windows は
//! `deferred` のため `UnsupportedScreenOrientation` 固定。
//!
//! # Web（wasm32）
//!
//! [`platform_screen_orientation`] の wasm32 分岐が `web.rs` の実装を返す（#1512 で `fandhe-web-dom` から移した）。
//! DOM 出力の画面用の同名の wasm32 版 `screen_orientation_show_effect`（`fandhe_platform_web::Applier` を受け取る）は、
//! `web.rs` のブラウザ呼び出しと固定の記録（document に 1 つで公開入口と共有）を使い、期限・巻き戻しの段取りと
//! 画面の要求の記録（マウントごと）をここで持つ。挙動は移す前と同じ。ネイティブ版の effect は `Instant::now()`
//! （wasm32 で panic する）を使うため wasm32 では外し、wasm32 版の期限は `performance.now()` と `setTimeout` で測る
//! （`contract` の「Web（wasm32）」）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
use crate::contract::UnsupportedScreenOrientation;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{CONFIRM_TIMEOUT, READ_INTERVAL};
use crate::contract::{Orientation, ScreenOrientation};
#[cfg(not(target_arch = "wasm32"))]
use crate::error::ScreenOrientationError;
use fandhe_core::screens::screen_orientation_show::Orientation as CoreOrientation;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::screen_orientation_show::{
    NOT_LOCKED_REASON, NOT_UNLOCKED_REASON, OrientationFailure, Reading,
    ScreenOrientationShowState, apply_read, finish, lock_satisfied, mark_applying,
    replace_failure_reason, take_request, wants_read,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::request_slot;

/// 現在のプラットフォームに応じた `ScreenOrientation` 実装を返す（プロセスで 1 個）。
/// Web（wasm32）は `web.rs` の実装（`contract` の「Web（wasm32）」）。
pub fn platform_screen_orientation() -> Arc<dyn ScreenOrientation> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn ScreenOrientation>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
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
            #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
            {
                Arc::new(UnsupportedScreenOrientation)
            }
        })
        .clone()
}

/// `ScreenOrientationError` を画面の失敗種別へ写す。`Unsupported` 以外（契約外の `PermissionDenied` /
/// `Cancelled` / `InvalidInput` を含む）は固定文言に畳み、OS のエラーコードを画面・ログへ出さない
/// （security.md A09）。
#[cfg(not(target_arch = "wasm32"))]
fn to_failure(e: ScreenOrientationError) -> OrientationFailure {
    match e {
        ScreenOrientationError::Unsupported(_) => OrientationFailure::Unsupported,
        _ => OrientationFailure::Failed("画面の向きの操作".to_string()),
    }
}

fn to_core(o: Orientation) -> CoreOrientation {
    match o {
        Orientation::Portrait => CoreOrientation::Portrait,
        Orientation::Landscape => CoreOrientation::Landscape,
    }
}

fn from_core(o: CoreOrientation) -> Orientation {
    match o {
        CoreOrientation::Portrait => Orientation::Portrait,
        CoreOrientation::Landscape => Orientation::Landscape,
    }
}

/// 復元に失敗したとき利用者へ見せる理由。
#[cfg(not(target_arch = "wasm32"))]
const RESTORE_FAILED_REASON: &str = "画面の向きの固定を元に戻せませんでした。再試行します。";

#[cfg(not(target_arch = "wasm32"))]
fn read_core(imp: &dyn ScreenOrientation) -> Result<Reading, OrientationFailure> {
    imp.read()
        .map(|r| Reading {
            orientation: to_core(r.orientation),
            angle: r.rotation.degrees(),
            lock: r.lock.map(to_core),
            can_lock: imp.can_lock(),
        })
        .map_err(to_failure)
}

/// 確認が確定した結果（`finish` へ渡す値）。`RequestSlot` に置いて `poll_and_finish` で画面へ返す。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct Outcome {
    generation: u64,
    result: Result<(), OrientationFailure>,
    reading: Result<Reading, OrientationFailure>,
}

/// 要求の追跡（採番・結果・完了処理）は共通部品 `RequestSlot` / `poll_and_finish` に任せる。
/// 本機能は OS が結果を push しないため、毎フレームの読み戻しが目標に一致するか期限が来た時点で
/// 自分で `deliver` する。
#[cfg(not(target_arch = "wasm32"))]
static SLOT: request_slot::RequestSlot<Outcome> = request_slot::RequestSlot::new();

/// 読み戻しと期限判定に要る、固定固有の確認条件（`SLOT` の要求 id に紐づく）。
#[cfg(not(target_arch = "wasm32"))]
struct Watch {
    request_id: u64,
    generation: u64,
    target: Option<Orientation>,
    /// 期限切れのとき固定の希望を戻す先（依頼の直前に読んだ `lock`）。
    previous: Option<Orientation>,
    started: Instant,
}

/// ドライバの状態。確認待ち・最終読取の時刻・前回のビューポートを 1 つのロックにまとめ、判定と
/// 更新を同じロックの内側で行う（契約表 2）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Driver {
    watch: Option<Watch>,
    last_read: Option<Instant>,
    last_viewport: Option<(f32, f32)>,
    /// 期限切れの復元（`request_lock`）に失敗し、OS に希望が残っている固定の戻し先。
    /// 成功するまで毎フレーム再試行し、残っている間は新しい固定要求を受け付けない。
    pending_restore: Option<Option<Orientation>>,
    /// `pending_restore` の原因になった固定要求の目標。復元に成功したら、この要求の失敗表示へ戻す。
    restore_origin: Option<Orientation>,
}

// ponytail: 1 プロセス 1 ウィンドウ前提の static。複数 Context を扱うなら `ctx.data` へ移す。
// 読み書きは UI スレッドからだけ。
#[cfg(not(target_arch = "wasm32"))]
static DRIVER: Mutex<Driver> = Mutex::new(Driver {
    watch: None,
    last_read: None,
    last_viewport: None,
    pending_restore: None,
    restore_origin: None,
});

/// 復元に失敗して OS の希望状態が残っていることを伝える失敗（利用者へ見せる）。
#[cfg(not(target_arch = "wasm32"))]
fn failed_restore() -> OrientationFailure {
    OrientationFailure::Failed(RESTORE_FAILED_REASON.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn failed_not_satisfied(target: Option<Orientation>) -> OrientationFailure {
    let reason = if target.is_some() {
        NOT_LOCKED_REASON
    } else {
        NOT_UNLOCKED_REASON
    };
    OrientationFailure::Failed(reason.to_string())
}

/// 固定の希望を `prev` へ戻す依頼を出し、読み戻しで OS 側の希望が `prev` になったことまで確認する。
/// 依頼の `Ok` は受理しただけなので成功とみなさない。読み取り失敗・不一致は未復元（`false`）。
#[cfg(not(target_arch = "wasm32"))]
fn restore_lock(
    imp: &dyn ScreenOrientation,
    prev: Option<Orientation>,
) -> (bool, Result<Reading, OrientationFailure>) {
    let requested = imp.request_lock(prev).is_ok();
    let reading = read_core(imp);
    let confirmed = requested && reading.as_ref().is_ok_and(|r| r.lock == prev.map(to_core));
    (confirmed, reading)
}

/// 1 フレーム分の処理（テストから実装・時刻・画面サイズを差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &ScreenOrientationShowState,
    sender: &CompletionSender<ScreenOrientationShowState>,
    imp: &dyn ScreenOrientation,
    now: Instant,
    viewport: (f32, f32),
    d: &mut Driver,
) {
    // 未復元の固定があれば、新しい要求より先に戻しを再試行する（成功するまで保持する）。
    if let Some(prev) = d.pending_restore {
        let (confirmed, reading) = restore_lock(imp, prev);
        if confirmed {
            d.pending_restore = None;
            let origin = d.restore_origin.take();
            // 読み戻しで復元を確認できたので「元に戻せません」の表示は外す。ただし復元成功は固定要求の
            // 成功ではないため、エラーは消さず元の要求の失敗表示（未達）へ戻し、読み戻した値を反映する。
            let reason = if origin.is_some() {
                NOT_LOCKED_REASON
            } else {
                NOT_UNLOCKED_REASON
            };
            let _ = sender.send(Box::new(move |s: &mut ScreenOrientationShowState| {
                replace_failure_reason(s, RESTORE_FAILED_REASON, reason);
                if let Ok(r) = reading {
                    apply_read(s, Ok(r));
                }
            }));
            sender.request_repaint_after(Duration::ZERO);
        } else {
            sender.request_repaint_after(request_slot::POLL_INTERVAL);
        }
    }

    if let Some(req) = take_request(state) {
        // 直前の `mark_applying` がまだ画面へ反映されていないフレームで、同じ要求を OS へ二重に渡さない。
        if d.watch
            .as_ref()
            .is_some_and(|w| w.generation == req.generation)
        {
            sender.request_repaint_after(request_slot::POLL_INTERVAL);
            return;
        }
        start_request(
            sender,
            imp,
            now,
            req.generation,
            req.target.map(from_core),
            d,
        );
        return;
    }

    if let Some(w) = d.watch.as_ref() {
        if !state.applying() || state.generation() != w.generation {
            // 古い世代・完了済みの確認待ちは捨てる（結果は画面へ返さない）。
            d.watch = None;
            SLOT.reset();
        } else {
            if let Some(unrestored) = watch_step(imp, now, w) {
                d.pending_restore = Some(unrestored);
                d.restore_origin = w.target;
            }
            if SLOT.snapshot().is_some_and(|(_, o)| o.is_some()) {
                d.watch = None;
            }
        }
    }

    // 確認待ちの再描画予約と、確定結果の画面反映（共通部品）。
    request_slot::poll_and_finish(
        &SLOT,
        sender,
        |_| {},
        |s: &mut ScreenOrientationShowState, o: Outcome| {
            finish(s, o.generation, o.result, o.reading);
            true
        },
    );
    if SLOT.snapshot().is_some() {
        return;
    }

    pull(state, sender, imp, now, viewport, d);
}

/// 要求 1 件を処理する。期限の起点 `now` は OS を呼ぶ前に取る。
#[cfg(not(target_arch = "wasm32"))]
fn start_request(
    sender: &CompletionSender<ScreenOrientationShowState>,
    imp: &dyn ScreenOrientation,
    now: Instant,
    generation: u64,
    target: Option<Orientation>,
    d: &mut Driver,
) {
    d.watch = None;
    SLOT.reset();
    d.last_read = None;
    let _ = sender.send(Box::new(move |s: &mut ScreenOrientationShowState| {
        mark_applying(s, generation)
    }));

    let before = read_core(imp);
    let core_target = target.map(to_core);
    let send_finish = |result: Result<(), OrientationFailure>,
                       reading: Result<Reading, OrientationFailure>| {
        let _ = sender.send(Box::new(move |s: &mut ScreenOrientationShowState| {
            finish(s, generation, result, reading);
        }));
    };

    // 未復元の固定が残っているうちは、満たされて見えても成功にしない
    // （残留ロックは復元で打ち消されるため）。OS の状態も重ねて変えない。
    if d.pending_restore.is_some() {
        send_finish(Err(failed_restore()), before);
        return;
    }
    // 同じ固定の再依頼は OS を呼ばずに成功にする（読み戻しで既に満たされているときだけ）。
    if before
        .as_ref()
        .is_ok_and(|r| lock_satisfied(core_target, r))
    {
        send_finish(Ok(()), before);
        return;
    }
    if !imp.can_lock() {
        send_finish(Err(OrientationFailure::Unsupported), before);
        return;
    }
    // 直前値が読めないと、期限切れで戻す先が分からず元の固定を失う。OS を変えず読み取り失敗で終える。
    let previous = match before.as_ref() {
        Ok(r) => r.lock.map(from_core),
        Err(e) => {
            let failure = e.clone();
            send_finish(Err(failure), before);
            return;
        }
    };
    match imp.request_lock(target) {
        Err(e) => {
            let failure = to_failure(e);
            send_finish(Err(failure), read_core(imp));
        }
        Ok(()) => {
            d.watch = Some(Watch {
                request_id: SLOT.begin(),
                generation,
                target,
                previous,
                started: now,
            });
            sender.request_repaint_after(request_slot::POLL_INTERVAL);
        }
    }
}

/// 確認待ちを 1 歩進める。期限判定を一致判定より先に行う（期限後に一致しても成功にしない）。
///
/// 期限切れで戻しに失敗したときは、未復元の戻し先を `Some` で返す（呼び出し側が保持して再試行する）。
#[cfg(not(target_arch = "wasm32"))]
fn watch_step(imp: &dyn ScreenOrientation, now: Instant, w: &Watch) -> Option<Option<Orientation>> {
    let core_target = w.target.map(to_core);
    if now.saturating_duration_since(w.started) >= CONFIRM_TIMEOUT {
        // 結果を届ける前に、固定の希望を直前の値へ戻す。失敗は握りつぶさず利用者へ伝える。
        let (restored, reading) = restore_lock(imp, w.previous);
        SLOT.deliver(
            w.request_id,
            Outcome {
                generation: w.generation,
                result: Err(if restored {
                    failed_not_satisfied(w.target)
                } else {
                    failed_restore()
                }),
                reading,
            },
        );
        return (!restored).then_some(w.previous);
    }
    let reading = read_core(imp);
    if reading
        .as_ref()
        .is_ok_and(|r| lock_satisfied(core_target, r))
    {
        SLOT.deliver(
            w.request_id,
            Outcome {
                generation: w.generation,
                result: Ok(()),
                reading,
            },
        );
    }
    // 読み取りが失敗している間、または未一致の間は期限まで待つ。
    None
}

/// 要求が無いときの間隔つき pull。
#[cfg(not(target_arch = "wasm32"))]
fn pull(
    state: &ScreenOrientationShowState,
    sender: &CompletionSender<ScreenOrientationShowState>,
    imp: &dyn ScreenOrientation,
    now: Instant,
    viewport: (f32, f32),
    d: &mut Driver,
) {
    if !wants_read(state) || state.busy() {
        return;
    }
    let since = d.last_read.map(|prev| now.saturating_duration_since(prev));
    let viewport_changed = d.last_viewport != Some(viewport);
    match since {
        Some(elapsed) if elapsed < READ_INTERVAL && !viewport_changed => {
            // 読まない分岐でも次回の読み取りを予約する（契約表 4）。
            sender.request_repaint_after(READ_INTERVAL - elapsed);
        }
        _ => {
            let result = read_core(imp);
            let keep_polling = result.is_ok();
            // 失敗時は間隔ゲートを残さず、利用者の明示 reload を即時に読めるようにする。
            d.last_read = keep_polling.then_some(now);
            d.last_viewport = keep_polling.then_some(viewport);
            // 状態が変わらないなら送らない（毎秒の無駄な反映を避ける）。
            let mut next = state.clone();
            apply_read(&mut next, result.clone());
            if next != *state {
                let _ = sender.send(Box::new(move |s: &mut ScreenOrientationShowState| {
                    apply_read(s, result);
                }));
            }
            sender.request_repaint_after(if keep_polling {
                READ_INTERVAL
            } else {
                Duration::ZERO
            });
        }
    }
}

/// `registry.rs` の `effect` 区画から `screen_orientation_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn screen_orientation_show_effect(
    state: &ScreenOrientationShowState,
    sender: &CompletionSender<ScreenOrientationShowState>,
) {
    let mut driver = DRIVER.lock().unwrap_or_else(|p| p.into_inner());
    drive(
        state,
        sender,
        platform_screen_orientation().as_ref(),
        Instant::now(),
        sender.host_view().viewport_size().unwrap_or_default(),
        &mut driver,
    );
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 挙動は移す前の `fandhe-web-dom` と同じ: 固定は effect の同期区間で全画面へ入り（transient activation を保つ）、
/// `lock()` の resolve と読み戻しで確定する。期限は呼び出し開始から `CONFIRM_TIMEOUT`（`performance.now()`）。
/// 失敗・期限切れ・破棄の後は固定の希望を残さない。マウントごとの発送済み世代で二重に発送しない。
#[cfg(target_arch = "wasm32")]
pub fn screen_orientation_show_effect(
    state: &fandhe_core::screens::screen_orientation_show::ScreenOrientationShowState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::screen_orientation_show::ScreenOrientationShowState,
    >,
) {
    dom::effect(state, applier);
}

/// wasm32 版 effect の中身。購読・タイマー・保留中の要求・全画面の持ち主をマウントごとに持ち、破棄時に解放する。
/// ブラウザ呼び出しと固定の記録は `web.rs`（公開入口と共有）。
#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_core::screens::screen_orientation_show::{
        LockRequest, NOT_LOCKED_REASON, Orientation, OrientationFailure, ReadState, Reading,
        ScreenOrientationShowState, apply_read, finish, lock_satisfied, mark_applying,
        take_request,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use js_sys::{Function, Promise};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{from_core, to_core};
    use crate::contract::CONFIRM_TIMEOUT;
    use crate::error::ScreenOrientationError;
    use crate::web::{
        self, bump_fs_epoch, exit_fullscreen_now, exit_fullscreen_promise, expired, fullscreen,
        fullscreen_release_allowed, now_ms, orientation_obj, race_with_timeout, restore_to_record,
    };

    type State = ScreenOrientationShowState;

    /// 固定が拒否されたときの固定文言。
    const LOCK_REJECTED: &str = "ブラウザが向きの固定を拒否しました";
    /// 全画面への切り替えが拒否されたときの固定文言。
    const FULLSCREEN_REJECTED: &str = "ブラウザが全画面への切り替えを拒否しました";
    /// 解除に失敗したときの固定文言。
    const UNLOCK_FAILED: &str = "向きの固定を解除できませんでした";
    /// 向きを読み取れなかったときの固定文言。
    const READ_FAILED: &str = "画面の向きを読み取れませんでした";
    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "screen-orientation";

    /// 固定の確認待ち 1 件。タイマーは期限の予約で、結果を確定するときに止める。
    struct Pending {
        generation: u64,
        target: Orientation,
        /// 依頼前の固定。失敗時に戻す先。
        before: Option<Orientation>,
        started_ms: f64,
        timer: (i32, Closure<dyn FnMut()>),
    }

    #[derive(Default)]
    struct Entry {
        /// 発送済みの世代（同じ世代を二度渡さない）。
        started: Option<u64>,
        pending: Option<Pending>,
        /// この画面が入れた全画面か（解除・失敗時にこれだけを抜ける）。
        own_fullscreen: bool,
        /// 失敗後の復元 `lock()` を待っている世代。解除・破棄で `None` にして無効化する。
        restoring: Option<u64>,
        /// `change`・`fullscreenchange`・`pageshow` で共有する読み直し。
        on_change: Option<Closure<dyn FnMut()>>,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 既存の Entry にだけ作用する。破棄済みマウントでは `None`（再生成して漏らさない）。
    fn with<R>(id: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|e| e.borrow_mut().get_mut(&id).map(f))
    }

    fn recorded() -> Option<Orientation> {
        web::recorded().map(to_core)
    }

    fn set_record(id: u64, o: Orientation) {
        web::set_record(Some((id, from_core(o))));
    }

    fn lock_js(o: Orientation) -> Result<Promise, JsValue> {
        web::lock_js(from_core(o))
    }

    /// `lock()` の例外名を失敗の種別へ写す。`NotSupportedError` だけが `Unsupported`。
    fn failure_from_error_name(name: &str) -> OrientationFailure {
        match web::lock_error(name) {
            ScreenOrientationError::Unsupported(_) => OrientationFailure::Unsupported,
            _ => OrientationFailure::Failed(LOCK_REJECTED.to_string()),
        }
    }

    /// 現在の読み戻し。`screen.orientation` が無ければ `Unsupported`。
    fn read_now() -> Result<Reading, OrientationFailure> {
        match web::reading() {
            Ok(r) => Ok(Reading {
                orientation: to_core(r.orientation),
                angle: r.rotation.degrees(),
                lock: r.lock.map(to_core),
                can_lock: web::lock_api_present(),
            }),
            Err(ScreenOrientationError::Unsupported(_)) => Err(OrientationFailure::Unsupported),
            Err(_) => Err(OrientationFailure::Failed(READ_FAILED.to_string())),
        }
    }

    /// この画面が入れた全画面だけを抜ける。完了待ち用の Promise を返す
    /// （終了中の全画面へ次の固定が相乗りしないよう、呼び出し側は完了まで処理中を保つ）。
    fn exit_own_fullscreen(id: u64) -> Option<Promise> {
        if with(id, |e| std::mem::take(&mut e.own_fullscreen)).unwrap_or(false) {
            exit_fullscreen_promise()
        } else {
            None
        }
    }

    /// 全画面終了（あれば）の完了を待ってから結果を届ける。待つ間も core は処理中のまま。
    fn deliver(
        applier: &Applier<State>,
        id: u64,
        generation: u64,
        res: Result<(), OrientationFailure>,
        exit: Option<Promise>,
    ) {
        let Some(p) = exit else {
            applier.apply(move |s| finish(s, generation, res, read_now()));
            return;
        };
        let a = applier.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = JsFuture::from(p).await;
            if is_live(id) {
                a.apply(move |s| finish(s, generation, res, read_now()));
            }
        });
    }

    /// 直前が未固定だった失敗の巻き戻し（同期）。
    fn rollback_unlocked(id: u64) -> Option<Promise> {
        let _ = web::unlock_js();
        web::set_record(None);
        exit_own_fullscreen(id)
    }

    /// 直前が固定済みだった失敗の巻き戻し。復元 `lock()` を期限付きで待ち、確定してから
    /// 結果を届ける（復元が保留のまま次の要求を受け付けない。契約表 2・3・9）。
    /// 待つ間に解除・破棄で世代（`restoring`）が変わったら、遅れて resolve した復元は
    /// 現在の記録へ揃え直す。
    fn rollback_locked(
        applier: &Applier<State>,
        id: u64,
        generation: u64,
        b: Orientation,
        res: Result<(), OrientationFailure>,
    ) {
        web::set_record(None);
        with(id, |e| e.restoring = Some(generation));
        let a = applier.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let ok = match lock_js(b) {
                Ok(pr) => match JsFuture::from(race_with_timeout(&pr)).await {
                    Ok(v) => {
                        let timed_out = v.as_string().as_deref() == Some("timeout");
                        if timed_out {
                            // 期限後も元の復元 Promise を最後まで監視し、成立したら
                            // その時点の記録へ揃える（解除・再固定を取りこぼさない）。
                            wasm_bindgen_futures::spawn_local(async move {
                                if JsFuture::from(pr).await.is_ok() {
                                    restore_to_record();
                                }
                            });
                        }
                        !timed_out
                    }
                    Err(_) => false,
                },
                Err(_) => false,
            };
            let current =
                is_live(id) && with(id, |e| e.restoring == Some(generation)).unwrap_or(false);
            if !current {
                // 解除・破棄が先に走った。遅れて効いた復元を現在の記録へ揃える。
                if ok {
                    restore_to_record();
                }
                return;
            }
            with(id, |e| e.restoring = None);
            if ok {
                if web::record().is_none() {
                    set_record(id, b);
                }
                a.apply(move |s| finish(s, generation, res, read_now()));
            } else {
                let exit = rollback_unlocked(id);
                deliver(&a, id, generation, res, exit);
            }
        });
    }

    /// 保留中の要求を確定する。タイマーを止め、失敗なら希望を戻してから結果を届ける
    /// （状態確定 → 通知の順、契約表 2・9）。
    fn complete(applier: &Applier<State>, id: u64, result: Result<(), OrientationFailure>) {
        let Some(Some(p)) = with(id, |e| e.pending.take()) else {
            return;
        };
        if let Some(w) = web_sys::window() {
            w.clear_timeout_with_handle(p.timer.0);
        }
        let generation = p.generation;
        if result.is_err() {
            match p.before {
                None => {
                    let exit = rollback_unlocked(id);
                    return deliver(applier, id, generation, result, exit);
                }
                Some(b) => return rollback_locked(applier, id, generation, b, result),
            }
        }
        applier.apply(move |s| finish(s, generation, result, read_now()));
    }

    /// 保留中の要求を、ブラウザの状態に触れずに終える（他の入口の lock()/unlock() に置き換えられたとき）。
    /// 固定はできていないので失敗として届け、表示は読み戻しに任せる。
    fn abandon(applier: &Applier<State>, id: u64) {
        let Some(Some(p)) = with(id, |e| e.pending.take()) else {
            return;
        };
        if let Some(w) = web_sys::window() {
            w.clear_timeout_with_handle(p.timer.0);
        }
        let generation = p.generation;
        let res = Err(OrientationFailure::Failed(NOT_LOCKED_REASON.to_string()));
        applier.apply(move |s| finish(s, generation, res, read_now()));
    }

    /// 要求が現在のもので、期限前か（`spawn_local` 再開後の再確認、契約表 2・3）。
    fn current(id: u64, generation: u64) -> bool {
        is_live(id)
            && with(id, |e| {
                e.pending.as_ref().is_some_and(|p| {
                    p.generation == generation && !expired(p.started_ms, now_ms(), CONFIRM_TIMEOUT)
                })
            })
            .unwrap_or(false)
    }

    /// 通知（`change` など）で読み直す。全画面を抜けたと分かったら記録を消し、保留中の固定が
    /// 満たされていれば確定する。
    fn on_notified(applier: &Applier<State>, id: u64) {
        // 通知経路でも期限を確認する（タイマーより先に届いた期限後の change を成功にしない）。
        let late = with(id, |e| {
            e.pending
                .as_ref()
                .is_some_and(|p| expired(p.started_ms, now_ms(), CONFIRM_TIMEOUT))
        })
        .unwrap_or(false);
        if late {
            complete(
                applier,
                id,
                Err(OrientationFailure::Failed(NOT_LOCKED_REASON.to_string())),
            );
            return;
        }
        if fullscreen() == Some(false) {
            web::set_record(None);
            with(id, |e| {
                if e.pending.is_none() {
                    e.own_fullscreen = false;
                }
            });
        }
        let reading = read_now();
        let target = with(id, |e| e.pending.as_ref().map(|p| p.target)).flatten();
        let done = match (&reading, target) {
            (Ok(r), Some(t)) => lock_satisfied(Some(t), r),
            _ => false,
        };
        if done {
            complete(applier, id, Ok(()));
        } else {
            applier.apply(move |s| apply_read(s, reading));
        }
    }

    fn orientation_target() -> Option<web_sys::EventTarget> {
        orientation_obj()?.dyn_into::<web_sys::EventTarget>().ok()
    }

    /// マウントごとに 1 度だけ購読を登録し、登録直後に 1 回読む（登録と保存の間の通知を落とさない）。
    fn install(applier: &Applier<State>, id: u64) {
        let fresh = ENTRIES.with(|e| match e.borrow_mut().entry(id) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(Entry::default());
                true
            }
            _ => false,
        });
        if !fresh {
            return;
        }
        let a = applier.clone();
        let on_change = Closure::<dyn FnMut()>::new(move || on_notified(&a, id));
        let f: &Function = on_change.as_ref().unchecked_ref();
        if let Some(w) = web_sys::window() {
            if let Some(d) = w.document() {
                let _ = d.add_event_listener_with_callback("fullscreenchange", f);
            }
            let _ = w.add_event_listener_with_callback("pageshow", f);
        }
        if let Some(t) = orientation_target() {
            let _ = t.add_event_listener_with_callback("change", f);
        }
        with(id, |e| e.on_change = Some(on_change));
        applier.apply(|s| apply_read(s, read_now()));
    }

    /// 解除。`unlock()` を同期に呼び、記録を消し、この画面が入れた全画面だけを抜ける。
    fn start_unlock(applier: &Applier<State>, id: u64, generation: u64) {
        let ok = web::unlock_js().is_ok();
        web::set_record(None);
        with(id, |e| e.restoring = None);
        let exit = exit_own_fullscreen(id);
        let res = if ok {
            Ok(())
        } else {
            Err(OrientationFailure::Failed(UNLOCK_FAILED.to_string()))
        };
        // 全画面終了の完了まで処理中を保ち、次の固定が終了中の全画面に相乗りしないようにする。
        applier.apply(move |s| mark_applying(s, generation));
        deliver(applier, id, generation, res, exit);
    }

    fn finish_now(applier: &Applier<State>, generation: u64, res: Result<(), OrientationFailure>) {
        applier.apply(move |s| {
            mark_applying(s, generation);
            finish(s, generation, res, read_now());
        });
    }

    fn start_lock(applier: &Applier<State>, id: u64, generation: u64, target: Orientation) {
        // 依頼前に読む。読めなければ API を呼ばない。
        let before = match read_now() {
            Ok(r) => r,
            Err(e) => return finish_now(applier, generation, Err(e)),
        };
        if lock_satisfied(Some(target), &before) {
            return finish_now(applier, generation, Ok(()));
        }
        if !before.can_lock {
            return finish_now(applier, generation, Err(OrientationFailure::Unsupported));
        }
        let not_locked = || OrientationFailure::Failed(NOT_LOCKED_REASON.to_string());
        // 期限は呼び出し開始が起点。先に予約し、以降の全経路を complete で一度だけ確定する。
        let a = applier.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            complete(
                &a,
                id,
                Err(OrientationFailure::Failed(NOT_LOCKED_REASON.to_string())),
            )
        });
        let started_ms = now_ms();
        let handle = web_sys::window().and_then(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                CONFIRM_TIMEOUT.as_millis() as i32,
            )
            .ok()
        });
        let Some(handle) = handle else {
            return finish_now(applier, generation, Err(not_locked()));
        };
        with(id, |e| {
            e.pending = Some(Pending {
                generation,
                target,
                before: before.lock,
                started_ms,
                timer: (handle, cb),
            })
        });
        applier.apply(move |s| mark_applying(s, generation));
        // transient activation を保つため、全画面への切り替えはここ（同期）で呼ぶ。
        let mut fs_promise = None;
        let mut fs_epoch = 0;
        if fullscreen() != Some(true) {
            match web::request_fullscreen() {
                Ok(p) => {
                    with(id, |e| e.own_fullscreen = true);
                    fs_epoch = bump_fs_epoch();
                    fs_promise = p;
                }
                Err(_) => {
                    complete(
                        applier,
                        id,
                        Err(OrientationFailure::Failed(FULLSCREEN_REJECTED.to_string())),
                    );
                    return;
                }
            }
        }
        let a = applier.clone();
        wasm_bindgen_futures::spawn_local(async move {
            if let Some(p) = fs_promise {
                let ok = JsFuture::from(p).await.is_ok();
                if !current(id, generation) {
                    if ok {
                        // 遅れて成立した全画面は、この要求が入れたもの。後続の要求が無ければ抜ける。
                        let live = is_live(id);
                        let late_same = live
                            && with(id, |e| {
                                e.pending
                                    .as_ref()
                                    .is_some_and(|p| p.generation == generation)
                            })
                            .unwrap_or(false);
                        if late_same {
                            complete(
                                &a,
                                id,
                                Err(OrientationFailure::Failed(NOT_LOCKED_REASON.to_string())),
                            );
                        } else {
                            let owned = fullscreen_release_allowed(fs_epoch, web::fs_epoch());
                            let free = owned
                                && (!live
                                    || (recorded().is_none()
                                        && with(id, |e| {
                                            e.pending.is_none() && e.restoring.is_none()
                                        })
                                        .unwrap_or(true)));
                            if free {
                                exit_fullscreen_now();
                            } else {
                                // 後続の固定がこの全画面に依存している。落とさず、以後の解除で抜ける。
                                with(id, |e| e.own_fullscreen = true);
                            }
                        }
                    }
                    return;
                }
                if !ok {
                    complete(
                        &a,
                        id,
                        Err(OrientationFailure::Failed(FULLSCREEN_REJECTED.to_string())),
                    );
                    return;
                }
            }
            // 既に全画面の経路でも、破棄・世代交代・期限後に lock() を呼ばない（契約表 2・3）。
            if !current(id, generation) {
                return;
            }
            let pr = match lock_js(target) {
                Ok(pr) => pr,
                Err(e) => {
                    complete(&a, id, Err(failure_from_error_name(&web::error_name(&e))));
                    return;
                }
            };
            let seq = web::lock_seq();
            let res = JsFuture::from(pr).await;
            // この後に lock()/unlock() が呼ばれていれば（公開入口を含む）、ブラウザでは後の呼び出しが勝つ。
            let superseded = web::lock_seq() != seq;
            if !current(id, generation) {
                // 期限後・破棄後に resolve した lock を放置せず、現在の記録へ揃える（後の呼び出しがあればそれに任せる）。
                if res.is_ok() && !superseded {
                    restore_to_record();
                }
                return;
            }
            match res {
                Ok(_) => {
                    set_record(id, target);
                    // 未到達なら change か期限を待つ。
                    on_notified(&a, id);
                }
                // 後の呼び出しに置き換えられた。巻き戻すと後の要求を中断するので、画面の保留だけを終える。
                Err(e)
                    if superseded && !web::restore_rejection_is_failure(&web::error_name(&e)) =>
                {
                    abandon(&a, id);
                }
                Err(e) => complete(&a, id, Err(failure_from_error_name(&web::error_name(&e)))),
            }
        });
    }

    fn start(applier: &Applier<State>, id: u64, req: LockRequest) {
        let generation = req.generation;
        let fresh = with(id, |e| {
            let fresh = e.started != Some(generation);
            e.started = Some(generation);
            fresh
        })
        .unwrap_or(false);
        if !fresh {
            return;
        }
        match req.target {
            Some(t) => start_lock(applier, id, generation, t),
            None => start_unlock(applier, id, generation),
        }
    }

    /// 要求が無ければ読み取り前のときだけ 1 回読む（失敗・非対応では再読込しない、契約表 4）。
    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release(RELEASE_KEY, release_mount);
        let id = applier.mount_id();
        install(applier, id);
        if let Some(req) = take_request(state) {
            start(applier, id, req);
            return;
        }
        if matches!(state.read_state(), ReadState::Unread) && !state.busy() {
            applier.apply(|s| apply_read(s, read_now()));
        }
    }

    /// マウント破棄時にリスナー・タイマー・固定を解放する（`fandhe_platform_web::on_mount_release`）。
    fn release_mount(mount_id: u64) {
        let Some(mut entry) = ENTRIES.with(|e| e.borrow_mut().remove(&mount_id)) else {
            return;
        };
        let win = web_sys::window();
        let had_pending = entry.pending.is_some() || entry.restoring.is_some();
        if let (Some(p), Some(w)) = (entry.pending.take(), &win) {
            w.clear_timeout_with_handle(p.timer.0);
        }
        if let Some(cb) = entry.on_change.take() {
            let f: &Function = cb.as_ref().unchecked_ref();
            if let Some(w) = &win {
                if let Some(d) = w.document() {
                    let _ = d.remove_event_listener_with_callback("fullscreenchange", f);
                }
                let _ = w.remove_event_listener_with_callback("pageshow", f);
            }
            if let Some(t) = orientation_target() {
                let _ = t.remove_event_listener_with_callback("change", f);
            }
        }
        // このマウントの固定（進行中を含む）と、この画面が入れた全画面だけを解く。ベストエフォート。
        let owns = web::record().is_some_and(|(o, _)| o == mount_id);
        if owns || had_pending {
            let _ = web::unlock_js();
            if owns {
                web::set_record(None);
            }
        }
        if entry.own_fullscreen {
            exit_fullscreen_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{OrientationReading, Rotation};
    use fandhe_core::screens::screen_orientation_show::{
        FAILED_PREFIX, LOCKED_LANDSCAPE_STATUS, LOCKED_PORTRAIT_STATUS, NOT_LOCKED_STATUS,
        ReadState, error_text, lock_landscape, lock_portrait, lock_text, unlock,
    };
    use std::sync::mpsc::Receiver;

    /// `SLOT` が static のため、テストは直列化してから初期化する。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn guard() -> std::sync::MutexGuard<'static, ()> {
        let g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        SLOT.reset();
        g
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _: Duration) {}
    }

    type Rx = Receiver<fandhe_runtime::Completion<ScreenOrientationShowState>>;
    const VP: (f32, f32) = (400.0, 800.0);

    fn sender_with_channel() -> (CompletionSender<ScreenOrientationShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    fn apply_all(rx: &Rx, s: &mut ScreenOrientationShowState) {
        while let Ok(c) = rx.try_recv() {
            c(s);
        }
    }

    /// 呼び出しを記録し、挙動を差し込める Fake。
    struct Fake {
        orientation: Mutex<Orientation>,
        lock: Mutex<Option<Orientation>>,
        /// 真なら固定の依頼で実際の向きも変わる。偽なら希望だけが変わる（嘘の成功の再現）。
        follow: bool,
        can_lock: bool,
        fail_request: Mutex<Option<ScreenOrientationError>>,
        fail_read: Mutex<bool>,
        /// 真なら解除（`None`）の依頼を `Ok` で受けるが、OS の希望は変えない（受理しただけの再現）。
        ignore_unlock: Mutex<bool>,
        calls: Mutex<Vec<Option<Orientation>>>,
        reads: Mutex<usize>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                orientation: Mutex::new(Orientation::Portrait),
                lock: Mutex::new(None),
                follow: true,
                can_lock: true,
                fail_request: Mutex::new(None),
                fail_read: Mutex::new(false),
                ignore_unlock: Mutex::new(false),
                calls: Mutex::new(Vec::new()),
                reads: Mutex::new(0),
            }
        }

        fn calls(&self) -> Vec<Option<Orientation>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ScreenOrientation for Fake {
        fn read(&self) -> Result<OrientationReading, ScreenOrientationError> {
            *self.reads.lock().unwrap() += 1;
            if *self.fail_read.lock().unwrap() {
                return Err(ScreenOrientationError::Internal("x"));
            }
            Ok(OrientationReading {
                orientation: *self.orientation.lock().unwrap(),
                rotation: Rotation::Deg0,
                lock: *self.lock.lock().unwrap(),
            })
        }
        fn request_lock(&self, target: Option<Orientation>) -> Result<(), ScreenOrientationError> {
            self.calls.lock().unwrap().push(target);
            if let Some(e) = self.fail_request.lock().unwrap().take() {
                return Err(e);
            }
            if target.is_none() && *self.ignore_unlock.lock().unwrap() {
                return Ok(());
            }
            *self.lock.lock().unwrap() = target;
            if self.follow
                && let Some(t) = target
            {
                *self.orientation.lock().unwrap() = t;
            }
            Ok(())
        }
        fn can_lock(&self) -> bool {
            self.can_lock
        }
    }

    /// 読み取り済み（解除、縦）の状態にして返す。
    fn ready(
        tx: &CompletionSender<ScreenOrientationShowState>,
        rx: &Rx,
        fake: &Fake,
        d: &mut Driver,
    ) -> ScreenOrientationShowState {
        let mut s = ScreenOrientationShowState::default();
        drive(&s, tx, fake, Instant::now(), VP, d);
        apply_all(rx, &mut s);
        assert!(matches!(s.read_state(), ReadState::Read(_)));
        s
    }

    #[test]
    fn no_request_and_no_change_sends_nothing() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let t0 = Instant::now();
        let mut s = ScreenOrientationShowState::default();
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, VP, &mut d);
        assert!(rx.try_recv().is_err());
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn lock_and_unlock_round_trip() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(100), VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(lock_text(&s), LOCKED_LANDSCAPE_STATUS);
        assert!(error_text(&s).is_empty());

        unlock(&mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(200), VP, &mut d);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(300), VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(lock_text(&s), NOT_LOCKED_STATUS);
        assert_eq!(fake.calls(), vec![Some(Orientation::Landscape), None]);
    }

    #[test]
    fn lie_ok_is_not_confirmed_before_deadline_and_fails_after() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.follow = false;
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_secs(1), VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(s.applying(), "期限前は確定しない");
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(!s.applying());
        assert!(error_text(&s).contains(NOT_LOCKED_REASON));
        assert_ne!(lock_text(&s), LOCKED_LANDSCAPE_STATUS);
        // 固定の依頼のあと、直前の値（解除）へ戻す依頼が出ている。
        assert_eq!(fake.calls(), vec![Some(Orientation::Landscape), None]);
    }

    #[test]
    fn expired_lock_restores_previous_portrait_lock() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.follow = false;
        *fake.lock.lock().unwrap() = Some(Orientation::Portrait);
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(!s.applying());
        assert!(error_text(&s).contains(NOT_LOCKED_REASON));
        // 期限切れの復元は、解除ではなく直前の値（縦固定）へ戻す。
        assert_eq!(
            fake.calls(),
            vec![Some(Orientation::Landscape), Some(Orientation::Portrait)]
        );
        assert_eq!(*fake.lock.lock().unwrap(), Some(Orientation::Portrait));
    }

    #[test]
    fn read_failure_before_request_changes_nothing() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        *fake.fail_read.lock().unwrap() = true;
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, Instant::now(), VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(!s.applying());
        assert!(d.watch.is_none());
        assert!(fake.calls().is_empty(), "OS の固定を変えない");
    }

    #[test]
    fn restore_failure_is_reported_and_retried() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.follow = false;
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        *fake.fail_request.lock().unwrap() = Some(ScreenOrientationError::Internal("x"));
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(!s.applying());
        assert!(error_text(&s).contains(RESTORE_FAILED_REASON));
        assert_eq!(d.pending_restore, Some(None));
        // 次のフレームで再試行し、成功すれば保持を解く。
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        assert_eq!(d.pending_restore, None);
        assert_eq!(fake.calls().last(), Some(&None));
        // 復元に成功したら、画面の「元に戻せません」表示も消える。
        apply_all(&rx, &mut s);
        assert!(!error_text(&s).contains(RESTORE_FAILED_REASON));
    }

    #[test]
    fn restore_success_after_retry_keeps_original_failure() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.follow = false;
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        *fake.fail_request.lock().unwrap() = Some(ScreenOrientationError::Internal("x"));
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(error_text(&s).contains(RESTORE_FAILED_REASON));
        // 再試行で復元に成功しても、固定要求の失敗は消さず元の未達の表示へ戻す。
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(d.pending_restore, None);
        assert!(!error_text(&s).contains(RESTORE_FAILED_REASON));
        assert!(error_text(&s).contains(NOT_LOCKED_REASON));
    }

    #[test]
    fn restore_ok_but_not_read_back_stays_pending() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.follow = false;
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        // 復元依頼は Ok を返すが、読み戻すと元の固定が残っている。
        *fake.ignore_unlock.lock().unwrap() = true;
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(error_text(&s).contains(RESTORE_FAILED_REASON));
        assert_eq!(d.pending_restore, Some(None), "初回の復元でも保持する");
        // 再試行も Ok だが読み戻しで確認できない間は保持し、表示も消さない。
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(d.pending_restore, Some(None));
        assert!(error_text(&s).contains(RESTORE_FAILED_REASON));
        // 読み戻しが失敗しても握りつぶさず保持する。
        *fake.ignore_unlock.lock().unwrap() = false;
        *fake.fail_read.lock().unwrap() = true;
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        assert_eq!(d.pending_restore, Some(None));
        // 読み戻しで復元を確認できたら解く。
        *fake.fail_read.lock().unwrap() = false;
        drive(&s, &tx, &fake, t0 + CONFIRM_TIMEOUT, VP, &mut d);
        assert_eq!(d.pending_restore, None);
    }

    #[test]
    fn satisfied_lock_is_not_success_while_restore_pending() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        // OS に横固定が残っている状態で、復元が未完了。
        *fake.orientation.lock().unwrap() = Orientation::Landscape;
        *fake.lock.lock().unwrap() = Some(Orientation::Landscape);
        d.pending_restore = Some(None);
        *fake.fail_request.lock().unwrap() = Some(ScreenOrientationError::Internal("x"));
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, Instant::now(), VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(error_text(&s).contains(RESTORE_FAILED_REASON));
        assert_eq!(d.pending_restore, Some(None));
    }

    #[test]
    fn match_after_deadline_still_fails() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        // 一致しているが、確認が期限後になった。
        drive(
            &s,
            &tx,
            &fake,
            t0 + CONFIRM_TIMEOUT + Duration::from_secs(1),
            VP,
            &mut d,
        );
        apply_all(&rx, &mut s);
        assert!(error_text(&s).starts_with(FAILED_PREFIX));
        assert_ne!(lock_text(&s), LOCKED_LANDSCAPE_STATUS);
        assert_eq!(fake.calls().last(), Some(&None));
    }

    #[test]
    fn same_lock_again_does_not_call_os() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_portrait(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(100), VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(lock_text(&s), LOCKED_PORTRAIT_STATUS);
        assert_eq!(fake.calls().len(), 1);
        lock_portrait(&mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(200), VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(fake.calls().len(), 1, "同じ固定の再依頼は OS を呼ばない");
        assert_eq!(lock_text(&s), LOCKED_PORTRAIT_STATUS);
        assert!(error_text(&s).is_empty());
    }

    #[test]
    fn request_error_fails_and_sets_no_watch() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        *fake.fail_request.lock().unwrap() = Some(ScreenOrientationError::Internal("x"));
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, Instant::now(), VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(d.watch.is_none());
        assert!(SLOT.snapshot().is_none());
        assert!(error_text(&s).starts_with(FAILED_PREFIX));
        assert_eq!(lock_text(&s), NOT_LOCKED_STATUS);
    }

    #[test]
    fn contract_violating_errors_never_succeed() {
        for e in [
            ScreenOrientationError::PermissionDenied("x"),
            ScreenOrientationError::Cancelled("x"),
            ScreenOrientationError::InvalidInput("x"),
        ] {
            let _g = guard();
            let (tx, rx) = sender_with_channel();
            let fake = Fake::new();
            let mut d = Driver::default();
            let mut s = ready(&tx, &rx, &fake, &mut d);
            *fake.fail_request.lock().unwrap() = Some(e);
            lock_landscape(&mut s);
            drive(&s, &tx, &fake, Instant::now(), VP, &mut d);
            apply_all(&rx, &mut s);
            assert!(error_text(&s).starts_with(FAILED_PREFIX));
            assert_eq!(lock_text(&s), NOT_LOCKED_STATUS);
        }
    }

    #[test]
    fn stale_watch_is_dropped_without_finish() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.follow = false;
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        let t0 = Instant::now();
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        assert!(d.watch.is_some());
        // 画面側の状態が差し替わり、処理中でなくなったあとの確認待ちは捨てる（結果は返さない）。
        let fresh = ScreenOrientationShowState::default();
        drive(&fresh, &tx, &fake, t0 + CONFIRM_TIMEOUT * 2, VP, &mut d);
        assert!(d.watch.is_none());
        assert!(SLOT.snapshot().is_none());
        // 期限を過ぎていても、捨てた確認待ちから固定の戻し依頼は出ない。
        assert_eq!(fake.calls(), vec![Some(Orientation::Landscape)]);
    }

    #[test]
    fn unsupported_implementation_never_succeeds() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut s = ScreenOrientationShowState::default();
        let mut d = Driver::default();
        let stub = crate::contract::UnsupportedScreenOrientation;
        drive(&s, &tx, &stub, Instant::now(), VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(s.read_state(), &ReadState::Unsupported);
        assert!(!wants_read(&s));
    }

    #[test]
    fn cannot_lock_makes_no_request() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let mut fake = Fake::new();
        fake.can_lock = false;
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        // 画面側が can_lock = false のときは要求自体が立たず、OS も呼ばれない。
        lock_portrait(&mut s);
        unlock(&mut s);
        assert!(take_request(&s).is_none());
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn runtime_unsupported_lock_keeps_reading_and_hides_buttons() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let mut s = ready(&tx, &rx, &fake, &mut d);
        // Safari のように、固定できると読めたのに実行時 Unsupported を返す環境。
        *fake.fail_request.lock().unwrap() = Some(ScreenOrientationError::Unsupported("x"));
        lock_landscape(&mut s);
        drive(&s, &tx, &fake, Instant::now(), VP, &mut d);
        apply_all(&rx, &mut s);
        let ReadState::Read(r) = s.read_state() else {
            panic!("読み取りが残っていない");
        };
        assert!(!r.can_lock);
        assert_eq!(lock_text(&s), NOT_LOCKED_STATUS);
        assert!(error_text(&s).is_empty());
        lock_portrait(&mut s);
        assert!(take_request(&s).is_none());
    }

    #[test]
    fn failed_read_does_not_succeed_or_reschedule() {
        let _g = guard();
        let (tx, rx) = sender_with_channel();
        let fake = Fake::new();
        *fake.fail_read.lock().unwrap() = true;
        let mut d = Driver::default();
        let mut s = ScreenOrientationShowState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, VP, &mut d);
        apply_all(&rx, &mut s);
        assert_eq!(s.read_state(), &ReadState::Failed);
        assert!(d.last_read.is_none());
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 3, VP, &mut d);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pull_respects_interval_and_viewport_change() {
        let _g = guard();
        let (tx, _rx) = sender_with_channel();
        let fake = Fake::new();
        let mut d = Driver::default();
        let s = ScreenOrientationShowState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, VP, &mut d);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(400), VP, &mut d);
        assert_eq!(*fake.reads.lock().unwrap(), 1);
        // 回転で画面サイズが変わると、間隔内でも即時に読む。
        drive(
            &s,
            &tx,
            &fake,
            t0 + Duration::from_millis(500),
            (800.0, 400.0),
            &mut d,
        );
        assert_eq!(*fake.reads.lock().unwrap(), 2);
        drive(
            &s,
            &tx,
            &fake,
            t0 + Duration::from_millis(600),
            (800.0, 400.0),
            &mut d,
        );
        assert_eq!(*fake.reads.lock().unwrap(), 2);
        drive(
            &s,
            &tx,
            &fake,
            t0 + Duration::from_millis(1500),
            (800.0, 400.0),
            &mut d,
        );
        assert_eq!(*fake.reads.lock().unwrap(), 3);
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn fallback_implementation_never_succeeds() {
        let imp = platform_screen_orientation();
        assert!(imp.read().is_err());
        assert!(imp.request_lock(Some(Orientation::Portrait)).is_err());
        assert!(imp.request_lock(None).is_err());
        assert!(!imp.can_lock());
    }
}

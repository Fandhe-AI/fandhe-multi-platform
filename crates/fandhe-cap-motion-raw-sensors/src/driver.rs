//! Phase 11 の拡充ループ（親 #180、Issue #898）「ジャイロ・磁気・線形加速度」の effect ドライバ。
//! `fandhe_core::screens::motion_raw_sensors_show`（端末依存ゼロ）の種類ごとの `wanted` の立ち上がりで
//! `crate::contract::MotionRawSensors::start`、立ち下がりで `stop` を呼び、購読中は
//! [`READ_INTERVAL`] ごとに `read` して結果を注入する（`registry.rs` の `effect` 区画から
//! 毎フレーム同期に呼ばれる）。`fandhe-cap-environment-sensors` の `driver.rs` と同型の間隔つき pull を種類ごとに回す。
//!
//! **間隔つき pull**: 最終読取から `READ_INTERVAL` 未満なら OS を読まず残り時間で再描画を予約する。
//! 読んだら送信を省く分岐でも次回を必ず予約する（契約表 4）。待機（購読なし）では予約しない。
//! 期限（値が届かない場合の失敗化）と背景遷移の処理は持たない。背景遷移は各 OS の実装が OS の事実で扱う。
//!
//! 失敗（開始失敗・読み取り失敗）を確定する前に必ず `stop(kind)` する（契約表 3・9）。
//! 完了は読み取り時の `session` を持たせ、古い世代の完了は画面側で捨てられる。
//! 1 つの種類の失敗で他の種類を止めない。判定と状態更新は `DRIVER` のロックの内側で行い、
//! 経路はこのドライバ 1 本に集約する（契約表 2・11）。
//!
//! dispatch（[`platform_motion_raw_sensors`]）は全対象 OS の最終形。iOS・Android・Windows は各 OS モジュール
//! （#900・#901・#899）、Web（wasm32）は `src/web.rs` の `WebMotionRawSensors`（#902。#1506 で `fandhe-web-dom` から移した）、
//! macOS・Linux は `UnsupportedMotionRawSensors` 固定。
//!
//! wasm32 の画面 effect は DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、
//! 再描画のたびではなく `setInterval(READ_INTERVAL)` で読む（`std::time::Instant` は wasm32 で panic するため、
//! 上の間隔つき pull の `drive` と `motion_raw_sensors_show_effect` は native に限る）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(any(
    target_os = "windows",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedMotionRawSensors;
use crate::contract::{MotionRawSensors, RawKind, RawReading, RawSensorFailure, RawUnit};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{READ_INTERVAL, validate_reading};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::motion_raw_sensors_show::{
    MotionRawSensorsShowState, RawSensorView, apply_failure, apply_reading, display_equal,
};
use fandhe_core::screens::motion_raw_sensors_show::{
    RawFailureView, RawKindView, RawReadingView, RawUnitView,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す（プロセスで 1 個。購読を二重に作らないため
/// `OnceLock` で保持する）。
pub fn platform_motion_raw_sensors() -> Arc<dyn MotionRawSensors> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn MotionRawSensors>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "windows")]
            {
                crate::windows::implementation()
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
                Arc::new(crate::web::WebMotionRawSensors)
            }
            #[cfg(not(any(
                target_os = "windows",
                target_os = "ios",
                target_os = "android",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(UnsupportedMotionRawSensors)
            }
        })
        .clone()
}

fn to_kind_view(k: RawKind) -> RawKindView {
    match k {
        RawKind::AngularVelocity => RawKindView::AngularVelocity,
        RawKind::MagneticField => RawKindView::MagneticField,
        RawKind::LinearAcceleration => RawKindView::LinearAcceleration,
    }
}

fn to_view(r: RawReading) -> RawReadingView {
    RawReadingView {
        x: r.x,
        y: r.y,
        z: r.z,
        unit: match r.unit {
            RawUnit::RadPerSec => RawUnitView::RadPerSec,
            RawUnit::DegPerSec => RawUnitView::DegPerSec,
            RawUnit::MicroTesla => RawUnitView::MicroTesla,
            RawUnit::StandardGravity => RawUnitView::StandardGravity,
            RawUnit::MetersPerSec2 => RawUnitView::MetersPerSec2,
        },
    }
}

/// 契約の失敗を画面の入力へ写す。OS 固有値は画面へ漏らさない（security.md A09）。
fn to_failure(f: RawSensorFailure) -> RawFailureView {
    match f {
        RawSensorFailure::UnsupportedOnOs => RawFailureView::UnsupportedOnOs,
        RawSensorFailure::NotPresent => RawFailureView::NotPresent,
        RawSensorFailure::PermissionDenied => RawFailureView::PermissionDenied,
        RawSensorFailure::Failed => RawFailureView::Failed,
    }
}

/// 種類ごとの記憶。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct KindDriver {
    /// OS の購読を開始済みの世代。
    started_session: Option<u64>,
    /// 失敗を送信済みの世代（画面側が反映するまで再 `start` しない）。
    failed_session: Option<u64>,
    last_read: Option<Instant>,
}

/// driver の記憶（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct DriverState {
    kinds: [KindDriver; 3],
}

#[cfg(not(target_arch = "wasm32"))]
static DRIVER: Mutex<Option<DriverState>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn send_failure(
    sender: &CompletionSender<MotionRawSensorsShowState>,
    kind: RawKindView,
    session: u64,
    f: RawFailureView,
) {
    let _ = sender.send(Box::new(move |s: &mut MotionRawSensorsShowState| {
        apply_failure(s, kind, session, f);
    }));
}

/// 全種類を順に駆動する。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &MotionRawSensorsShowState,
    sender: &CompletionSender<MotionRawSensorsShowState>,
    sensors: &dyn MotionRawSensors,
    now: Instant,
    ds: &mut DriverState,
) {
    for (i, kind) in RawKind::ALL.into_iter().enumerate() {
        drive_kind(kind, state, sender, sensors, now, &mut ds.kinds[i]);
    }
}

/// 開始・停止・間隔判定・読取・送信省略を 1 種類について行う本体
/// （テストから時刻と実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive_kind(
    kind: RawKind,
    state: &MotionRawSensorsShowState,
    sender: &CompletionSender<MotionRawSensorsShowState>,
    sensors: &dyn MotionRawSensors,
    now: Instant,
    kd: &mut KindDriver,
) {
    let view_kind = to_kind_view(kind);
    let row = state.row(view_kind);
    if !row.wanted {
        // 立ち下がり: 購読を止める。待機では再描画を予約しない。
        if kd.started_session.take().is_some() {
            sensors.stop(kind);
        }
        kd.failed_session = None;
        kd.last_read = None;
        return;
    }
    let session = row.session;
    if kd.failed_session == Some(session) {
        // 失敗を送信済み。画面側が反映するまで何もしない。
        return;
    }
    if kd.started_session != Some(session) {
        // 立ち上がり（または世代交代）: 古い購読を先に止めてから開始する。
        if kd.started_session.take().is_some() {
            sensors.stop(kind);
        }
        if let Err(e) = sensors.start(kind) {
            sensors.stop(kind);
            kd.failed_session = Some(session);
            send_failure(sender, view_kind, session, to_failure(e));
            return;
        }
        kd.started_session = Some(session);
        kd.last_read = None;
    }

    if let Some(prev) = kd.last_read {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < READ_INTERVAL {
            sender.request_repaint_after(READ_INTERVAL - elapsed);
            return;
        }
    }
    kd.last_read = Some(now);
    // 送信を省略する分岐でも次回の読み取りを予約する。
    sender.request_repaint_after(READ_INTERVAL);

    // 非有限・種類違いの単位は値なしとして扱う（実装の取りこぼしに対する多重防御）。
    let next: Option<RawReadingView> = match sensors
        .read(kind)
        .map(|o| o.and_then(|r| validate_reading(kind, r)))
    {
        Ok(r) => r.map(to_view),
        Err(e) => {
            sensors.stop(kind);
            kd.started_session = None;
            kd.failed_session = Some(session);
            send_failure(sender, view_kind, session, to_failure(e));
            return;
        }
    };

    // 表示上の値が同じなら送らない。
    let shown = match (row.view, next) {
        (RawSensorView::Live(cur), Some(n)) => display_equal(&cur, &n),
        (RawSensorView::Waiting, None) => true,
        _ => false,
    };
    if shown {
        return;
    }
    let _ = sender.send(Box::new(move |s: &mut MotionRawSensorsShowState| {
        apply_reading(s, view_kind, session, next);
    }));
}

/// `registry.rs` の `effect` 区画から `motion_raw_sensors_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn motion_raw_sensors_show_effect(
    state: &MotionRawSensorsShowState,
    sender: &CompletionSender<MotionRawSensorsShowState>,
) {
    let mut guard = DRIVER.lock().unwrap_or_else(|p| p.into_inner());
    let ds = guard.get_or_insert_with(DriverState::default);
    drive(
        state,
        sender,
        platform_motion_raw_sensors().as_ref(),
        Instant::now(),
        ds,
    );
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面が使う、マウントごとの状態。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use wasm_bindgen::prelude::*;

    use super::{to_failure, to_kind_view, to_view};
    use crate::contract::{MotionRawSensors, READ_INTERVAL, RawKind, validate_reading};
    use crate::web::{WebMotionRawSensors, hidden};
    use fandhe_core::screens::motion_raw_sensors_show::{
        MotionRawSensorsShowState as State, RawFailureView, RawKindView, RawReadingView,
        apply_failure, apply_reading, display_equal, row_text,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};

    type Failures = Vec<(RawKindView, u64, RawFailureView)>;
    type Ticker = Closure<dyn FnMut()>;

    /// 添字は [`RawKind::ALL`] の順。closure は 1 度だけ作り、世代の切り替えでは set/clear だけを行う
    /// （tick の中で失敗を確定すると apply → effect が同期で進むため、実行中の closure を drop しない。
    /// drop は `release_mount` だけ）。
    struct Entry {
        /// 動かしている世代。`None` は停止。
        active: [Option<u64>; 3],
        /// 失敗を確定済みの世代（画面が反映するまで再 `start` しない）。
        failed: [Option<u64>; 3],
        /// 最後に画面へ送った値（外側 `None` は未送信）。
        last_sent: [Option<Option<RawReadingView>>; 3],
        interval: Option<i32>,
        ticker: Closure<dyn FnMut()>,
        applier: Applier<State>,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
        /// 画面側の visibilitychange（ページ寿命で 1 本）。`web.rs` の監視は許可の応答後にしか付かないため、
        /// 許可待ちの間の非表示 → 表示でも interval を戻せるよう別に持つ。`None` は未登録、`Some(false)` は登録失敗。
        static VISIBILITY: RefCell<Option<Option<Ticker>>> = const { RefCell::new(None) };
    }

    /// 画面側の visibilitychange を 1 度だけ付ける。
    fn watch_visibility() {
        VISIBILITY.with(|v| {
            let mut v = v.borrow_mut();
            if v.is_some() {
                return;
            }
            let closure = Closure::<dyn FnMut()>::new(on_visibility);
            let ok = web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| {
                    d.add_event_listener_with_callback(
                        "visibilitychange",
                        closure.as_ref().unchecked_ref(),
                    )
                    .is_ok()
                });
            *v = Some(ok.then_some(closure));
        });
    }

    /// 非表示か。画面側の監視が付いていないときは常に `false`（外した interval を戻す経路が無いため外さない）。
    fn hidden_and_watched() -> bool {
        VISIBILITY.with(|v| matches!(*v.borrow(), Some(Some(_)))) && hidden()
    }

    /// 種類 `i` の購読を止める（冪等）。
    fn halt(e: &mut Entry, i: usize) {
        if e.active[i].take().is_some() {
            WebMotionRawSensors.stop(RawKind::ALL[i]);
        }
        e.last_sent[i] = None;
    }

    /// 表示中に動かしている種類があれば interval を張り、無い・非表示なら外す。張れなければ全種類を止めて失敗にする。
    fn sync_interval(e: &mut Entry, failures: &mut Failures) {
        let any = e.active.iter().any(Option::is_some) && !hidden_and_watched();
        let Some(w) = web_sys::window() else { return };
        match (any, e.interval) {
            (false, Some(h)) => {
                w.clear_interval_with_handle(h);
                e.interval = None;
            }
            (true, None) => {
                match w.set_interval_with_callback_and_timeout_and_arguments_0(
                    e.ticker.as_ref().unchecked_ref(),
                    READ_INTERVAL.as_millis() as i32,
                ) {
                    Ok(h) => e.interval = Some(h),
                    Err(_) => {
                        for i in 0..3 {
                            if let Some(session) = e.active[i] {
                                halt(e, i);
                                e.failed[i] = Some(session);
                                failures.push((
                                    to_kind_view(RawKind::ALL[i]),
                                    session,
                                    RawFailureView::Failed,
                                ));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn fail(applier: &Applier<State>, failures: Failures) {
        if failures.is_empty() {
            return;
        }
        // 全種類を 1 度に確定する（反映途中の effect で片方だけ再開始させない）。
        applier.apply(move |s| {
            for (kind, session, f) in failures {
                apply_failure(s, kind, session, f);
            }
        });
    }

    /// 3 行の文だけを既存の DOM へ直接書く。`p` がちょうど 3 件でなければ `false`（全再構築へ倒す）。
    fn patch_rows(root: &web_sys::Element, state: &State) -> bool {
        let Ok(ps) = root.query_selector_all("p") else {
            return false;
        };
        if ps.length() != 3 {
            return false;
        }
        for (i, kind) in RawKind::ALL.into_iter().enumerate() {
            let Some(n) = ps.item(i as u32) else {
                return false;
            };
            n.set_text_content(Some(&row_text(state, to_kind_view(kind))));
        }
        true
    }

    /// 画面側の visibilitychange から呼ばれる。非表示で interval を外して表示中の値を消し（古い値を出し続けない）、
    /// 表示へ戻ったら動かしている種類の interval を張り直す。
    fn on_visibility() {
        let hidden = hidden_and_watched();
        let work: Vec<_> = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            // 外れたマウントは `release_mount` が片付ける。
            m.iter_mut()
                .filter(|(id, _)| is_live(**id))
                .map(|(_, e)| {
                    let mut failures = Vec::new();
                    let mut cleared = Vec::new();
                    if hidden {
                        for i in 0..3 {
                            if let Some(session) = e.active[i]
                                && e.last_sent[i] != Some(None)
                            {
                                e.last_sent[i] = Some(None);
                                cleared.push((to_kind_view(RawKind::ALL[i]), session));
                            }
                        }
                    }
                    sync_interval(e, &mut failures);
                    (e.applier.clone(), cleared, failures)
                })
                .collect()
        });
        for (applier, cleared, failures) in work {
            if !cleared.is_empty() {
                applier.apply_in_place(
                    move |s| {
                        for (kind, session) in cleared {
                            apply_reading(s, kind, session, None);
                        }
                    },
                    patch_rows,
                );
            }
            fail(&applier, failures);
        }
    }

    fn new_entry(mount_id: u64, applier: &Applier<State>) -> Entry {
        let entry_applier = applier.clone();
        let applier = applier.clone();
        let ticker = Closure::<dyn FnMut()>::new(move || {
            if !is_live(mount_id) {
                return;
            }
            // ENTRIES の borrow は apply の前に落とす（apply → effect が再び借りるため）。
            let (changes, failures) = ENTRIES.with(|m| {
                let mut m = m.borrow_mut();
                let mut changes = Vec::new();
                let mut failures = Vec::new();
                let Some(e) = m.get_mut(&mount_id) else {
                    return (changes, failures);
                };
                for (i, kind) in RawKind::ALL.into_iter().enumerate() {
                    let Some(session) = e.active[i] else { continue };
                    match WebMotionRawSensors.read(kind) {
                        Ok(r) => {
                            let v = r.and_then(|r| validate_reading(kind, r)).map(to_view);
                            let same = match (e.last_sent[i], v) {
                                (Some(Some(a)), Some(b)) => display_equal(&a, &b),
                                (Some(None), None) => true,
                                _ => false,
                            };
                            if !same {
                                e.last_sent[i] = Some(v);
                                changes.push((to_kind_view(kind), session, v));
                            }
                        }
                        Err(f) => {
                            // 失敗の確定より前に購読を止める。
                            halt(e, i);
                            e.failed[i] = Some(session);
                            failures.push((to_kind_view(kind), session, to_failure(f)));
                        }
                    }
                }
                sync_interval(e, &mut failures);
                (changes, failures)
            });
            if !changes.is_empty() {
                // 全再構築すると「停止」ボタンの click が成立しないため、行の文だけを書き換える（#815）。
                applier.apply_in_place(
                    move |s| {
                        for (kind, session, v) in changes {
                            apply_reading(s, kind, session, v);
                        }
                    },
                    patch_rows,
                );
            }
            fail(&applier, failures);
        });
        Entry {
            active: [None; 3],
            failed: [None; 3],
            last_sent: [None; 3],
            interval: None,
            ticker,
            applier: entry_applier,
        }
    }

    fn release_mount(mount_id: u64) {
        if let Some(mut e) = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id)) {
            for i in 0..3 {
                halt(&mut e, i);
            }
            sync_interval(&mut e, &mut Vec::new());
        }
    }

    /// 再描画のたびに呼ばれ、種類ごとの `wanted` の立ち上がり・立ち下がり・世代の切り替えでだけ動く。
    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("motion_raw_sensors", release_mount);
        watch_visibility();
        let mount_id = applier.mount_id();
        let failures = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            let e = m
                .entry(mount_id)
                .or_insert_with(|| new_entry(mount_id, applier));
            let mut failures = Vec::new();
            for (i, kind) in RawKind::ALL.into_iter().enumerate() {
                let row = state.row(to_kind_view(kind));
                let want = row.wanted.then_some(row.session);
                if want.is_none() {
                    e.failed[i] = None;
                }
                if e.active[i] == want || (want.is_some() && e.failed[i] == want) {
                    continue;
                }
                halt(e, i);
                let Some(session) = want else { continue };
                // 「開始」押下の同期区間で呼ぶ（iOS Safari の `requestPermission()`）。
                match WebMotionRawSensors.start(kind) {
                    Ok(()) => e.active[i] = Some(session),
                    Err(f) => {
                        e.failed[i] = Some(session);
                        failures.push((to_kind_view(kind), session, to_failure(f)));
                    }
                }
            }
            sync_interval(e, &mut failures);
            failures
        });
        fail(applier, failures);
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。
/// 種類ごとの `wanted` の立ち上がりで [`crate::web::WebMotionRawSensors`] の購読を始め、
/// `setInterval(READ_INTERVAL)` で読む。磁場は `UnsupportedOnOs` で確定する。
#[cfg(target_arch = "wasm32")]
pub fn motion_raw_sensors_show_effect(
    state: &fandhe_core::screens::motion_raw_sensors_show::MotionRawSensorsShowState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::motion_raw_sensors_show::MotionRawSensorsShowState,
    >,
) {
    web_screen::effect(state, applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }
    use crate::contract::UnsupportedMotionRawSensors as Unsupported;
    use fandhe_core::screens::motion_raw_sensors_show::{row_text, start_all, stop_all};
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<MotionRawSensorsShowState>>;
    type ReadResult = Result<Option<RawReading>, RawSensorFailure>;

    fn channel() -> (CompletionSender<MotionRawSensorsShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn apply_all(rx: &Rx, s: &mut MotionRawSensorsShowState) {
        while let Ok(c) = rx.try_recv() {
            c(s);
        }
    }

    fn idx(k: RawKind) -> usize {
        RawKind::ALL.iter().position(|x| *x == k).unwrap()
    }

    fn rd(x: f64, unit: RawUnit) -> RawReading {
        RawReading {
            x,
            y: -0.003,
            z: 0.001,
            unit,
        }
    }

    /// 種類別に回数と結果を持つ偽実装。
    struct Fake {
        start: [Result<(), RawSensorFailure>; 3],
        read: [StdMutex<ReadResult>; 3],
        log: StdMutex<Vec<(&'static str, RawKind)>>,
    }

    impl Fake {
        fn new(read: ReadResult) -> Self {
            Self {
                start: [Ok(()); 3],
                read: [
                    StdMutex::new(read),
                    StdMutex::new(read),
                    StdMutex::new(read),
                ],
                log: StdMutex::new(Vec::new()),
            }
        }
        fn count(&self, op: &str, k: RawKind) -> usize {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter(|(o, kk)| *o == op && *kk == k)
                .count()
        }
        fn set_read(&self, k: RawKind, r: ReadResult) {
            *self.read[idx(k)].lock().unwrap() = r;
        }
    }

    impl MotionRawSensors for Fake {
        fn start(&self, kind: RawKind) -> Result<(), RawSensorFailure> {
            self.log.lock().unwrap().push(("start", kind));
            self.start[idx(kind)]
        }
        fn read(&self, kind: RawKind) -> ReadResult {
            self.log.lock().unwrap().push(("read", kind));
            *self.read[idx(kind)].lock().unwrap()
        }
        fn stop(&self, kind: RawKind) {
            self.log.lock().unwrap().push(("stop", kind));
        }
    }

    fn started() -> MotionRawSensorsShowState {
        let mut s = MotionRawSensorsShowState::default();
        start_all(&mut s);
        s
    }

    use RawKind::{AngularVelocity as Gyro, LinearAcceleration as Lin, MagneticField as Mag};

    #[test]
    fn live_values_per_kind() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        fake.set_read(Gyro, Ok(Some(rd(0.012, RawUnit::RadPerSec))));
        fake.set_read(Mag, Ok(Some(rd(40.0, RawUnit::MicroTesla))));
        fake.set_read(Lin, Ok(Some(rd(0.5, RawUnit::MetersPerSec2))));
        let mut s = started();
        drive(&s, &tx, &fake, Instant::now(), &mut DriverState::default());
        apply_all(&rx, &mut s);
        assert_eq!(
            row_text(&s, RawKindView::AngularVelocity),
            "角速度: x 0.012 / y -0.003 / z 0.001 rad/s"
        );
        assert!(row_text(&s, RawKindView::MagneticField).ends_with("µT"));
        assert!(row_text(&s, RawKindView::LinearAcceleration).ends_with("m/s²"));
    }

    #[test]
    fn start_failure_stops_then_fails_and_others_continue() {
        let (tx, rx) = channel();
        let mut fake = Fake::new(Ok(Some(rd(1.0, RawUnit::MicroTesla))));
        fake.start[idx(Gyro)] = Err(RawSensorFailure::NotPresent);
        let mut s = started();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, &mut ds);
        // 反映前にもう一度フレームが来ても再 start しない。
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, &mut ds);
        apply_all(&rx, &mut s);
        assert_eq!(fake.count("start", Gyro), 1);
        assert_eq!(fake.count("stop", Gyro), 1);
        assert_eq!(
            s.angular_velocity.view,
            RawSensorView::Failed(RawFailureView::NotPresent)
        );
        assert!(s.magnetic_field.wanted);
        assert_eq!(fake.count("stop", Mag), 0);
        let log = fake.log.lock().unwrap();
        let first_stop = log.iter().position(|e| *e == ("stop", Gyro)).unwrap();
        let first_start = log.iter().position(|e| *e == ("start", Gyro)).unwrap();
        assert!(first_start < first_stop);
    }

    #[test]
    fn read_permission_denied_stops_then_fails() {
        let (tx, rx) = channel();
        let fake = Fake::new(Err(RawSensorFailure::PermissionDenied));
        let mut s = started();
        drive(&s, &tx, &fake, Instant::now(), &mut DriverState::default());
        apply_all(&rx, &mut s);
        assert_eq!(fake.count("stop", Gyro), 1);
        assert_eq!(
            s.angular_velocity.view,
            RawSensorView::Failed(RawFailureView::PermissionDenied)
        );
    }

    #[test]
    fn nan_and_mismatched_unit_never_live() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        fake.set_read(Gyro, Ok(Some(rd(f64::NAN, RawUnit::RadPerSec))));
        fake.set_read(Mag, Ok(Some(rd(1.0, RawUnit::RadPerSec))));
        fake.set_read(Lin, Ok(Some(rd(f64::INFINITY, RawUnit::StandardGravity))));
        let mut s = started();
        drive(&s, &tx, &fake, Instant::now(), &mut DriverState::default());
        apply_all(&rx, &mut s);
        for v in [
            s.angular_velocity.view,
            s.magnetic_field.view,
            s.linear_acceleration.view,
        ] {
            assert_eq!(v, RawSensorView::Waiting);
        }
    }

    #[test]
    fn stale_session_completion_is_not_live() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(Some(rd(1.0, RawUnit::MicroTesla))));
        fake.set_read(Gyro, Ok(Some(rd(1.0, RawUnit::RadPerSec))));
        fake.set_read(Lin, Ok(Some(rd(1.0, RawUnit::MetersPerSec2))));
        let mut s = started();
        drive(&s, &tx, &fake, Instant::now(), &mut DriverState::default());
        // 完了が届く前に停止して再開始（世代 2）。
        stop_all(&mut s);
        start_all(&mut s);
        apply_all(&rx, &mut s);
        assert_eq!(s.angular_velocity.view, RawSensorView::Waiting);
        assert_eq!(s.magnetic_field.view, RawSensorView::Waiting);
    }

    #[test]
    fn falling_edge_stops_once_and_never_reads_again() {
        let (tx, _rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = started();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, &mut ds);
        stop_all(&mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, &mut ds);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL * 2, &mut ds);
        for k in RawKind::ALL {
            assert_eq!(fake.count("start", k), 1);
            assert_eq!(fake.count("stop", k), 1);
            assert_eq!(fake.count("read", k), 1);
        }
    }

    #[test]
    fn idle_never_reads_or_starts() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        drive(
            &MotionRawSensorsShowState::default(),
            &tx,
            &fake,
            Instant::now(),
            &mut DriverState::default(),
        );
        assert!(fake.log.lock().unwrap().is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn skips_read_within_interval_and_same_value_is_not_sent() {
        let (tx, rx) = channel();
        let fake = Fake::new(Ok(None));
        fake.set_read(Gyro, Ok(Some(rd(0.0121, RawUnit::RadPerSec))));
        let mut s = started();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, &mut ds);
        apply_all(&rx, &mut s);
        drive(&s, &tx, &fake, t0 + Duration::from_millis(50), &mut ds);
        assert_eq!(fake.count("read", Gyro), 1);
        fake.set_read(Gyro, Ok(Some(rd(0.0124, RawUnit::RadPerSec))));
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, &mut ds);
        assert!(rx.try_recv().is_err());
        assert_eq!(fake.count("read", Gyro), 2);
    }

    #[test]
    fn new_session_restarts_after_stop_in_between() {
        let (tx, _rx) = channel();
        let fake = Fake::new(Ok(None));
        let mut s = started();
        let mut ds = DriverState::default();
        let t0 = Instant::now();
        drive(&s, &tx, &fake, t0, &mut ds);
        stop_all(&mut s);
        start_all(&mut s);
        drive(&s, &tx, &fake, t0 + READ_INTERVAL, &mut ds);
        assert_eq!(fake.count("start", Gyro), 2);
        assert_eq!(fake.count("stop", Gyro), 1);
    }

    #[test]
    fn unsupported_impl_never_becomes_live() {
        let (tx, rx) = channel();
        let mut s = started();
        drive(
            &s,
            &tx,
            &Unsupported,
            Instant::now(),
            &mut DriverState::default(),
        );
        apply_all(&rx, &mut s);
        for v in [
            s.angular_velocity.view,
            s.magnetic_field.view,
            s.linear_acceleration.view,
        ] {
            assert_eq!(v, RawSensorView::Failed(RawFailureView::UnsupportedOnOs));
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "ios", target_os = "android")))]
    #[test]
    fn host_fallback_never_succeeds() {
        let imp = platform_motion_raw_sensors();
        for k in RawKind::ALL {
            assert_eq!(imp.start(k), Err(RawSensorFailure::UnsupportedOnOs));
            assert_eq!(imp.read(k), Err(RawSensorFailure::UnsupportedOnOs));
        }
    }

    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebMotionRawSensors)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    /// DOM 画面の読み取りの interval が非表示で外れ、表示へ戻ると張り直されること（wasm32 の分岐は native の test から
    /// 呼べないため、ソースで固定する）。消すと非表示中も読み取りのタイマーが残る。
    #[test]
    fn web_screen_interval_follows_visibility() {
        let src = include_str!("driver.rs");
        assert!(src.contains(concat!("Closure::<dyn FnMut()>::new(", "on_visibility)")));
        assert!(src.contains(concat!("        watch_", "visibility();")));
        assert!(src.contains(concat!(
            ".any(Option::is_some) ",
            "&& !hidden_and_watched();"
        )));
    }
}

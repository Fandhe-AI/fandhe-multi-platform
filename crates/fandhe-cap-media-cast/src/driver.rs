//! Phase 11 の拡充ループ（親 #99）型サンプル「外部機器への再生」（Issue #386）の effect ドライバ。
//! `fandhe_core::screens::cast_show`（端末依存ゼロ）の要求を `take_command` で観測し、
//! `crate::contract::MediaCast` を操作して、状態を `CompletionSender` 経由で注入する
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`app::EffectFn` 参照）。
//! 契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_media_cast`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `apple`、iOS: `ios`、Windows: `windows`。
//! Web: `web`（#1517 で `fandhe-web-dom` から移した）。いずれも実装済み）。DOM 出力の画面は同名の wasm32 版 `cast_show_effect`
//! （`fandhe_platform_web::Applier` を受け取る）がマウントごとに Web の実装を 1 つ持ち、公開入口と共有しない。本ファイルのネイティブ版の effect は期限を
//! `Instant` で測るため wasm32 では外す（`contract` の「Web（wasm32）」）。Android（Cast SDK が GMS 前提のため保留）と Linux は
//! `UnsupportedMediaCast` 固定で、ダミーの成功実装へは倒さない。
//!
//! # 並行性
//!
//! 実装は資源を 1 組だけ持つ（プロセスに 1 つ）。ドライバは `prepare` が返したデバイス世代と画面の要求世代を
//! 対応づけ、他の世代の snapshot は成功にしない。準備・再生・停止の期限と `Connecting` の期限は単調時計
//! （`Instant`）で測り、期限切れ後は `release` で資源を解放し、後から届く `Connected` も捨てる。
//! 状態は pull 型で、画面が `Idle` / `Failed` 以外の間 [`POLL_INTERVAL`] で再描画を予約する（契約表 4）。
//! 再生は利用者の操作に限り、画面を開いたときに自動で行うのは準備だけ。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use crate::contract::POLL_INTERVAL;
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedMediaCast;
use crate::contract::{
    CONNECT_DEADLINE, CastFailure, CastPlayback, CastSnapshot, MediaCast, PickerKind, RouteState,
    START_DEADLINE,
};
use crate::error::MediaCastError;

use fandhe_core::screens::cast_show::{
    CastCommand, CastShowFailure, CastShowPlayback, CastShowRoute, CastShowState, CastShowUpdate,
    PickerView, apply_update, expire, mark_command_taken, prepare, take_command,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// OS の生コードを含まない固定の失敗文言。
const FAILED_CAST: &str = "外部機器への再生";

/// プロセスに 1 つだけ持つ実装（`stop` が `play` と同じ実体に届くようにする）。
pub fn platform_media_cast() -> &'static Arc<dyn MediaCast> {
    register_teardown();
    static CAST: OnceLock<Arc<dyn MediaCast>> = OnceLock::new();
    CAST.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            crate::apple::implementation()
        }
        #[cfg(target_os = "ios")]
        {
            crate::ios::implementation()
        }
        #[cfg(target_os = "windows")]
        {
            crate::windows::implementation()
        }
        // 状態が非同期に変わったら次のフレームを起こす。
        #[cfg(target_arch = "wasm32")]
        {
            Arc::new(crate::web::WebMediaCast::new(std::rc::Rc::new(
                fandhe_runtime::request_repaint,
            )))
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_arch = "wasm32"
        )))]
        {
            Arc::new(UnsupportedMediaCast)
        }
    })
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
    /// 処理済みの要求世代（`mark_command_taken` の反映前に二重処理しない）。
    handled: u64,
    /// 画面を開いたときの自動準備を送信済みか。
    auto_prepared: bool,
    /// 現在の資源のデバイス世代（`prepare` の戻り値）。
    device_gen: Option<u64>,
    /// 遷移待ちの画面世代と起点（期限判定用、単調時計）。
    pending: Option<(u64, Instant)>,
    /// 経路が `Connecting` になった起点（単調時計）。
    connecting_since: Option<Instant>,
    /// 直近に snapshot を画面へ送った時刻。送信は即時再描画を起こすため間引く。
    last_report: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
static SESSION: OnceLock<Session> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
/// 失敗・期限切れの確定時に、資源を再生状態を問わず全部解放し、ドライバの追跡も消す。
/// 先に `stop` を呼ぶのは、開始済みの再生を遅れて残さないため（`release` は冪等で再 `prepare` 可能）。
fn release_resources(inner: &mut SessionInner, cast: &Arc<dyn MediaCast>) {
    if let Some(g) = inner.device_gen.take() {
        let _ = cast.stop(g);
    }
    cast.release();
    inner.pending = None;
    inner.connecting_since = None;
}

fn to_failure(e: &MediaCastError) -> CastShowFailure {
    match e {
        MediaCastError::Unsupported => CastShowFailure::Unsupported,
        MediaCastError::PermissionDenied => CastShowFailure::Blocked,
        // OS の生コードは画面へ出さない（security.md A09）。
        _ => CastShowFailure::Failed(FAILED_CAST.to_string()),
    }
}

fn snapshot_failure(f: CastFailure) -> CastShowFailure {
    match f {
        CastFailure::Unsupported => CastShowFailure::Unsupported,
        CastFailure::Blocked => CastShowFailure::Blocked,
        CastFailure::SourceNotSupported => CastShowFailure::SourceNotSupported,
        CastFailure::Timeout => CastShowFailure::Timeout,
        CastFailure::Os | CastFailure::Internal => CastShowFailure::Failed(FAILED_CAST.to_string()),
    }
}

fn route_view(r: &RouteState) -> CastShowRoute {
    match r {
        RouteState::Local => CastShowRoute::Local,
        RouteState::Choosing => CastShowRoute::Choosing,
        RouteState::Connecting => CastShowRoute::Connecting,
        RouteState::Connected { name } => CastShowRoute::Connected(name.clone()),
        RouteState::Disconnected => CastShowRoute::Disconnected,
        RouteState::NoDevices => CastShowRoute::NoDevices,
        RouteState::NotReported => CastShowRoute::NotReported,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn send_update(sender: &CompletionSender<CastShowState>, generation: u64, update: CastShowUpdate) {
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut CastShowState| {
        apply_update(s, generation, update);
    }));
}

/// 画面の状態に対して意味のある snapshot だけを通知へ写す。進行中（`Preparing` / `Starting` /
/// `Stopping`）は画面側が正で、デバイスの前状態の残りを成功として反映しない。
/// 返す `bool` は再生状態の通知（遷移の確定）を含むか。
fn updates_for(screen: &CastShowState, snap: &CastSnapshot) -> (Vec<CastShowUpdate>, bool) {
    use CastShowPlayback as S;
    let mut out = Vec::new();
    let picker = match snap.picker {
        PickerKind::Native => PickerView::Native,
        PickerKind::App => PickerView::App,
    };
    if screen.picker != Some(picker) {
        out.push(CastShowUpdate::Picker(picker));
    }
    let playback = match (&screen.playback, snap.playback) {
        (S::Preparing, CastPlayback::Ready) => Some(CastShowUpdate::Playback(S::Ready)),
        (S::Starting, CastPlayback::Playing) => Some(CastShowUpdate::Playback(S::Playing)),
        (S::Starting | S::Playing | S::Stopping, CastPlayback::Stopped) => {
            Some(CastShowUpdate::Playback(S::Stopped))
        }
        (S::Starting | S::Playing | S::Stopping, CastPlayback::Interrupted) => {
            Some(CastShowUpdate::Playback(S::Interrupted))
        }
        (
            S::Preparing | S::Ready | S::Starting | S::Playing | S::Stopping | S::Stopped,
            CastPlayback::Failed(f),
        ) => Some(CastShowUpdate::Failed(snapshot_failure(f))),
        _ => None,
    };
    let confirmed = playback.is_some();
    let failed = matches!(playback, Some(CastShowUpdate::Failed(_)));
    out.extend(playback);
    if !failed {
        let route = route_view(&snap.route);
        if route != screen.route {
            out.push(CastShowUpdate::Route(route));
        }
    }
    (out, confirmed)
}

#[cfg(not(target_arch = "wasm32"))]
/// 1 フレームぶんの処理。要求の発送、snapshot の反映、期限判定を行い、
/// 次に再描画を予約した間隔（予約しなければ `None`）を返す。
fn drive(
    state: &CastShowState,
    sender: &CompletionSender<CastShowState>,
    cast: &Arc<dyn MediaCast>,
    session: &Session,
    deadline: Duration,
    connect_deadline: Duration,
) -> Option<Duration> {
    let mut inner = session.inner.lock().ok()?;

    // 画面を開いたら準備だけ自動で行う（再生は利用者の操作に限る）。
    if state.playback == CastShowPlayback::Idle && state.generation == 0 && !inner.auto_prepared {
        inner.auto_prepared = true;
        let _ = sender.send(Box::new(prepare));
        return None;
    }

    if let Some((command, generation)) = take_command(state)
        && inner.handled != generation
    {
        inner.handled = generation;
        let _ = sender.send(Box::new(move |s: &mut CastShowState| {
            mark_command_taken(s, generation)
        }));
        inner.last_report = None;
        handle_command(&mut inner, sender, cast, command, generation);
    }

    // 未発送の再生を画面側で取り消すと、要求なしで世代だけが進む。追跡を現在の世代へ揃える。
    if take_command(state).is_none() && state.generation != inner.handled {
        inner.handled = state.generation;
    }

    // 期限（単調時計）を過ぎたら、届いている結果も成功にせず失敗で確定し、遅れて始まる再生を止める。
    if state.generation == inner.handled {
        let transitioning = matches!(
            state.playback,
            CastShowPlayback::Preparing | CastShowPlayback::Starting | CastShowPlayback::Stopping
        );
        let expired_transition = transitioning
            && matches!(inner.pending, Some((g, t)) if g == state.generation && t.elapsed() >= deadline);
        if state.route == CastShowRoute::Connecting {
            inner.connecting_since.get_or_insert_with(Instant::now);
        } else {
            inner.connecting_since = None;
        }
        let expired_connect = inner
            .connecting_since
            .is_some_and(|t| t.elapsed() >= connect_deadline);
        if expired_transition || expired_connect {
            let g = state.generation;
            let _ = sender.send(Box::new(move |s: &mut CastShowState| expire(s, g)));
            release_resources(&mut inner, cast);
            return None;
        }
    }

    let live = !matches!(
        state.playback,
        CastShowPlayback::Idle | CastShowPlayback::Failed(_)
    );
    if live
        && state.generation == inner.handled
        && inner
            .last_report
            .is_none_or(|t| t.elapsed() >= POLL_INTERVAL)
    {
        inner.last_report = Some(Instant::now());
        report_snapshot(&mut inner, state, sender, cast);
    }

    if live {
        sender.request_repaint_after(POLL_INTERVAL);
        Some(POLL_INTERVAL)
    } else {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn handle_command(
    inner: &mut SessionInner,
    sender: &CompletionSender<CastShowState>,
    cast: &Arc<dyn MediaCast>,
    command: CastCommand,
    generation: u64,
) {
    let fail = |inner: &mut SessionInner, e: &MediaCastError| {
        release_resources(inner, cast);
        send_update(sender, generation, CastShowUpdate::Failed(to_failure(e)));
    };
    // 期限の起点は同期の呼び出しより前に取る（その所要時間も期限に含める）。
    let started = Instant::now();
    if command == CastCommand::Prepare {
        match cast.prepare(fandhe_device::media_playback::demo_wav()) {
            Ok(g) => {
                inner.device_gen = Some(g);
                inner.pending = Some((generation, started));
            }
            Err(e) => {
                inner.device_gen = None;
                fail(inner, &e);
            }
        }
        return;
    }
    let Some(g) = inner.device_gen else {
        return fail(inner, &MediaCastError::Internal);
    };
    let r = match command {
        CastCommand::Play => cast.play(g),
        CastCommand::Stop => cast.stop(g),
        CastCommand::ShowPicker => match cast.show_picker(g) {
            // Native のピッカーは OS のボタンから選ぶ。要求が届いても失敗にはしない。
            Err(MediaCastError::Unsupported) => return,
            r => return r.unwrap_or_else(|e| fail(inner, &e)),
        },
        CastCommand::Prepare => return,
    };
    match r {
        Ok(()) => inner.pending = Some((generation, started)),
        Err(e) => fail(inner, &e),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 現在の資源の snapshot を、世代が一致するときだけ画面へ送る。
fn report_snapshot(
    inner: &mut SessionInner,
    state: &CastShowState,
    sender: &CompletionSender<CastShowState>,
    cast: &Arc<dyn MediaCast>,
) {
    let Some(dg) = inner.device_gen else { return };
    let snap = cast.snapshot();
    if snap.generation != dg {
        return;
    }
    let (updates, confirmed) = updates_for(state, &snap);
    if confirmed {
        inner.pending = None;
    }
    let failed = updates
        .iter()
        .any(|u| matches!(u, CastShowUpdate::Failed(_)));
    if failed {
        release_resources(inner, cast);
    }
    for u in updates {
        send_update(sender, inner.handled, u);
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `cast_show` 画面用に配線される effect ドライバ。
pub fn cast_show_effect(state: &CastShowState, sender: &CompletionSender<CastShowState>) {
    register_teardown();
    drive(
        state,
        sender,
        platform_media_cast(),
        SESSION.get_or_init(Session::default),
        START_DEADLINE,
        CONNECT_DEADLINE,
    );
}

/// アプリ終了時に資源を解放する（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。
/// Web では公開入口に加えて DOM 出力の画面の全マウントの資源も解放する（持ち主の種類によらない）。
pub fn shutdown() {
    #[cfg(target_arch = "wasm32")]
    dom::shutdown_mounts();
    platform_media_cast().release();
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("media-cast").on_exit(crate::shutdown);
    fandhe_runtime::teardown::register(t);
}

#[cfg(target_arch = "wasm32")]
pub use dom::cast_show_effect;

/// 起点から期限以上経ったか（`performance.now()` の単調時計、ミリ秒）。
#[cfg(any(target_arch = "wasm32", test))]
fn is_late(started_ms: f64, now_ms: f64, deadline: std::time::Duration) -> bool {
    now_ms - started_ms >= deadline.as_secs_f64() * 1000.0
}

/// DOM 出力の画面（wasm32）。`fandhe-web-dom` の `mount_with_effect` から呼ばれる（#1517 で `fandhe-web-dom` から移した）。
/// マウントごとに `crate::web` の実装を 1 つ持ち、snapshot はネイティブと同じ [`updates_for`] で画面へ写す。期限は
/// `performance.now()` と `setTimeout` で測る。実装の呼び出しと書き戻し（`Applier::apply`）は表の借用の外で行う。
#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::spawn_local;

    use super::*;
    use crate::web::WebMediaCast;

    type WebApplier = fandhe_platform_web::Applier<CastShowState>;
    type Timer = (i32, Closure<dyn FnMut()>);

    /// マウント 1 つの再生。
    struct Mount {
        applier: WebApplier,
        cast: Rc<WebMediaCast>,
        /// 処理済みの要求の世代（同じ要求を二重に起動しない）。
        dispatched: u64,
        /// `prepare` が返した世代。解放したら `None`。
        device_gen: Option<u64>,
        /// 準備・再生・停止の確定待ちの（画面の世代, 起点, 期限のタイマー）。
        pending: Option<(u64, f64, Option<Timer>)>,
        /// 画面の経路が `Connecting` になった（起点, 期限のタイマー）。
        connecting: Option<(f64, Option<Timer>)>,
    }

    thread_local! {
        static MOUNTS: RefCell<HashMap<u64, Mount>> = RefCell::new(HashMap::new());
    }

    fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    /// 期限のタイマー。発火したら次のタスクで `timed_out` を呼ぶ。
    fn set_timer(deadline: std::time::Duration, mount: u64, g: Option<u64>) -> Option<Timer> {
        let cb: Closure<dyn FnMut()> =
            Closure::new(move || spawn_local(async move { timed_out(mount, g) }));
        let id = web_sys::window()?
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                deadline.as_millis() as i32,
            )
            .ok()?;
        Some((id, cb))
    }

    /// 表から取り出した後に呼ぶ（借用の内側で `Closure` を drop しない）。
    fn clear_timer(t: Option<Timer>) {
        if let (Some((id, _cb)), Some(w)) = (t, web_sys::window()) {
            w.clear_timeout_with_handle(id);
        }
    }

    /// 期限のタイマーを止めて資源を解放する（失敗・期限切れの確定、shutdown）。冪等。次の準備で作り直す。
    fn release(mount: u64) {
        let taken = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let s = m.get_mut(&mount)?;
            s.device_gen = None;
            let timers = [
                s.pending.take().and_then(|p| p.2),
                s.connecting.take().and_then(|c| c.1),
            ];
            Some((Rc::clone(&s.cast), timers))
        });
        let Some((cast, timers)) = taken else { return };
        timers.into_iter().for_each(clear_timer);
        cast.release();
    }

    /// マウントの破棄（`fandhe_platform_web::on_mount_release`）。タイマーを止め、実装を drop して資源を解放する。
    fn release_mount(mount: u64) {
        release(mount);
        let s = MOUNTS.with(|m| m.borrow_mut().remove(&mount));
        drop(s);
    }

    /// 終了処理（`crate::shutdown`）。全マウントの資源を解放する。
    pub(super) fn shutdown_mounts() {
        let ids: Vec<u64> = MOUNTS.with(|m| m.borrow().keys().copied().collect());
        ids.into_iter().for_each(release);
    }

    fn fail(applier: &WebApplier, mount: u64, g: u64, e: &MediaCastError) {
        release(mount);
        let f = to_failure(e);
        applier.apply(move |s| apply_update(s, g, CastShowUpdate::Failed(f)));
    }

    /// 期限のタイマーが発火した。`g` が `Some` なら確定待ち、`None` なら接続の期限。まだ待っているときだけ期限切れにする。
    fn timed_out(mount: u64, g: Option<u64>) {
        let applier = MOUNTS.with(|m| {
            let m = m.borrow();
            let s = m.get(&mount)?;
            let hit = match g {
                Some(g) => s.pending.as_ref().is_some_and(|p| p.0 == g),
                None => s.connecting.is_some(),
            };
            hit.then(|| s.applier.clone())
        });
        if let Some(a) = applier {
            a.apply(move |s| {
                let g = g.unwrap_or(s.generation);
                expire(s, g);
            });
        }
    }

    /// 実装の状態が変わった。イベントのコールバックから同期に書き戻さず、次のタスクで反映する。
    fn on_change(mount: u64) {
        spawn_local(async move { report(mount) });
    }

    /// 今の snapshot を画面へ写す。期限を過ぎた確定待ち・接続は成功にせず期限切れにする。
    fn report(mount: u64) {
        let now = now_ms();
        let Some((applier, cast, dg, late)) = MOUNTS.with(|m| {
            let m = m.borrow();
            let s = m.get(&mount)?;
            let late = s
                .pending
                .as_ref()
                .is_some_and(|p| is_late(p.1, now, START_DEADLINE))
                || s.connecting
                    .as_ref()
                    .is_some_and(|c| is_late(c.0, now, CONNECT_DEADLINE));
            Some((s.applier.clone(), Rc::clone(&s.cast), s.device_gen?, late))
        }) else {
            return;
        };
        if late {
            return applier.apply(|s| {
                let g = s.generation;
                expire(s, g);
            });
        }
        let snap = cast.snapshot();
        if snap.generation != dg {
            return;
        }
        applier.apply(move |s| {
            let g = s.generation;
            for u in updates_for(s, &snap).0 {
                apply_update(s, g, u);
            }
            // core は中断中の `Failed` を受けない。中断後の音源エラーも失敗で確定する（表示と解放の起点を残す）。
            if let (CastPlayback::Failed(f), CastShowPlayback::Interrupted) =
                (snap.playback, &s.playback)
            {
                s.playback = CastShowPlayback::Failed(snapshot_failure(f));
                s.route = CastShowRoute::Local;
            }
        });
    }

    /// 要求を実装へ渡す。準備・再生・停止は確定待ちにして期限を張る。
    fn dispatch(applier: &WebApplier, mount: u64, cmd: CastCommand, g: u64) {
        // 期限の起点は同期の呼び出しより前に取る（その所要時間も期限に含める）。
        let started = now_ms();
        let Some((cast, dg)) = MOUNTS.with(|m| {
            m.borrow()
                .get(&mount)
                .map(|s| (Rc::clone(&s.cast), s.device_gen))
        }) else {
            return;
        };
        // `play()`・`prompt()` は effect の同期区間で呼ぶ（クリックと同じタスク。ユーザー操作の扱いが保たれる）。
        let r = match (cmd, dg) {
            (CastCommand::Prepare, _) => cast
                .prepare(fandhe_device::media_playback::demo_wav())
                .map(Some),
            (_, None) => Err(MediaCastError::Internal),
            (CastCommand::Play, Some(dg)) => cast.play(dg).map(|()| None),
            (CastCommand::Stop, Some(dg)) => cast.stop(dg).map(|()| None),
            (CastCommand::ShowPicker, Some(dg)) => cast.show_picker(dg).map(|()| None),
        };
        let dg = match r {
            Ok(dg) => dg,
            Err(e) => return fail(applier, mount, g, &e),
        };
        // ピッカーは利用者が操作している間なので期限を付けない。
        let timer = (cmd != CastCommand::ShowPicker)
            .then(|| set_timer(START_DEADLINE, mount, Some(g)))
            .flatten();
        let old = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let Some(s) = m.get_mut(&mount) else {
                return timer;
            };
            if dg.is_some() {
                s.device_gen = dg;
            }
            if cmd == CastCommand::ShowPicker {
                return None;
            }
            s.pending.replace((g, started, timer)).and_then(|p| p.2)
        });
        clear_timer(old);
        // 同期に変わった状態（準備・停止・ピッカー）を次のタスクで写す。
        on_change(mount);
    }

    /// DOM 出力の画面の effect。解放 → 期限の張り外し → 要求の発送の順。要求が無ければ何もしない（再描画ループ防止）。
    pub fn cast_show_effect(state: &CastShowState, applier: &WebApplier) {
        register_teardown();
        fandhe_platform_web::on_mount_release("media-cast", release_mount);
        let mount = applier.mount_id();
        if MOUNTS.with(|m| !m.borrow().contains_key(&mount)) {
            let rec = Mount {
                applier: applier.clone(),
                cast: Rc::new(WebMediaCast::new(Rc::new(move || on_change(mount)))),
                dispatched: 0,
                device_gen: None,
                pending: None,
                connecting: None,
            };
            MOUNTS.with(|m| m.borrow_mut().insert(mount, rec));
            // 画面を開いたら準備だけ自動で行う（再生は利用者の操作に限る）。
            applier.apply(prepare);
        }
        // 1. 失敗・期限切れが確定したら資源を全部解放する（全経路をここ 1 か所で拾う）。
        if matches!(state.playback, CastShowPlayback::Failed(_)) {
            release(mount);
        }
        // 2. 確定・世代の変化で確定待ちを、`Connecting` を外れたら接続の期限を外す。`Connecting` に入ったら期限を張る。
        let transitioning = matches!(
            state.playback,
            CastShowPlayback::Preparing | CastShowPlayback::Starting | CastShowPlayback::Stopping
        );
        let connecting = state.route == CastShowRoute::Connecting;
        let (stale, arm) = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let Some(s) = m.get_mut(&mount) else {
                return ([None, None], false);
            };
            let done = s
                .pending
                .as_ref()
                .is_some_and(|p| !transitioning || p.0 != state.generation);
            let stale = [
                done.then(|| s.pending.take().and_then(|p| p.2)).flatten(),
                (!connecting)
                    .then(|| s.connecting.take().and_then(|c| c.1))
                    .flatten(),
            ];
            (stale, connecting && s.connecting.is_none())
        });
        stale.into_iter().for_each(clear_timer);
        if arm {
            let since = now_ms();
            let t = set_timer(CONNECT_DEADLINE, mount, None);
            let unused = MOUNTS.with(|m| match m.borrow_mut().get_mut(&mount) {
                Some(s) => {
                    s.connecting = Some((since, t));
                    None
                }
                None => t,
            });
            clear_timer(unused);
        }
        // 3. 発送。同じ要求は二重に起動しない（契約表 2）。
        let Some((cmd, g)) = take_command(state) else {
            return;
        };
        let fresh = MOUNTS.with(|m| {
            m.borrow_mut()
                .get_mut(&mount)
                .is_some_and(|s| std::mem::replace(&mut s.dispatched, g) != g)
        });
        if fresh {
            applier.apply(move |s| mark_command_taken(s, g));
            dispatch(applier, mount, cmd, g);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn late_boundary() {
        for d in [START_DEADLINE, CONNECT_DEADLINE] {
            let ms = d.as_secs_f64() * 1000.0;
            assert!(!is_late(100.0, 100.0 + ms - 1.0, d));
            assert!(is_late(100.0, 100.0 + ms, d));
        }
    }
    use fandhe_core::screens::cast_show::{play, show_picker, stop};
    use std::sync::mpsc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    struct FakeSt {
        epoch: u64,
        playback: CastPlayback,
        route: RouteState,
        picker: PickerKind,
        prepare_err: Option<MediaCastError>,
        play_err: Option<MediaCastError>,
        auto_play: bool,
        releases: usize,
    }

    struct Fake(Mutex<FakeSt>);

    impl Fake {
        fn new(auto_play: bool) -> Arc<Self> {
            Arc::new(Self(Mutex::new(FakeSt {
                epoch: 0,
                playback: CastPlayback::Idle,
                route: RouteState::Local,
                picker: PickerKind::App,
                prepare_err: None,
                play_err: None,
                auto_play,
                releases: 0,
            })))
        }
        fn set(&self, f: impl FnOnce(&mut FakeSt)) {
            f(&mut self.0.lock().unwrap());
        }
    }

    impl MediaCast for Fake {
        fn prepare(&self, wav: Arc<[u8]>) -> Result<u64, MediaCastError> {
            let mut s = self.0.lock().unwrap();
            if wav.is_empty() {
                return Err(MediaCastError::InvalidInput);
            }
            if let Some(e) = s.prepare_err.take() {
                return Err(e);
            }
            s.epoch += 1;
            s.playback = CastPlayback::Ready;
            Ok(s.epoch)
        }
        fn play(&self, g: u64) -> Result<(), MediaCastError> {
            let mut s = self.0.lock().unwrap();
            if g != s.epoch {
                return Err(MediaCastError::InvalidInput);
            }
            if let Some(e) = s.play_err.take() {
                return Err(e);
            }
            if s.auto_play {
                s.playback = CastPlayback::Playing;
            }
            Ok(())
        }
        fn stop(&self, _g: u64) -> Result<(), MediaCastError> {
            let mut s = self.0.lock().unwrap();
            if s.playback == CastPlayback::Playing {
                s.playback = CastPlayback::Stopped;
            }
            Ok(())
        }
        fn show_picker(&self, _g: u64) -> Result<(), MediaCastError> {
            self.0.lock().unwrap().route = RouteState::Choosing;
            Ok(())
        }
        fn snapshot(&self) -> CastSnapshot {
            let s = self.0.lock().unwrap();
            CastSnapshot {
                generation: s.epoch,
                playback: s.playback,
                route: s.route.clone(),
                picker: s.picker,
            }
        }
        fn release(&self) {
            self.0.lock().unwrap().releases += 1;
        }
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<CastShowState>>;

    struct H {
        fake: Arc<Fake>,
        cast: Arc<dyn MediaCast>,
        sender: CompletionSender<CastShowState>,
        rx: Rx,
        session: Session,
        state: CastShowState,
    }

    const D: Duration = Duration::from_secs(5);
    const CD: Duration = Duration::from_secs(15);

    impl H {
        fn new(fake: Arc<Fake>) -> Self {
            let cast: Arc<dyn MediaCast> = fake.clone();
            Self::with(fake, cast)
        }
        fn with(fake: Arc<Fake>, cast: Arc<dyn MediaCast>) -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                fake,
                cast,
                sender: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
                session: Session::default(),
                state: CastShowState::default(),
            }
        }
        /// 間引きを無効にして 1 フレーム進める。
        fn drive(&mut self, d: Duration, cd: Duration) {
            self.session.inner.lock().unwrap().last_report = None;
            drive(&self.state, &self.sender, &self.cast, &self.session, d, cd);
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
            }
        }
        fn step(&mut self) {
            self.drive(D, CD);
        }
        fn open_ready(&mut self) {
            self.step();
            assert_eq!(self.state.playback, CastShowPlayback::Preparing);
            self.step();
            self.step();
            assert_eq!(self.state.playback, CastShowPlayback::Ready);
        }
    }

    #[test]
    fn opens_ready_without_auto_play() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        assert_eq!(h.fake.0.lock().unwrap().playback, CastPlayback::Ready);
        assert_eq!(h.state.picker, Some(PickerView::App));
    }

    #[test]
    fn play_then_stop_reaches_stopped() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        play(&mut h.state);
        h.step();
        h.step();
        assert_eq!(h.state.playback, CastShowPlayback::Playing);
        stop(&mut h.state);
        h.step();
        h.step();
        assert_eq!(h.state.playback, CastShowPlayback::Stopped);
    }

    #[test]
    fn prepare_invalid_input_fails_and_releases() {
        let fake = Fake::new(true);
        fake.set(|s| s.prepare_err = Some(MediaCastError::InvalidInput));
        let mut h = H::new(fake);
        h.step();
        h.step();
        h.step();
        assert!(matches!(
            h.state.playback,
            CastShowPlayback::Failed(CastShowFailure::Failed(_))
        ));
        assert_eq!(h.fake.0.lock().unwrap().releases, 1);
    }

    #[test]
    fn stale_device_generation_is_not_success() {
        let mut h = H::new(Fake::new(false));
        h.open_ready();
        play(&mut h.state);
        h.step();
        h.fake.set(|s| {
            s.epoch += 1;
            s.playback = CastPlayback::Playing;
        });
        h.step();
        assert_eq!(h.state.playback, CastShowPlayback::Starting);
    }

    #[test]
    fn starting_deadline_times_out_releases_and_drops_late_playing() {
        let mut h = H::new(Fake::new(false));
        h.open_ready();
        play(&mut h.state);
        h.step();
        assert_eq!(h.state.playback, CastShowPlayback::Starting);
        let releases = h.fake.0.lock().unwrap().releases;
        h.drive(Duration::ZERO, CD);
        assert_eq!(
            h.state.playback,
            CastShowPlayback::Failed(CastShowFailure::Timeout)
        );
        assert_eq!(h.fake.0.lock().unwrap().releases, releases + 1);
        h.fake.set(|s| s.playback = CastPlayback::Playing);
        h.step();
        assert_eq!(
            h.state.playback,
            CastShowPlayback::Failed(CastShowFailure::Timeout)
        );
    }

    #[test]
    fn connecting_deadline_drops_late_connected() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        play(&mut h.state);
        h.step();
        h.step();
        h.fake.set(|s| s.route = RouteState::Connecting);
        h.step();
        assert_eq!(h.state.route, CastShowRoute::Connecting);
        h.step();
        h.drive(D, Duration::ZERO);
        assert_eq!(
            h.state.playback,
            CastShowPlayback::Failed(CastShowFailure::Timeout)
        );
        h.fake.set(|s| {
            s.route = RouteState::Connected { name: None };
        });
        h.step();
        assert_eq!(h.state.route, CastShowRoute::Local);
    }

    #[test]
    fn picker_cancel_is_not_a_failure() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        show_picker(&mut h.state);
        h.step();
        h.step();
        assert_eq!(h.state.route, CastShowRoute::Choosing);
        // ピッカーを閉じた（キャンセル）
        h.fake.set(|s| s.route = RouteState::Local);
        h.step();
        assert_eq!(h.state.route, CastShowRoute::Local);
        assert_eq!(h.state.playback, CastShowPlayback::Ready);
    }

    #[test]
    fn permission_denied_is_blocked() {
        let fake = Fake::new(true);
        let mut h = H::new(fake.clone());
        h.open_ready();
        fake.set(|s| s.play_err = Some(MediaCastError::PermissionDenied));
        play(&mut h.state);
        h.step();
        h.step();
        assert_eq!(
            h.state.playback,
            CastShowPlayback::Failed(CastShowFailure::Blocked)
        );
    }

    #[test]
    fn unsupported_implementation_never_plays_or_connects() {
        let mut h = H::with(
            Fake::new(true),
            Arc::new(crate::contract::UnsupportedMediaCast),
        );
        h.step();
        h.step();
        h.step();
        assert_eq!(
            h.state.playback,
            CastShowPlayback::Failed(CastShowFailure::Unsupported)
        );
        play(&mut h.state);
        show_picker(&mut h.state);
        assert_eq!(h.state.command, None);
        assert_eq!(h.state.route, CastShowRoute::Local);
    }

    #[test]
    fn native_picker_kind_is_reported_and_blocks_request() {
        let fake = Fake::new(true);
        fake.set(|s| s.picker = PickerKind::Native);
        let mut h = H::new(fake);
        h.open_ready();
        assert_eq!(h.state.picker, Some(PickerView::Native));
        show_picker(&mut h.state);
        assert_eq!(h.state.command, None);
    }

    #[test]
    fn command_is_not_handled_twice() {
        let mut h = H::new(Fake::new(true));
        h.step();
        let c = take_command(&h.state);
        assert!(c.is_some());
        h.step();
        h.state.command = c.map(|(c, _)| c);
        h.step();
        assert_eq!(h.fake.0.lock().unwrap().epoch, 1);
    }

    #[test]
    fn cancelled_unsent_play_keeps_tracking_current_generation() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        play(&mut h.state);
        stop(&mut h.state);
        h.step();
        assert_eq!(h.session.inner.lock().unwrap().handled, h.state.generation);
        show_picker(&mut h.state);
        h.step();
        assert_eq!(h.state.command, None);
    }
}

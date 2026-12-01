//! Phase 11 の拡充ループ（親 #97）型サンプル「ピクチャ・イン・ピクチャ」（Issue #364）の effect ドライバ。
//! `fandhe_core::screens::pip_show`（端末依存ゼロ）の要求を `take_command` で観測し、
//! `crate::contract::PictureInPicture` を操作して、状態を `CompletionSender` 経由で
//! 注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`app::EffectFn` 参照）。
//! 契約の SSOT は `contract.rs`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_picture_in_picture`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `apple.rs`、iOS: `ios.rs`、
//! Android: `android.rs`、Web: `web.rs`（#1517 で `fandhe-web-dom` から移した）。いずれも実装済み）。それ以外（Windows は保留、
//! Linux）は `UnsupportedPictureInPicture` 固定で、ダミーの成功実装へは倒さない。DOM 出力の画面は同名の wasm32 版 `pip_show_effect`
//! （`fandhe_platform_web::Applier` を受け取る）がマウントごとに Web の実装を 1 つ持ち、公開入口と共有しない。本ファイルのネイティブ版の
//! effect は期限を `Instant` で測るため wasm32 では外す（`contract.rs` の「Web（wasm32）」）。
//!
//! # 並行性
//!
//! 実装は小窓の資源を 1 組だけ持つ（プロセスに 1 つ）。ドライバは `prepare` が返したデバイス世代と
//! 画面の要求世代を対応づけ、他の世代の snapshot は成功にしない。準備・開始・終了の期限は単調時計
//! （`Instant`）で測り、期限切れ後は `stop` を呼んで遅れて始まった小窓を残さず、後から届く `Active` も捨てる。
//! 状態は pull 型で、画面が `Idle` / `Failed` 以外の間 [`POLL_INTERVAL`] で再描画を予約する。
//! 開始は利用者の操作に限り、画面を開いたときに自動で行うのは準備だけ。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedPictureInPicture;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{POLL_INTERVAL, frame_color};
use crate::contract::{PictureInPicture, PipFailure, PipPhase, START_DEADLINE};
use crate::error::PictureInPictureError;

use fandhe_core::screens::pip_show::{
    PipCommand, PipShowFailure, PipShowPhase, PipShowState, PipShowUpdate, apply_update, expire,
    mark_command_taken, prepare, set_preview, take_command,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// OS の生コードを含まない固定の失敗文言。
const FAILED_PIP: &str = "小窓の操作";

/// プロセスに 1 つだけ持つ実装（`stop` が `start` と同じ実体に届くようにする）。
pub fn platform_picture_in_picture() -> &'static Arc<dyn PictureInPicture> {
    register_teardown();
    static PIP: OnceLock<Arc<dyn PictureInPicture>> = OnceLock::new();
    PIP.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            crate::apple::implementation()
        }
        #[cfg(target_os = "ios")]
        {
            crate::ios::implementation()
        }
        #[cfg(target_os = "android")]
        {
            crate::android::implementation()
        }
        // 状態が非同期に変わったら次のフレームを起こす。
        #[cfg(target_arch = "wasm32")]
        {
            Arc::new(crate::web::WebPictureInPicture::new(std::rc::Rc::new(
                fandhe_runtime::request_repaint,
            )))
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_arch = "wasm32"
        )))]
        {
            Arc::new(UnsupportedPictureInPicture)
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
    /// 画面を開いたときの自動準備を送信済みか（反映前の二重送信を防ぐ）。
    auto_prepared: bool,
    /// 現在の資源のデバイス世代（`prepare` の戻り値）。
    device_gen: Option<u64>,
    /// 遷移待ちの画面世代と起点（期限判定用、単調時計）。
    pending: Option<(u64, Instant)>,
    /// 画面内プレビューの色替えの起点（`prepare` 成功時）。
    prepared_at: Option<Instant>,
    /// 直近に画面へ送ったプレビューの色。
    last_preview: Option<[u8; 3]>,
    /// 直近に snapshot を画面へ送った時刻。送信は即時再描画を起こすため間引く。
    last_report: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
static SESSION: OnceLock<Session> = OnceLock::new();

/// Activity 再生成時（`android_main` の再実行）に、ドライバの記録を破棄して小窓を止める。
/// 画面状態は `default()` に戻るため、処理済み世代を残すと次の準備が飲み込まれる。
pub fn reset_pending_tracking() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = SESSION.get() {
        reset_session(s, platform_picture_in_picture());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn reset_session(session: &Session, pip: &Arc<dyn PictureInPicture>) {
    let mut inner = session.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(g) = inner.device_gen {
        let _ = pip.stop(g);
    }
    *inner = SessionInner::default();
}

/// 画面（`ProxyApp`）の破棄で、effect ドライバが画面のために持つ小窓の資源と追跡を片付ける
/// （`on_screen_drop`、#1731。範囲は `docs/architecture/capability-crate-contract.md` 3.5 節）。
/// 開き直した画面は `Default` と要求世代 0 から始まるため、追跡を残すと自動の準備も利用者の要求も捨てられる。
/// Web の DOM 出力の画面はマウントの破棄（`on_mount_release`）が片付けるため、ここでは何もしない。
pub(crate) fn release_screen() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = SESSION.get() {
        release_screen_session(s, platform_picture_in_picture());
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 資源は今の世代が画面の準備した世代のときだけ `stop` → `shutdown` する。公開入口が準備し直した
/// 資源（世代が違う）は公開入口のものなので止めない。追跡はどちらでも初期値へ戻す。
fn release_screen_session(session: &Session, pip: &Arc<dyn PictureInPicture>) {
    let mut inner = session.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(g) = inner.device_gen
        && pip.snapshot().generation == g
    {
        let _ = pip.stop(g);
        pip.shutdown();
    }
    *inner = SessionInner::default();
}

#[cfg(not(target_arch = "wasm32"))]
/// 失敗・期限切れの確定時に、小窓の資源を phase を問わず全部解放し、ドライバの追跡も消す。
/// 先に `stop` を呼ぶのは、開始済みの小窓を遅れて残さないため（`shutdown` は冪等で再 `prepare` 可能）。
fn release_resources(inner: &mut SessionInner, pip: &Arc<dyn PictureInPicture>) {
    if let Some(g) = inner.device_gen.take() {
        let _ = pip.stop(g);
    }
    pip.shutdown();
    inner.prepared_at = None;
    inner.last_preview = None;
}

fn to_failure(e: &PictureInPictureError) -> PipShowFailure {
    match e {
        PictureInPictureError::Unsupported => PipShowFailure::Unsupported,
        PictureInPictureError::Disabled(_) => PipShowFailure::NotPossible,
        PictureInPictureError::PermissionDenied(_) => PipShowFailure::NotAllowed,
        // OS の生コードは画面へ出さない（security.md A09）。
        _ => PipShowFailure::Failed(FAILED_PIP.to_string()),
    }
}

fn snapshot_failure(f: PipFailure) -> PipShowFailure {
    match f {
        PipFailure::Unsupported => PipShowFailure::Unsupported,
        PipFailure::NotPossible => PipShowFailure::NotPossible,
        PipFailure::NotAllowed => PipShowFailure::NotAllowed,
        PipFailure::Internal => PipShowFailure::Failed(FAILED_PIP.to_string()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn send_update(sender: &CompletionSender<PipShowState>, generation: u64, update: PipShowUpdate) {
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut PipShowState| {
        apply_update(s, generation, update);
    }));
}

/// 画面の状態に対して意味のある snapshot だけを通知へ写す。進行中（`Preparing` / `Starting` /
/// `Stopping`）は画面側が正で、デバイスの前状態の残りを成功として反映しない。
fn report_for(screen: &PipShowPhase, device: PipPhase) -> Option<PipShowUpdate> {
    use PipShowPhase as S;
    match (screen, device) {
        (S::Preparing, PipPhase::Ready) => Some(PipShowUpdate::Phase(S::Ready)),
        (S::Starting, PipPhase::Active) => Some(PipShowUpdate::Phase(S::Active)),
        (S::Starting | S::Active | S::Stopping, PipPhase::Exited) => {
            Some(PipShowUpdate::Phase(S::Exited))
        }
        (S::Preparing | S::Starting | S::Active | S::Stopping, PipPhase::Failed(f)) => {
            Some(PipShowUpdate::Failed(snapshot_failure(f)))
        }
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 1 フレームぶんの処理。要求の発送、snapshot の反映、期限判定、プレビュー更新を行い、
/// 次に再描画を予約した間隔（予約しなければ `None`）を返す。
fn drive(
    state: &PipShowState,
    sender: &CompletionSender<PipShowState>,
    pip: &Arc<dyn PictureInPicture>,
    session: &Session,
    deadline: Duration,
) -> Option<Duration> {
    let mut inner = session.inner.lock().ok()?;

    // 画面を開いたら準備だけ自動で行う（開始は利用者の操作に限る）。
    if state.phase == PipShowPhase::Idle && state.generation == 0 && !inner.auto_prepared {
        inner.auto_prepared = true;
        let _ = sender.send(Box::new(prepare));
        return None;
    }

    if let Some((command, generation)) = take_command(state)
        && inner.handled != generation
    {
        inner.handled = generation;
        let _ = sender.send(Box::new(move |s: &mut PipShowState| {
            mark_command_taken(s, generation)
        }));
        inner.last_report = None;
        handle_command(&mut inner, sender, pip, command, generation);
    }

    let transitioning = matches!(
        state.phase,
        PipShowPhase::Preparing | PipShowPhase::Starting | PipShowPhase::Stopping
    );
    if transitioning
        && state.generation == inner.handled
        && let Some((g, started)) = inner.pending
    {
        // 期限（単調時計）を過ぎたら、届いている結果も成功にせず失敗で確定し、遅れて始まる小窓を止める。
        if g == state.generation && started.elapsed() >= deadline {
            inner.pending = None;
            let _ = sender.send(Box::new(move |s: &mut PipShowState| expire(s, g)));
            release_resources(&mut inner, pip);
            return None;
        }
    }

    let live = !matches!(state.phase, PipShowPhase::Idle | PipShowPhase::Failed(_));
    if live
        && state.generation == inner.handled
        && inner
            .last_report
            .is_none_or(|t| t.elapsed() >= POLL_INTERVAL)
    {
        inner.last_report = Some(Instant::now());
        report_snapshot(&mut inner, state, sender, pip);
    }

    // 画面内プレビューは OS 側の映像と同じ色表を、準備からの経過時間で引く。
    if live {
        if let Some(t0) = inner.prepared_at {
            let color = frame_color(t0.elapsed());
            if state.preview_rgb != Some(color) && inner.last_preview != Some(color) {
                inner.last_preview = Some(color);
                let _ = sender.send(Box::new(move |s: &mut PipShowState| set_preview(s, color)));
            }
        }
        sender.request_repaint_after(POLL_INTERVAL);
        Some(POLL_INTERVAL)
    } else {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn handle_command(
    inner: &mut SessionInner,
    sender: &CompletionSender<PipShowState>,
    pip: &Arc<dyn PictureInPicture>,
    command: PipCommand,
    generation: u64,
) {
    let fail = |inner: &mut SessionInner, e: &PictureInPictureError| {
        inner.pending = None;
        release_resources(inner, pip);
        send_update(sender, generation, PipShowUpdate::Failed(to_failure(e)));
    };
    // 期限の起点は同期の呼び出しより前に取る（その所要時間も期限に含める）。
    let started = Instant::now();
    match command {
        PipCommand::Prepare => {
            inner.last_preview = None;
            match pip.prepare() {
                Ok(g) => {
                    inner.device_gen = Some(g);
                    inner.pending = Some((generation, started));
                    inner.prepared_at = Some(started);
                }
                Err(e) => {
                    inner.device_gen = None;
                    inner.prepared_at = None;
                    fail(inner, &e);
                }
            }
        }
        PipCommand::Start | PipCommand::Stop => {
            let Some(g) = inner.device_gen else {
                return fail(
                    inner,
                    &PictureInPictureError::Internal("picture_in_picture"),
                );
            };
            let r = if command == PipCommand::Start {
                pip.start(g)
            } else {
                pip.stop(g)
            };
            match r {
                Ok(()) => inner.pending = Some((generation, started)),
                Err(e) => fail(inner, &e),
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 現在の資源の snapshot を、世代が一致するときだけ画面へ送る。
fn report_snapshot(
    inner: &mut SessionInner,
    state: &PipShowState,
    sender: &CompletionSender<PipShowState>,
    pip: &Arc<dyn PictureInPicture>,
) {
    let Some(dg) = inner.device_gen else { return };
    let snap = pip.snapshot();
    if snap.generation != dg {
        return;
    }
    if let Some(update) = report_for(&state.phase, snap.phase) {
        inner.pending = None;
        if matches!(update, PipShowUpdate::Failed(_)) {
            release_resources(inner, pip);
        }
        send_update(sender, inner.handled, update);
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `pip_show` 画面用に配線される effect ドライバ。
pub fn pip_show_effect(state: &PipShowState, sender: &CompletionSender<PipShowState>) {
    register_teardown();
    drive(
        state,
        sender,
        platform_picture_in_picture(),
        SESSION.get_or_init(Session::default),
        START_DEADLINE,
    );
}

/// アプリ終了時に小窓の資源を解放する（終了処理の登録表（`fandhe_runtime::teardown`）が呼ぶ）。
/// Web では公開入口に加えて DOM 出力の画面の全マウントの資源も解放する（持ち主の種類によらない）。
pub fn shutdown() {
    #[cfg(target_arch = "wasm32")]
    dom::shutdown_mounts();
    platform_picture_in_picture().shutdown();
}

/// 終了処理・画面の破棄・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1731）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("picture-in-picture")
        .on_exit(crate::shutdown)
        .on_screen_drop(crate::release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(target_arch = "wasm32")]
pub use dom::pip_show_effect;

/// 起点から期限以上経ったか（`performance.now()` の単調時計、ミリ秒）。
#[cfg(any(target_arch = "wasm32", test))]
fn is_late(started_ms: f64, now_ms: f64, deadline: std::time::Duration) -> bool {
    now_ms - started_ms >= deadline.as_secs_f64() * 1000.0
}

/// 画面が終了を要求していないのに実装が閉じ始めた（Web の `pagehide`）なら、通常の「小窓をやめる」と同じ
/// `stop` に載せる。要求の発送で期限が張られ、閉じたことの確定か期限切れの `expire` まで追う（契約表 6）。
#[cfg(any(target_arch = "wasm32", test))]
fn follow_self_stop(state: &mut PipShowState, device: PipPhase) {
    if device == PipPhase::Stopping
        && matches!(state.phase, PipShowPhase::Starting | PipShowPhase::Active)
    {
        fandhe_core::screens::pip_show::stop(state);
    }
}

/// snapshot とプレビューの色を画面へ写す。フェーズが変わったら `true`（effect に要求・期限の変化を観測させるため
/// 全再構築する）。色だけの変化は `false` で、[`dom`] は `img` と `p` の書き換えで済ませる（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn apply_report(state: &mut PipShowState, device: PipPhase, color: Option<[u8; 3]>) -> bool {
    let before = state.phase.clone();
    follow_self_stop(state, device);
    let g = state.generation;
    if let Some(u) = report_for(&state.phase, device) {
        apply_update(state, g, u);
    }
    if let Some(c) = color.filter(|c| state.preview_rgb != Some(*c)) {
        set_preview(state, c);
    }
    state.phase != before
}

/// DOM 出力の画面の `p`（状態・失敗の 2 行）に出す文。ボタンは状態によらず 2 つとも出るため入れ替わらない。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(state: &PipShowState) -> Vec<String> {
    use fandhe_core::screens::pip_show::{error_text, status_text};
    vec![status_text(state), error_text(state)]
}

/// DOM 出力の画面（wasm32）。`fandhe-web-dom` の `mount_with_effect` から呼ばれる（#1517 で `fandhe-web-dom` から移した）。
/// マウントごとに `crate::web` の実装を 1 つ持ち、snapshot はネイティブと同じ [`report_for`] で画面へ写す。期限は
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
    use crate::web::{WebPictureInPicture, color_at};

    type WebApplier = fandhe_platform_web::Applier<PipShowState>;
    type Timer = (i32, Closure<dyn FnMut()>);

    /// マウント 1 つの小窓。
    struct Mount {
        applier: WebApplier,
        pip: Rc<WebPictureInPicture>,
        /// 処理済みの要求の世代（同じ要求を二重に起動しない）。
        dispatched: u64,
        /// `prepare` が返した世代。解放したら `None`。
        device_gen: Option<u64>,
        /// 準備・開始・終了の確定待ちの（画面の世代, 起点, 期限のタイマー）。
        pending: Option<(u64, f64, Option<Timer>)>,
        /// 画面内プレビューの色替えの起点（準備の直前）。
        prepared_at: Option<f64>,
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
    fn set_timer(mount: u64, g: u64) -> Option<Timer> {
        let cb: Closure<dyn FnMut()> =
            Closure::new(move || spawn_local(async move { timed_out(mount, g) }));
        let id = web_sys::window()?
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                START_DEADLINE.as_millis() as i32,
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

    /// 期限のタイマーを止め、`stop` してから資源を解放する（失敗・期限切れの確定、shutdown）。冪等。次の準備で作り直す。
    fn release(mount: u64) {
        let taken = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let s = m.get_mut(&mount)?;
            s.prepared_at = None;
            let timer = s.pending.take().and_then(|p| p.2);
            Some((s.device_gen.take(), timer, Rc::clone(&s.pip)))
        });
        let Some((dg, timer, pip)) = taken else {
            return;
        };
        clear_timer(timer);
        if let Some(g) = dg {
            let _ = pip.stop(g);
        }
        pip.shutdown();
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

    fn fail(applier: &WebApplier, mount: u64, g: u64, e: &PictureInPictureError) {
        release(mount);
        let f = to_failure(e);
        applier.apply(move |s| apply_update(s, g, PipShowUpdate::Failed(f)));
    }

    /// 期限のタイマーが発火した。まだ確定待ちのときだけ期限切れにする（解放は effect が `Failed` を見て行う）。
    fn timed_out(mount: u64, g: u64) {
        let applier = MOUNTS.with(|m| {
            let m = m.borrow();
            let s = m.get(&mount)?;
            s.pending
                .as_ref()
                .is_some_and(|p| p.0 == g)
                .then(|| s.applier.clone())
        });
        if let Some(a) = applier {
            a.apply(move |s| expire(s, g));
        }
    }

    /// 実装の状態・映像の色が変わった。コールバックから同期に書き戻さず、次のタスクで反映する。
    fn on_change(mount: u64) {
        spawn_local(async move { report(mount) });
    }

    /// 今の snapshot とプレビューの色を画面へ写す。期限を過ぎた確定待ちは成功にせず期限切れにする。
    fn report(mount: u64) {
        let now = now_ms();
        let Some((applier, pip, dg, late, t0)) = MOUNTS.with(|m| {
            let m = m.borrow();
            let s = m.get(&mount)?;
            let late = s
                .pending
                .as_ref()
                .is_some_and(|p| is_late(p.1, now, START_DEADLINE));
            Some((
                s.applier.clone(),
                Rc::clone(&s.pip),
                s.device_gen?,
                late,
                s.prepared_at,
            ))
        }) else {
            return;
        };
        if late {
            return applier.apply(|s| {
                let g = s.generation;
                expire(s, g);
            });
        }
        let snap = pip.snapshot();
        if snap.generation != dg {
            return;
        }
        let color = t0.map(|t0| color_at(now - t0));
        // 全再構築すると 2 つのボタンの click が成立しないため、色だけの変化は `img` と文だけを書き換える（#844）。
        let phase_changed = Rc::new(std::cell::Cell::new(false));
        let flag = Rc::clone(&phase_changed);
        applier.apply_in_place(
            move |s| flag.set(apply_report(s, snap.phase, color)),
            move |root, s| !phase_changed.get() && patch_preview(root, s),
        );
    }

    /// プレビューの `img` の `src` と `p` を書き換える。`img` の有無が状態と食い違えば `false` で全再構築へ倒す。
    fn patch_preview(root: &web_sys::Element, state: &PipShowState) -> bool {
        use fandhe_core::Node;
        use fandhe_core::screens::pip_show::current_screen;
        let mut src = None;
        current_screen(state).visit_expanded(state, |n| {
            if let Node::RgbaImage { pixels, .. } = n {
                src = fandhe_platform_web::png_data_url(
                    pixels.width(),
                    pixels.height(),
                    pixels.rgba(),
                );
            }
        });
        let img = root.query_selector("img.fandhe-image").ok().flatten();
        let shown = match (src, img) {
            (Some(src), Some(img)) => img.set_attribute("src", &src).is_ok(),
            (None, None) => true,
            _ => false,
        };
        shown && fandhe_platform_web::patch_paragraphs(root, &paragraphs(state))
    }

    /// 要求を実装へ渡し、確定待ちにして期限を張る。
    fn dispatch(applier: &WebApplier, mount: u64, cmd: PipCommand, g: u64) {
        // 期限の起点は同期の呼び出しより前に取る（その所要時間も期限に含める）。
        let started = now_ms();
        let Some((pip, dg)) = MOUNTS.with(|m| {
            m.borrow()
                .get(&mount)
                .map(|s| (Rc::clone(&s.pip), s.device_gen))
        }) else {
            return;
        };
        // `requestPictureInPicture()` は effect の同期区間で呼ぶ（クリックと同じタスク。ユーザー操作の扱いが保たれる）。
        let r = match (cmd, dg) {
            (PipCommand::Prepare, _) => pip.prepare().map(Some),
            (_, None) => Err(PictureInPictureError::Internal("picture_in_picture")),
            (PipCommand::Start, Some(dg)) => pip.start(dg).map(|()| None),
            (PipCommand::Stop, Some(dg)) => pip.stop(dg).map(|()| None),
        };
        let dg = match r {
            Ok(dg) => dg,
            Err(e) => return fail(applier, mount, g, &e),
        };
        let timer = set_timer(mount, g);
        let old = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let Some(s) = m.get_mut(&mount) else {
                return timer;
            };
            if dg.is_some() {
                s.device_gen = dg;
                s.prepared_at = Some(started);
            }
            s.pending.replace((g, started, timer)).and_then(|p| p.2)
        });
        clear_timer(old);
        // 同期に変わった状態（準備・終了）を次のタスクで写す。
        on_change(mount);
    }

    /// DOM 出力の画面の effect。解放 → 期限の外し → 要求の発送の順。要求が無ければ何もしない（再描画ループ防止）。
    pub fn pip_show_effect(state: &PipShowState, applier: &WebApplier) {
        register_teardown();
        fandhe_platform_web::on_mount_release("picture-in-picture", release_mount);
        let mount = applier.mount_id();
        if MOUNTS.with(|m| !m.borrow().contains_key(&mount)) {
            let rec = Mount {
                applier: applier.clone(),
                pip: Rc::new(WebPictureInPicture::new(Rc::new(move || on_change(mount)))),
                dispatched: 0,
                device_gen: None,
                pending: None,
                prepared_at: None,
            };
            MOUNTS.with(|m| m.borrow_mut().insert(mount, rec));
            // 画面を開いたら準備だけ自動で行う（開始は利用者の操作に限る）。
            applier.apply(prepare);
        }
        // 1. 失敗・期限切れが確定したら資源を全部解放する（全経路をここ 1 か所で拾う）。
        if matches!(state.phase, PipShowPhase::Failed(_)) {
            release(mount);
        }
        // 2. 確定・世代の変化で確定待ちの期限を外す。
        let transitioning = matches!(
            state.phase,
            PipShowPhase::Preparing | PipShowPhase::Starting | PipShowPhase::Stopping
        );
        let stale = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let s = m.get_mut(&mount)?;
            let done = s
                .pending
                .as_ref()
                .is_some_and(|p| !transitioning || p.0 != state.generation);
            done.then(|| s.pending.take().and_then(|p| p.2)).flatten()
        });
        clear_timer(stale);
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

    /// 色だけの変化は全再構築に倒さず、`p` の書き換えで全再構築と同じ表示になる（ボタンと `img` の数は反映の前のまま、
    /// #844）。フェーズが変わる snapshot は全再構築へ倒す。
    #[test]
    fn color_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::pip_show::current_screen;
        let mut before = PipShowState {
            phase: PipShowPhase::Active,
            generation: 2,
            ..Default::default()
        };
        set_preview(&mut before, [1, 2, 3]);
        let mut after = before.clone();
        assert!(!apply_report(&mut after, PipPhase::Active, Some([4, 5, 6])));
        assert_eq!(after.preview_rgb, Some([4, 5, 6]));
        let texts = paragraphs(&after);
        let shown = render_headless(&current_screen(&before), &before);
        // 先頭は題・プレビューの `img`、続いて `p`。
        let mut patched = shown[..2].to_vec();
        patched.extend(texts.iter().cloned());
        patched.extend(shown.into_iter().skip(2 + texts.len()));
        assert_eq!(render_headless(&current_screen(&after), &after), patched);

        let mut exited = after.clone();
        assert!(apply_report(&mut exited, PipPhase::Exited, Some([4, 5, 6])));
        assert_eq!(exited.phase, PipShowPhase::Exited);
    }

    #[test]
    fn self_stop_is_tracked_like_stop_and_expires() {
        let mut s = PipShowState {
            phase: PipShowPhase::Active,
            generation: 3,
            ..Default::default()
        };
        // pagehide で実装が閉じ始めた → 通常の停止と同じく Stop を発送する（期限は発送で張る）。
        follow_self_stop(&mut s, PipPhase::Stopping);
        assert_eq!(s.phase, PipShowPhase::Stopping);
        let (cmd, g) = take_command(&s).expect("Stop を発送する");
        assert_eq!(cmd, PipCommand::Stop);
        mark_command_taken(&mut s, g);
        // 閉じたことが確定しなければ期限切れで失敗にする（解放は effect が `Failed` を見て行う）。
        expire(&mut s, g);
        assert_eq!(s.phase, PipShowPhase::Failed(PipShowFailure::Timeout));
        // 期限切れの後に届いた終了は捨てる。
        apply_update(&mut s, g, PipShowUpdate::Phase(PipShowPhase::Exited));
        assert_eq!(s.phase, PipShowPhase::Failed(PipShowFailure::Timeout));
        // 画面が要求した停止・小窓が出ていない間は触らない。
        for phase in [
            PipShowPhase::Stopping,
            PipShowPhase::Ready,
            PipShowPhase::Exited,
        ] {
            let mut s = PipShowState {
                phase: phase.clone(),
                ..Default::default()
            };
            follow_self_stop(&mut s, PipPhase::Stopping);
            assert_eq!((s.phase, s.command), (phase, None));
        }
    }

    #[test]
    fn late_boundary() {
        let ms = START_DEADLINE.as_secs_f64() * 1000.0;
        assert!(!is_late(100.0, 100.0 + ms - 1.0, START_DEADLINE));
        assert!(is_late(100.0, 100.0 + ms, START_DEADLINE));
    }
    use crate::contract::PipSnapshot;
    use fandhe_core::screens::pip_show::{start, stop};
    use std::sync::mpsc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    struct FakeSt {
        r#gen: u64,
        phase: PipPhase,
        prepare_err: Option<PictureInPictureError>,
        start_err: Option<PictureInPictureError>,
        auto_active: bool,
        stops: usize,
        shutdowns: usize,
    }

    struct Fake(Mutex<FakeSt>);

    impl Fake {
        fn new(auto_active: bool) -> Arc<Self> {
            Arc::new(Self(Mutex::new(FakeSt {
                r#gen: 0,
                phase: PipPhase::Idle,
                prepare_err: None,
                start_err: None,
                auto_active,
                stops: 0,
                shutdowns: 0,
            })))
        }
        fn set_phase(&self, p: PipPhase) {
            self.0.lock().unwrap().phase = p;
        }
    }

    impl PictureInPicture for Fake {
        fn prepare(&self) -> Result<u64, PictureInPictureError> {
            let mut s = self.0.lock().unwrap();
            if let Some(e) = s.prepare_err.take() {
                return Err(e);
            }
            s.r#gen += 1;
            s.phase = PipPhase::Ready;
            Ok(s.r#gen)
        }
        fn start(&self, g: u64) -> Result<(), PictureInPictureError> {
            let mut s = self.0.lock().unwrap();
            if g != s.r#gen {
                return Err(PictureInPictureError::InvalidInput(
                    "picture_in_picture generation",
                ));
            }
            if let Some(e) = s.start_err.take() {
                return Err(e);
            }
            s.phase = if s.auto_active {
                PipPhase::Active
            } else {
                PipPhase::Starting
            };
            Ok(())
        }
        fn stop(&self, _g: u64) -> Result<(), PictureInPictureError> {
            let mut s = self.0.lock().unwrap();
            s.stops += 1;
            if matches!(s.phase, PipPhase::Starting | PipPhase::Active) {
                s.phase = PipPhase::Exited;
            }
            Ok(())
        }
        fn snapshot(&self) -> PipSnapshot {
            let s = self.0.lock().unwrap();
            PipSnapshot {
                generation: s.r#gen,
                phase: s.phase,
            }
        }
        fn shutdown(&self) {
            self.0.lock().unwrap().shutdowns += 1;
        }
    }

    /// 常に `Unsupported` を返す実装（非対応 OS の fallback と同じ契約）。
    struct Unsupported;
    impl PictureInPicture for Unsupported {
        fn prepare(&self) -> Result<u64, PictureInPictureError> {
            Err(PictureInPictureError::Unsupported)
        }
        fn start(&self, _: u64) -> Result<(), PictureInPictureError> {
            Err(PictureInPictureError::Unsupported)
        }
        fn stop(&self, _: u64) -> Result<(), PictureInPictureError> {
            Err(PictureInPictureError::Unsupported)
        }
        fn snapshot(&self) -> PipSnapshot {
            PipSnapshot {
                generation: 0,
                phase: PipPhase::Idle,
            }
        }
        fn shutdown(&self) {}
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<PipShowState>>;

    struct H {
        fake: Arc<Fake>,
        pip: Arc<dyn PictureInPicture>,
        sender: CompletionSender<PipShowState>,
        rx: Rx,
        session: Session,
        state: PipShowState,
    }

    impl H {
        fn new(fake: Arc<Fake>) -> Self {
            let pip: Arc<dyn PictureInPicture> = fake.clone();
            Self::with(fake, pip)
        }
        fn with(fake: Arc<Fake>, pip: Arc<dyn PictureInPicture>) -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                fake,
                pip,
                sender: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
                session: Session::default(),
                state: PipShowState::default(),
            }
        }
        /// 間引きを無効にして 1 フレーム進める。
        fn drive(&mut self, d: Duration) -> Option<Duration> {
            self.session.inner.lock().unwrap().last_report = None;
            self.drive_throttled(d)
        }
        fn drive_throttled(&mut self, d: Duration) -> Option<Duration> {
            let r = drive(&self.state, &self.sender, &self.pip, &self.session, d);
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
            }
            r
        }
        /// 自動準備を送り、準備して `Ready` まで進める。
        fn open_ready(&mut self) {
            self.drive(D);
            assert_eq!(self.state.phase, PipShowPhase::Preparing);
            self.drive(D);
            self.drive(D);
            assert_eq!(self.state.phase, PipShowPhase::Ready);
        }
    }

    const D: Duration = Duration::from_secs(5);

    #[test]
    fn opens_ready_without_auto_start() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        // 開始は利用者の操作だけ
        assert_eq!(h.fake.0.lock().unwrap().phase, PipPhase::Ready);
        assert_eq!(h.drive(D), Some(POLL_INTERVAL));
    }

    #[test]
    fn start_becomes_active_and_stop_exits() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Active);
        stop(&mut h.state);
        h.drive(D);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Exited);
    }

    #[test]
    fn unsupported_is_failure_not_success() {
        let mut h = H::with(Fake::new(true), Arc::new(Unsupported));
        h.drive(D);
        h.drive(D);
        assert_eq!(
            h.state.phase,
            PipShowPhase::Failed(PipShowFailure::Unsupported)
        );
        // 非対応のまま「小窓にする」を押しても何も起きない
        start(&mut h.state);
        assert_eq!(h.state.command, None);
    }

    #[test]
    fn prepare_internal_error_fails() {
        let fake = Fake::new(true);
        fake.0.lock().unwrap().prepare_err = Some(PictureInPictureError::Internal("x"));
        let mut h = H::new(fake);
        h.drive(D);
        h.drive(D);
        assert!(matches!(
            h.state.phase,
            PipShowPhase::Failed(PipShowFailure::Failed(_))
        ));
    }

    #[test]
    fn start_disabled_is_not_possible_and_denied_is_not_allowed() {
        for (err, want) in [
            (
                PictureInPictureError::Disabled("x"),
                PipShowFailure::NotPossible,
            ),
            (
                PictureInPictureError::PermissionDenied("x"),
                PipShowFailure::NotAllowed,
            ),
            (
                PictureInPictureError::InvalidInput("x"),
                PipShowFailure::Failed(FAILED_PIP.to_string()),
            ),
        ] {
            let fake = Fake::new(true);
            let mut h = H::new(fake.clone());
            h.open_ready();
            fake.0.lock().unwrap().start_err = Some(err);
            start(&mut h.state);
            h.drive(D);
            h.drive(D);
            assert_eq!(h.state.phase, PipShowPhase::Failed(want));
        }
    }

    #[test]
    fn stop_while_starting_exits_not_fails() {
        let mut h = H::new(Fake::new(false));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Starting);
        stop(&mut h.state);
        h.drive(D);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Exited);
    }

    #[test]
    fn os_side_close_exits() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Active);
        h.fake.set_phase(PipPhase::Exited);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Exited);
    }

    #[test]
    fn deadline_times_out_stops_and_drops_late_active() {
        let mut h = H::new(Fake::new(false));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Starting);
        let stops = h.fake.0.lock().unwrap().stops;
        // 期限 0 なら次のフレームで期限切れになる
        h.drive(Duration::ZERO);
        assert_eq!(h.state.phase, PipShowPhase::Failed(PipShowFailure::Timeout));
        assert_eq!(h.fake.0.lock().unwrap().stops, stops + 1);
        assert!(h.session.inner.lock().unwrap().device_gen.is_none());
        // 遅れて届く Active は反映しない
        h.fake.set_phase(PipPhase::Active);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Failed(PipShowFailure::Timeout));
    }

    #[test]
    fn stale_device_generation_is_dropped() {
        let mut h = H::new(Fake::new(false));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        h.fake.0.lock().unwrap().r#gen += 1;
        h.fake.set_phase(PipPhase::Active);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Starting);
    }

    #[test]
    fn command_is_not_handled_twice() {
        let mut h = H::new(Fake::new(true));
        h.drive(D);
        // 反映前の同じ要求を 2 回観測しても prepare は 1 回
        let c = take_command(&h.state);
        assert!(c.is_some());
        h.drive(D);
        h.state.command = c.map(|(c, _)| c);
        h.drive(D);
        assert_eq!(h.fake.0.lock().unwrap().r#gen, 1);
    }

    #[test]
    fn reset_pending_tracking_stops_and_clears() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        h.drive(D);
        reset_session(&h.session, &h.pip);
        assert_eq!(h.fake.0.lock().unwrap().phase, PipPhase::Exited);
        assert!(h.session.inner.lock().unwrap().device_gen.is_none());
    }

    /// 一覧へ戻って（`ProxyApp` の破棄）同じ画面を開き直すと、自動の準備から動き、開始も通る（#1731）。
    /// 追跡が残ると `auto_prepared` で準備が送られず、開始の要求も処理済みの世代と重なって捨てられる。
    #[test]
    fn screen_drop_reopens_from_first_prepare() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Active);

        release_screen_session(&h.session, &h.pip);
        let st = h.fake.0.lock().unwrap();
        assert_eq!((st.phase, st.stops, st.shutdowns), (PipPhase::Exited, 1, 1));
        drop(st);

        h.state = PipShowState::default();
        h.open_ready();
        start(&mut h.state);
        h.drive(D);
        h.drive(D);
        assert_eq!(h.state.phase, PipShowPhase::Active);
    }

    /// 公開入口が準備し直した資源（世代が画面の分と違う）は止めず、追跡だけを初期値へ戻す。
    #[test]
    fn screen_drop_keeps_public_entry_resource() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        h.fake.0.lock().unwrap().r#gen += 1;
        release_screen_session(&h.session, &h.pip);
        let st = h.fake.0.lock().unwrap();
        assert_eq!((st.phase, st.stops, st.shutdowns), (PipPhase::Ready, 0, 0));
        drop(st);
        let inner = h.session.inner.lock().unwrap();
        assert!(!inner.auto_prepared && inner.handled == 0 && inner.device_gen.is_none());
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が [`SESSION`] の追跡を初期値へ戻す。
    /// 資源は持たせない（OS 実装を呼ばない）。[`SESSION`] を触るのはこの試験だけ。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        {
            let mut inner = SESSION.get_or_init(Session::default).inner.lock().unwrap();
            inner.handled = 2;
            inner.auto_prepared = true;
        }
        fandhe_runtime::teardown::run_screen_drop();
        let inner = SESSION.get().unwrap().inner.lock().unwrap();
        assert!(!inner.auto_prepared && inner.handled == 0);
    }

    #[test]
    fn preview_is_sent_and_color_follows_table() {
        let mut h = H::new(Fake::new(true));
        h.open_ready();
        assert!(h.state.preview_rgb.is_some());
    }
}

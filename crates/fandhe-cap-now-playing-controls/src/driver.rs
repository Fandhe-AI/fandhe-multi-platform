//! Phase 11 の拡充ループ（親 #98、Issue #381）「ロック画面・OS のメディア操作」の effect ドライバ。
//! `fandhe_core::screens::audio_play`（端末依存ゼロ）が `Playing` / `Paused` の間だけ、
//! `crate::contract::NowPlaying` で曲名と再生状態を OS の「再生中」表示へ渡し、
//! OS から来た再生・一時停止を画面の状態へ返す。`fandhe-gallery` の `audio_play` の effect が
//! `fandhe-cap-media-playback` の `audio_play_effect` の後で [`sync_audio_play`] を毎フレーム呼ぶ（2 機能の crate は互いに依存させない）。
//! 契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_now_playing`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `apple`、iOS: `ios`、Android: `android`、Windows: `windows`。いずれも実装済み）。
//! それ以外は `UnsupportedNowPlaying` 固定で、ダミーの成功実装へは倒さない。Web は `web`（`navigator.mediaSession`、
//! #1517 で `fandhe-web-dom` から移した）で、[`platform_now_playing_controls`] がそれを渡す。DOM 出力の画面は同名の
//! wasm32 版 `sync_audio_play`（`fandhe_platform_web::Applier` を受け取る）がマウントごとの [`SharedOsCommand`] を持って使う。
//! 本ファイルのネイティブ版の `sync_audio_play`（`CompletionSender` と共有の受信口）は wasm32 では外す（`contract` の「Web（wasm32）」）。
//!
//! # 並行性
//!
//! OS 側のコールバックは [`commands`] の共有状態へ `push` するだけ。このドライバが毎フレーム `take` して
//! 画面へ `Completion` で返す。取り下げでは **`take` より先に** `disarm` するので、停止を確定した後に
//! 届いた古い操作では再開しない。`Loading`（再開の確定待ち）の間は操作を取り出さず残す。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::contract::NowPlayingInfo;
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_os = "windows",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedNowPlaying;
use crate::contract::{NowPlaying, OsMediaCommand, SharedOsCommand};
use crate::error::NowPlayingControlsError;
use fandhe_core::screens::audio_play::{
    AudioPhase, AudioPlayState, OsCommand, OsMediaStatus, apply_os_command, os_media_cleared,
    set_os_media_status,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// OS からの操作を拾う再描画の間隔（macOS・Windows。入力が無くても egui が止まらないようにする）。
#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// プロセスに 1 つだけ持つ実装（`clear` / `shutdown` が `publish` と同じ実体に届くようにする）。
fn platform_now_playing() -> &'static Arc<dyn NowPlaying> {
    static INSTANCE: OnceLock<Arc<dyn NowPlaying>> = OnceLock::new();
    INSTANCE.get_or_init(|| {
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
        #[cfg(target_os = "windows")]
        {
            crate::windows::implementation()
        }
        #[cfg(target_arch = "wasm32")]
        {
            Arc::new(crate::web::WebNowPlaying)
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "windows",
            target_arch = "wasm32"
        )))]
        {
            Arc::new(UnsupportedNowPlaying)
        }
    })
}

/// プロセスに 1 つだけ持つ実装（`clear` / `shutdown` が `publish` と同じ実体に届くようにする）。
/// フレームワークの外のアプリも、画面の状態型なしで OS の「再生中」表示を操作できる入口。
pub fn platform_now_playing_controls() -> Arc<dyn NowPlaying> {
    register_teardown();
    Arc::clone(platform_now_playing())
}

/// プロセスに 1 つの共有状態。各 OS の層は `push` だけを呼ぶ。
///
/// 画面の状態型を使わないアプリへの公開口でもある（[`sync_audio_play`] を経由しない場合）。受付は自分で管理する:
/// [`platform_now_playing_controls`] の `publish` の前に `arm()`（`publish` が失敗したら `disarm()`）、
/// OS からの再生・一時停止は `take()` で取り出す。`clear` / 停止を確定する前に `disarm()` して、停止後に届く古い操作を捨てる。
pub fn commands() -> &'static SharedOsCommand {
    register_teardown();
    static COMMANDS: OnceLock<SharedOsCommand> = OnceLock::new();
    COMMANDS.get_or_init(SharedOsCommand::new)
}

/// ドライバの可変状態。テストが並列で干渉しないよう static から切り出して引数で渡す。
#[derive(Default)]
struct Session {
    /// OS へ渡している状態（`Some(playing)`）。`publish` の失敗でも記録し、毎フレーム呼び直さない。
    shown: Mutex<Option<bool>>,
    /// OS 側が publish 成功後に session を失った（Android のライフサイクル処理の失敗）。
    /// 次の同期で操作の受付を止め、画面を `Failed` にする。
    os_failed: AtomicBool,
}

static SESSION: OnceLock<Session> = OnceLock::new();

fn to_status(e: &NowPlayingControlsError) -> OsMediaStatus {
    match e {
        NowPlayingControlsError::Unsupported => OsMediaStatus::Unsupported,
        // OS の生コードは画面へ出さない（security.md A09）。
        _ => OsMediaStatus::Failed,
    }
}

fn to_screen_command(c: OsMediaCommand) -> OsCommand {
    match c {
        OsMediaCommand::Play => OsCommand::Play,
        OsMediaCommand::Pause => OsCommand::Pause,
        OsMediaCommand::Toggle => OsCommand::Toggle,
    }
}

/// 操作が画面の状態を変えるか（再生中の Play・一時停止中の Pause は変えない）。
fn changes_state(cmd: OsMediaCommand, playing: bool) -> bool {
    match cmd {
        OsMediaCommand::Play => !playing,
        OsMediaCommand::Pause => playing,
        OsMediaCommand::Toggle => true,
    }
}

/// 1 フレームぶんの同期（本体。テストから実装・共有状態・Session を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn sync(
    state: &AudioPlayState,
    sender: &CompletionSender<AudioPlayState>,
    np: &dyn NowPlaying,
    cmds: &SharedOsCommand,
    session: &Session,
) {
    let mut shown = session.shown.lock().unwrap_or_else(|p| p.into_inner());
    let playing = match state.phase {
        AudioPhase::Playing => true,
        AudioPhase::Paused => false,
        // 再開の確定待ち。OS の表示も保留中の操作もそのまま残す。
        AudioPhase::Loading => return,
        _ => {
            session.os_failed.store(false, Ordering::SeqCst);
            if shown.take().is_some() {
                // 先に受付を止めて保留中の操作を捨て、停止後の古い操作で再開させない。
                cmds.disarm();
                np.clear();
                let _ = sender.send(Box::new(os_media_cleared));
            }
            return;
        }
    };

    // OS 側で session を失った。受付を止めて失敗を画面へ返す。`shown` は残すので同じ状態では
    // 呼び直さず、再生・一時停止が切り替わった次の同期で再 publish する。
    if session.os_failed.swap(false, Ordering::SeqCst) {
        cmds.disarm();
        let _ = sender.send(Box::new(|s: &mut AudioPlayState| {
            set_os_media_status(s, OsMediaStatus::Failed)
        }));
    }

    // 状態を変える操作（再生・一時停止・Toggle）は 1 フレームに 1 件だけ送る。続けて送ると
    // 同じ drain で連続適用され、途中の Pause が後続の Play で上書きされて消える。
    // 後続は次フレーム以降（再開の確定待ちなら Loading 明け）まで共有状態に残す。
    // 状態を変えない操作（再生中の Play・一時停止中の Pause）は読み飛ばして続ける。
    while let Some(cmd) = cmds.take() {
        let changes = changes_state(cmd, playing);
        let cmd = to_screen_command(cmd);
        let _ = sender.send(Box::new(move |s: &mut AudioPlayState| {
            apply_os_command(s, cmd)
        }));
        if changes {
            break;
        }
    }

    if *shown != Some(playing) {
        *shown = Some(playing);
        cmds.arm();
        let info = NowPlayingInfo::new(playing, state.position_ms, state.duration_ms);
        let status = match np.publish(info) {
            Ok(()) => OsMediaStatus::Sent,
            Err(e) => {
                cmds.disarm();
                to_status(&e)
            }
        };
        let _ = sender.send(Box::new(move |s: &mut AudioPlayState| {
            set_os_media_status(s, status)
        }));
    }

    // ponytail: 一時停止中も 4Hz で再描画する。下げるなら OS 側から ctx を起こす口を足す。
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        sender.request_repaint_after(POLL_INTERVAL);
    }
}

/// `media_playback::audio_play_effect` から毎フレーム呼ばれる。
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_audio_play(state: &AudioPlayState, sender: &CompletionSender<AudioPlayState>) {
    register_teardown();
    sync(
        state,
        sender,
        platform_now_playing().as_ref(),
        commands(),
        SESSION.get_or_init(Session::default),
    );
}

/// OS 側の層（Android の JNI）から、publish 成功後に session を失ったことを伝える。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn mark_os_failure() {
    SESSION
        .get_or_init(Session::default)
        .os_failed
        .store(true, Ordering::SeqCst);
}

/// `mark_os_failure` の印を捨てる（解放済みの古い session の通知を新しい session に持ち越さない）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn clear_os_failure() {
    if let Some(s) = SESSION.get() {
        s.os_failed.store(false, Ordering::SeqCst);
    }
}

/// Activity 再生成時に記録を捨てて表示を取り下げる（画面状態は `default()` に戻るため、残すと
/// 次の再生で表示が出ない）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn reset_pending_tracking() {
    commands().disarm();
    platform_now_playing().clear();
    // Java 側の session id は新しい Activity で 1 から採番し直すため、失敗済み id の記録も捨てる。
    #[cfg(target_os = "android")]
    crate::android::reset_session_state();
    if let Some(s) = SESSION.get() {
        *s.shown.lock().unwrap_or_else(|p| p.into_inner()) = None;
        s.os_failed.store(false, Ordering::SeqCst);
    }
}

/// アプリ終了時に表示を取り下げる（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。
pub fn shutdown() {
    commands().disarm();
    #[cfg(target_arch = "wasm32")]
    dom::shutdown_mounts();
    platform_now_playing().shutdown();
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t =
        fandhe_runtime::teardown::Teardown::new("now-playing-controls").on_exit(crate::shutdown);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(target_arch = "wasm32")]
pub use dom::sync_audio_play;

/// DOM 出力の画面（wasm32）。`fandhe-web-dom` の demo が media-playback の effect の後に呼ぶ（#1517 で `fandhe-web-dom` から移した）。
/// マウントごとに受け口（[`SharedOsCommand`]）と出した状態を持つ。`mediaSession` の持ち主は `crate::web` が 1 つだけ持つ。
/// `Applier::apply` と `crate::web` の呼び出しは表の借用の外で行う。
#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use super::*;
    use crate::web::{Holder, is_hidden};

    type WebApplier = fandhe_platform_web::Applier<AudioPlayState>;

    #[derive(Default)]
    struct Mount {
        /// OS へ出している再生状態（`Some(playing)`）。`None` は取り下げ済み。
        shown: Option<bool>,
        cmds: SharedOsCommand,
    }

    thread_local! {
        static MOUNTS: RefCell<HashMap<u64, Mount>> = RefCell::new(HashMap::new());
    }

    /// マウントの破棄（`fandhe_platform_web::on_mount_release`）。受付を止め、持ち主なら表示と handler を外す。
    fn release_mount(mount: u64) {
        let m = MOUNTS.with(|m| m.borrow_mut().remove(&mount));
        if let Some(m) = m {
            m.cmds.disarm();
        }
        crate::web::release(Some(Holder::Mount(mount)));
    }

    /// 終了処理（`crate::shutdown`）。全マウントの受付を止め、出した状態を忘れる（次の同期で出し直す）。
    /// `mediaSession` の持ち主は `NowPlaying::shutdown` が種類によらず外す。
    pub(super) fn shutdown_mounts() {
        // disarm は Rust の Mutex だけで JS へ触れないため借用の内側でよい。
        MOUNTS.with(|m| {
            for s in m.borrow_mut().values_mut() {
                s.shown = None;
                s.cmds.disarm();
            }
        });
    }

    /// 毎フレームの同期。`Loading`（再開の確定待ち）の間は表示も保留中の操作も残す。
    pub fn sync_audio_play(state: &AudioPlayState, applier: &WebApplier) {
        register_teardown();
        fandhe_platform_web::on_mount_release("now-playing-controls", release_mount);
        let mount = applier.mount_id();
        let holder = Holder::Mount(mount);
        let cmds = MOUNTS.with(|m| m.borrow_mut().entry(mount).or_default().cmds.clone());
        let playing = match state.phase {
            AudioPhase::Playing => true,
            AudioPhase::Paused => false,
            AudioPhase::Loading => return,
            _ => {
                let shown = MOUNTS.with(|m| m.borrow_mut().get_mut(&mount)?.shown.take());
                if shown.is_some() {
                    // 先に受付を止めて保留中の操作を捨て、停止後の古い操作で再開させない。
                    cmds.disarm();
                    crate::web::clear(holder);
                    applier.apply(os_media_cleared);
                }
                return;
            }
        };
        // 状態を変える操作は 1 回の effect で 1 件だけ返す（変えない操作は読み飛ばす）。背景では取り出して捨てる。
        let hidden = is_hidden();
        while let Some(cmd) = cmds.take() {
            if !hidden && changes_state(cmd, playing) {
                let cmd = to_screen_command(cmd);
                applier.apply(move |s| apply_os_command(s, cmd));
                break;
            }
        }
        // 変わったときだけ渡す（毎回 apply すると再描画が止まらない、契約表 4）。
        let changed = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let s = m.get_mut(&mount)?;
            (s.shown != Some(playing)).then(|| s.shown = Some(playing))
        });
        if changed.is_none() {
            return;
        }
        cmds.arm();
        let a = applier.clone();
        let wake: Rc<dyn Fn()> = Rc::new(move || a.apply(|_| {}));
        let status = match crate::web::publish(holder, &cmds, wake, playing) {
            Ok(()) => OsMediaStatus::Sent,
            Err(e) => {
                cmds.disarm();
                to_status(&e)
            }
        };
        applier.apply(move |s| set_os_media_status(s, status));
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use fandhe_core::screens::audio_play::{AudioUpdate, OsCommandSeen, apply_update, play, stop};
    use std::sync::Mutex;
    use std::sync::mpsc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    #[derive(Default)]
    struct Fake {
        publishes: Mutex<Vec<bool>>,
        clears: Mutex<usize>,
        err: Mutex<Option<NowPlayingControlsError>>,
    }

    impl NowPlaying for Fake {
        fn publish(&self, info: NowPlayingInfo) -> Result<(), NowPlayingControlsError> {
            self.publishes.lock().unwrap().push(info.playing);
            match self.err.lock().unwrap().take() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
        fn clear(&self) {
            *self.clears.lock().unwrap() += 1;
        }
        fn shutdown(&self) {}
    }

    struct H {
        fake: Fake,
        cmds: SharedOsCommand,
        session: Session,
        sender: CompletionSender<AudioPlayState>,
        rx: mpsc::Receiver<fandhe_runtime::Completion<AudioPlayState>>,
        state: AudioPlayState,
    }

    impl H {
        fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            let mut state = AudioPlayState::default();
            play(&mut state);
            let g = state.generation;
            apply_update(
                &mut state,
                g,
                AudioUpdate::Snapshot {
                    phase: AudioPhase::Playing,
                    position_ms: Some(0),
                    duration_ms: Some(5000),
                },
            );
            Self {
                fake: Fake::default(),
                cmds: SharedOsCommand::new(),
                session: Session::default(),
                sender: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
                state,
            }
        }
        /// 1 フレーム: 同期して、届いた Completion を画面へ反映する。
        fn frame(&mut self) {
            sync(
                &self.state,
                &self.sender,
                &self.fake,
                &self.cmds,
                &self.session,
            );
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
            }
        }
    }

    #[test]
    fn publishes_once_and_again_on_pause() {
        let mut h = H::new();
        h.frame();
        h.frame();
        assert_eq!(*h.fake.publishes.lock().unwrap(), vec![true]);
        assert_eq!(h.state.os_media, OsMediaStatus::Sent);
        h.cmds.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
        h.frame();
        assert_eq!(*h.fake.publishes.lock().unwrap(), vec![true, false]);
    }

    #[test]
    fn os_failure_after_publish_marks_failed_and_republishes_on_next_change() {
        let mut h = H::new();
        h.frame();
        assert_eq!(h.state.os_media, OsMediaStatus::Sent);
        h.session.os_failed.store(true, Ordering::SeqCst);
        h.frame();
        assert_eq!(h.state.os_media, OsMediaStatus::Failed);
        assert_eq!(*h.fake.publishes.lock().unwrap(), vec![true]);
        // 受付は止まっている。
        h.cmds.push(OsMediaCommand::Pause);
        assert!(h.cmds.take().is_none());
    }

    #[test]
    fn os_pause_is_applied_without_failure() {
        let mut h = H::new();
        h.frame();
        h.cmds.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
        assert_eq!(h.state.last_os_command, Some(OsCommandSeen::Pause));
        assert_eq!(fandhe_core::screens::audio_play::error_text(&h.state), "");
    }

    #[test]
    fn stale_command_after_stop_does_not_resume() {
        let mut h = H::new();
        h.frame();
        stop(&mut h.state);
        // 停止を確定した後に届いた古い再生操作。
        h.cmds.push(OsMediaCommand::Play);
        h.frame();
        assert_eq!(*h.fake.clears.lock().unwrap(), 1);
        assert_eq!(h.cmds.take(), None);
        assert!(!h.cmds.push(OsMediaCommand::Play));
        assert_eq!(h.state.phase, AudioPhase::Stopped);
        assert_eq!(h.state.os_media, OsMediaStatus::Off);
    }

    #[test]
    fn loading_keeps_pending_command_until_playing() {
        let mut h = H::new();
        h.frame();
        h.cmds.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
        // 再開の確定待ちの間に届いた操作は取り出さず残す。
        play(&mut h.state);
        h.cmds.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.cmds.take(), Some(OsMediaCommand::Pause));
        h.cmds.push(OsMediaCommand::Pause);
        let g = h.state.generation;
        apply_update(
            &mut h.state,
            g,
            AudioUpdate::Snapshot {
                phase: AudioPhase::Playing,
                position_ms: Some(0),
                duration_ms: Some(5000),
            },
        );
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
    }

    #[test]
    fn play_then_pause_in_one_batch_keeps_pause_after_loading() {
        let mut h = H::new();
        h.frame();
        h.cmds.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
        h.cmds.push(OsMediaCommand::Play);
        h.cmds.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Loading);
        assert_eq!(h.cmds.take(), Some(OsMediaCommand::Pause));
        h.cmds.push(OsMediaCommand::Pause);
        let g = h.state.generation;
        apply_update(
            &mut h.state,
            g,
            AudioUpdate::Snapshot {
                phase: AudioPhase::Playing,
                position_ms: Some(0),
                duration_ms: Some(5000),
            },
        );
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
    }

    #[test]
    fn pause_then_play_in_one_batch_is_applied_one_per_frame() {
        let mut h = H::new();
        h.frame();
        h.cmds.push(OsMediaCommand::Pause);
        h.cmds.push(OsMediaCommand::Play);
        h.frame();
        // Pause だけが適用され、Play は次フレームまで残る。
        assert_eq!(h.state.phase, AudioPhase::Paused);
        assert_eq!(h.state.last_os_command, Some(OsCommandSeen::Pause));
        h.frame();
        assert_eq!(h.state.last_os_command, Some(OsCommandSeen::Play));
    }

    #[test]
    fn publish_failure_is_not_success_and_rejects_pushes() {
        for (err, want) in [
            (NowPlayingControlsError::Internal, OsMediaStatus::Failed),
            (
                NowPlayingControlsError::Unsupported,
                OsMediaStatus::Unsupported,
            ),
        ] {
            let mut h = H::new();
            *h.fake.err.lock().unwrap() = Some(err);
            h.frame();
            assert_eq!(h.state.os_media, want);
            assert!(!h.cmds.push(OsMediaCommand::Play));
            h.frame();
            // 毎フレーム呼び直さない。
            assert_eq!(h.fake.publishes.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn changes_state_truth_table() {
        use OsMediaCommand::*;
        assert!(!changes_state(Play, true));
        assert!(changes_state(Play, false));
        assert!(changes_state(Pause, true));
        assert!(!changes_state(Pause, false));
        assert!(changes_state(Toggle, true));
        assert!(changes_state(Toggle, false));
    }

    #[test]
    fn unsupported_dispatch_never_succeeds() {
        let mut h = H::new();
        let np = crate::contract::UnsupportedNowPlaying;
        sync(&h.state, &h.sender, &np, &h.cmds, &h.session);
        while let Ok(c) = h.rx.try_recv() {
            c(&mut h.state);
        }
        assert_eq!(h.state.os_media, OsMediaStatus::Unsupported);
    }
}

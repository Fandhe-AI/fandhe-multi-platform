//! Phase 11 の拡充ループ（親 #98、Issue #381）「ロック画面・OS のメディア操作」の effect ドライバ。
//! `fandhe_core::screens::audio_play`（端末依存ゼロ）が `Playing` / `Paused` の間だけ、
//! `crate::contract::NowPlaying` で曲名と再生状態を OS の「再生中」表示へ渡し、
//! OS から来た再生・一時停止を画面の状態へ返す。`fandhe-gallery` の `audio_play` の effect が
//! `fandhe-cap-media-playback` の `audio_play_effect` の後で `sync_audio_play` を毎フレーム呼ぶ（2 機能の crate は互いに依存させない）。
//! 契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! `platform_now_playing` の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `apple`、iOS: `ios`、Android: `android`、Windows: `windows`。いずれも実装済み）。
//! それ以外は `UnsupportedNowPlaying` 固定で、ダミーの成功実装へは倒さない。Web は `web`（`navigator.mediaSession`、
//! #1517 で `fandhe-web-dom` から移した）で、[`platform_now_playing_controls`] がそれを渡す。DOM 出力の画面は同名の
//! wasm32 版 `sync_audio_play`（`fandhe_platform_web::Applier` を受け取る）がマウントごとの [`SharedOsCommand`] を持って使う。
//! 本ファイルのネイティブ版の `sync_audio_play`（`CompletionSender` を使う）は wasm32 では外す（`contract` の「Web（wasm32）」）。
//!
//! # 並行性
//!
//! OS 側のコールバックは画面の受け口へ `push` するだけ。このドライバが毎フレーム `take` して
//! 画面へ `Completion` で返す。取り下げは受け口を閉じて保留も捨てるので、停止を確定した後に
//! 届いた古い操作では再開しない。`Loading`（再開の確定待ち）の間は操作を取り出さず残す。
//! 停止・画面の破棄では、画面が出した番号だけを `clear_if` で取り下げる（公開入口の表示は残す）。

use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::{
    sync::{Mutex, MutexGuard},
    time::Duration,
};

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
/// OS からの操作は、`publish` に渡した自分の [`SharedOsCommand`] から `take()` で取り出す。
pub fn platform_now_playing_controls() -> Arc<dyn NowPlaying> {
    register_teardown();
    Arc::clone(platform_now_playing())
}

/// 画面が OS へ出している表示。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Shown {
    /// 渡した再生状態（`Some(playing)`）。`publish` の失敗でも記録し、毎フレーム呼び直さない。
    playing: Option<bool>,
    /// 成功した `publish` の番号。
    number: Option<u64>,
}

/// ドライバの可変状態。テストが並列で干渉しないよう static から切り出して引数で渡す。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Session {
    shown: Mutex<Shown>,
    cmds: SharedOsCommand,
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    fn shown(&self) -> MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 画面の破棄。画面が出した表示だけを取り下げ、記録を初期値へ戻す。
    fn release(&self, np: &dyn NowPlaying) {
        if let Some(number) = std::mem::take(&mut *self.shown()).number {
            np.clear_if(number);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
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

/// 1 フレームぶんの同期（本体。テストから実装・Session を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn sync(
    state: &AudioPlayState,
    sender: &CompletionSender<AudioPlayState>,
    np: &dyn NowPlaying,
    session: &Session,
) {
    let mut shown = session.shown();
    let playing = match state.phase {
        AudioPhase::Playing => true,
        AudioPhase::Paused => false,
        // 再開の確定待ち。OS の表示も保留中の操作もそのまま残す。
        AudioPhase::Loading => return,
        _ => {
            if let Some(number) = shown.number.take() {
                np.clear_if(number);
            }
            if shown.playing.take().is_some() {
                let _ = sender.send(Box::new(os_media_cleared));
            }
            return;
        }
    };

    // OS が画面の表示を失った。`playing` は残すので同じ状態では呼び直さず、
    // 再生・一時停止が切り替わった次の同期で再 publish する。
    if shown.number.is_some() && session.cmds.lost() == shown.number {
        shown.number = None;
        let _ = sender.send(Box::new(|s: &mut AudioPlayState| {
            set_os_media_status(s, OsMediaStatus::Failed)
        }));
    }

    // 状態を変える操作（再生・一時停止・Toggle）は 1 フレームに 1 件だけ送る。続けて送ると
    // 同じ drain で連続適用され、途中の Pause が後続の Play で上書きされて消える。
    // 後続は次フレーム以降（再開の確定待ちなら Loading 明け）まで共有状態に残す。
    // 状態を変えない操作（再生中の Play・一時停止中の Pause）は読み飛ばして続ける。
    while let Some(cmd) = session.cmds.take() {
        let changes = changes_state(cmd, playing);
        let cmd = to_screen_command(cmd);
        let _ = sender.send(Box::new(move |s: &mut AudioPlayState| {
            apply_os_command(s, cmd)
        }));
        if changes {
            break;
        }
    }

    if shown.playing != Some(playing) {
        shown.playing = Some(playing);
        let info = NowPlayingInfo::new(playing, state.position_ms, state.duration_ms);
        let status = match np.publish(info, &session.cmds) {
            Ok(number) => {
                shown.number = Some(number);
                OsMediaStatus::Sent
            }
            Err(e) => {
                // 古い再生状態の表示を残さない。
                if let Some(number) = shown.number.take() {
                    np.clear_if(number);
                }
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
        SESSION.get_or_init(Session::default),
    );
}

/// 画面の破棄。画面が出した表示だけを取り下げる（公開の入口の表示は残す）。
#[cfg(not(target_arch = "wasm32"))]
fn release_screen() {
    if let Some(s) = SESSION.get() {
        s.release(platform_now_playing().as_ref());
    }
}

/// Activity 再生成時に記録を捨て、公開入口の分も含めて表示を取り下げる（画面状態は `default()` に戻るため、
/// 残すと次の再生で表示が出ない）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn reset_pending_tracking() {
    platform_now_playing().clear();
    #[cfg(not(target_arch = "wasm32"))]
    release_screen();
}

/// アプリ終了時に表示を取り下げる（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。
pub fn shutdown() {
    #[cfg(target_arch = "wasm32")]
    dom::shutdown_mounts();
    platform_now_playing().shutdown();
}

/// 終了処理・画面の破棄・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t =
        fandhe_runtime::teardown::Teardown::new("now-playing-controls").on_exit(crate::shutdown);
    #[cfg(not(target_arch = "wasm32"))]
    let t = t.on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(target_arch = "wasm32")]
pub use dom::sync_audio_play;

/// DOM 出力の画面（wasm32）。`fandhe-web-dom` の demo が media-playback の effect の後に呼ぶ（#1517 で `fandhe-web-dom` から移した）。
/// マウントごとに受け口（[`SharedOsCommand`]）と出した状態・番号を持つ。
/// `Applier::apply` と `crate::web` の呼び出しは表の借用の外で行う。
#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use super::*;
    use crate::web::is_hidden;

    type WebApplier = fandhe_platform_web::Applier<AudioPlayState>;

    #[derive(Default)]
    struct Mount {
        /// OS へ出している再生状態（`Some(playing)`）。`None` は取り下げ済み。
        shown: Option<bool>,
        /// 成功した `publish` の番号。
        number: Option<u64>,
        cmds: SharedOsCommand,
    }

    thread_local! {
        static MOUNTS: RefCell<HashMap<u64, Mount>> = RefCell::new(HashMap::new());
    }

    /// マウントの記録を表の借用の内側で読み書きする。
    fn with<R>(mount: u64, f: impl FnOnce(&mut Mount) -> R) -> R {
        MOUNTS.with(|m| f(m.borrow_mut().entry(mount).or_default()))
    }

    /// マウントの破棄（`fandhe_platform_web::on_mount_release`）。このマウントの表示と handler だけを外す。
    fn release_mount(mount: u64) {
        let m = MOUNTS.with(|m| m.borrow_mut().remove(&mount));
        if let Some(m) = m {
            if let Some(number) = m.number {
                crate::web::clear(Some(number));
            }
            crate::web::release(Some(&m.cmds));
        }
    }

    /// 終了処理（`crate::shutdown`）。出した状態を忘れる（次の同期で出し直す）。表示は `NowPlaying::shutdown` が外す。
    pub(super) fn shutdown_mounts() {
        MOUNTS.with(|m| {
            for s in m.borrow_mut().values_mut() {
                (s.shown, s.number) = (None, None);
            }
        });
    }

    /// 毎フレームの同期。`Loading`（再開の確定待ち）の間は表示も保留中の操作も残す。
    pub fn sync_audio_play(state: &AudioPlayState, applier: &WebApplier) {
        register_teardown();
        fandhe_platform_web::on_mount_release("now-playing-controls", release_mount);
        let mount = applier.mount_id();
        let cmds = with(mount, |m| m.cmds.clone());
        let playing = match state.phase {
            AudioPhase::Playing => true,
            AudioPhase::Paused => false,
            AudioPhase::Loading => return,
            _ => {
                let (shown, number) = with(mount, |m| (m.shown.take(), m.number.take()));
                if let Some(number) = number {
                    crate::web::clear(Some(number));
                }
                if shown.is_some() {
                    applier.apply(os_media_cleared);
                }
                return;
            }
        };
        // ブラウザが表示を失った。再生・一時停止が切り替わった次の同期で出し直す。
        let lost = with(mount, |m| {
            let lost = m.number.is_some() && m.cmds.lost() == m.number;
            if lost {
                m.number = None;
            }
            lost
        });
        if lost {
            applier.apply(|s| set_os_media_status(s, OsMediaStatus::Failed));
        }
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
        if with(mount, |m| m.shown.replace(playing)) == Some(playing) {
            return;
        }
        let a = applier.clone();
        let wake: Rc<dyn Fn()> = Rc::new(move || a.apply(|_| {}));
        let status = match crate::web::publish(&cmds, wake, playing) {
            Ok(number) => {
                with(mount, |m| m.number = Some(number));
                OsMediaStatus::Sent
            }
            Err(e) => {
                // 古い再生状態の表示を残さない。
                if let Some(number) = with(mount, |m| m.number.take()) {
                    crate::web::clear(Some(number));
                }
                to_status(&e)
            }
        };
        applier.apply(move |s| set_os_media_status(s, status));
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::router::Router;
    use fandhe_core::screens::audio_play::{AudioUpdate, OsCommandSeen, apply_update, play, stop};
    use std::sync::mpsc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    /// 番号と受け口は本物の `Router` に任せ、OS の呼び出しだけを記録する。
    struct Fake {
        router: Router,
        publishes: Mutex<Vec<bool>>,
        clears: Mutex<usize>,
        err: Mutex<Option<NowPlayingControlsError>>,
    }

    impl Fake {
        fn push(&self, cmd: OsMediaCommand) -> bool {
            self.router.push(0, cmd)
        }
        fn clears(&self) -> usize {
            *self.clears.lock().unwrap()
        }
    }

    impl NowPlaying for Fake {
        fn publish(
            &self,
            info: NowPlayingInfo,
            commands: &SharedOsCommand,
        ) -> Result<u64, NowPlayingControlsError> {
            self.router.publish(commands, || {
                self.publishes.lock().unwrap().push(info.playing);
                self.err.lock().unwrap().take().map_or(Ok(0), Err)
            })
        }
        fn clear_if(&self, number: u64) {
            self.router
                .clear(Some(number), || *self.clears.lock().unwrap() += 1);
        }
        fn clear(&self) {
            self.router
                .clear(None, || *self.clears.lock().unwrap() += 1);
        }
        fn shutdown(&self) {}
    }

    struct H {
        fake: Fake,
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
                fake: Fake {
                    router: Router::new(),
                    publishes: Mutex::default(),
                    clears: Mutex::default(),
                    err: Mutex::default(),
                },
                session: Session::default(),
                sender: CompletionSender::new(tx, Arc::new(NoopWaker)),
                rx,
                state,
            }
        }
        /// 1 フレーム: 同期して、届いた Completion を画面へ反映する。
        fn frame(&mut self) {
            sync(&self.state, &self.sender, &self.fake, &self.session);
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
        h.fake.push(OsMediaCommand::Pause);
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
        assert!(h.fake.router.lose(None));
        h.frame();
        assert_eq!(h.state.os_media, OsMediaStatus::Failed);
        assert_eq!(*h.fake.publishes.lock().unwrap(), vec![true]);
        // 受付は止まっている。
        assert!(!h.fake.push(OsMediaCommand::Pause));
        // 次の状態変化で出し直し、終わった番号の失敗を持ち越さない。
        h.state.phase = AudioPhase::Paused;
        h.frame();
        h.frame();
        assert_eq!(*h.fake.publishes.lock().unwrap(), vec![true, false]);
        assert_eq!(h.state.os_media, OsMediaStatus::Sent);
    }

    #[test]
    fn os_pause_is_applied_without_failure() {
        let mut h = H::new();
        h.frame();
        h.fake.push(OsMediaCommand::Pause);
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
        h.fake.push(OsMediaCommand::Play);
        h.frame();
        assert_eq!(h.fake.clears(), 1);
        assert_eq!(h.session.cmds.take(), None);
        assert!(!h.fake.push(OsMediaCommand::Play));
        assert_eq!(h.state.phase, AudioPhase::Stopped);
        assert_eq!(h.state.os_media, OsMediaStatus::Off);
    }

    #[test]
    fn loading_keeps_pending_command_until_playing() {
        let mut h = H::new();
        h.frame();
        h.fake.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
        // 再開の確定待ちの間に届いた操作は取り出さず残す。
        play(&mut h.state);
        h.fake.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.session.cmds.take(), Some(OsMediaCommand::Pause));
        h.fake.push(OsMediaCommand::Pause);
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
        h.fake.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Paused);
        h.fake.push(OsMediaCommand::Play);
        h.fake.push(OsMediaCommand::Pause);
        h.frame();
        assert_eq!(h.state.phase, AudioPhase::Loading);
        assert_eq!(h.session.cmds.take(), Some(OsMediaCommand::Pause));
        h.fake.push(OsMediaCommand::Pause);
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
        h.fake.push(OsMediaCommand::Pause);
        h.fake.push(OsMediaCommand::Play);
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
            assert!(!h.fake.push(OsMediaCommand::Play));
            h.frame();
            // 毎フレーム呼び直さない。
            assert_eq!(h.fake.publishes.lock().unwrap().len(), 1);
        }
    }

    /// 画面が終わる道筋のどれでも、後から公開入口が出した表示と受け口には触れない。
    #[test]
    fn ending_the_screen_keeps_the_entry_display() {
        type End = fn(&mut H);
        let ends: [(&str, End); 3] = [
            ("停止", |h| {
                stop(&mut h.state);
                h.frame();
            }),
            ("画面の破棄", |h| h.session.release(&h.fake)),
            ("更新の失敗", |h| {
                h.state.phase = AudioPhase::Paused;
                *h.fake.err.lock().unwrap() = Some(NowPlayingControlsError::Internal);
                h.frame();
            }),
        ];
        for (name, end) in ends {
            let mut h = H::new();
            h.frame();
            let entry = SharedOsCommand::new();
            let info = NowPlayingInfo::new(true, None, None);
            h.fake.publish(info, &entry).unwrap();
            end(&mut h);
            assert_eq!(h.fake.clears(), 0, "{name}");
            assert!(h.fake.push(OsMediaCommand::Pause), "{name}");
            assert_eq!(entry.take(), Some(OsMediaCommand::Pause), "{name}");
        }
    }

    /// 画面の破棄では画面の表示を取り下げ、開き直した画面は最初から出し直す。
    #[test]
    fn screen_drop_clears_its_display_and_reopened_screen_publishes() {
        let mut h = H::new();
        h.frame();
        h.session.release(&h.fake);
        assert_eq!(h.fake.clears(), 1);
        assert!(!h.fake.push(OsMediaCommand::Play));
        h.frame();
        assert_eq!(*h.fake.publishes.lock().unwrap(), vec![true, true]);
    }

    /// 更新に失敗したら、古い再生状態の表示を残さない。
    #[test]
    fn failed_update_clears_the_previous_display() {
        let mut h = H::new();
        h.frame();
        h.state.phase = AudioPhase::Paused;
        *h.fake.err.lock().unwrap() = Some(NowPlayingControlsError::Internal);
        h.frame();
        assert_eq!(h.fake.clears(), 1);
        assert_eq!(h.state.os_media, OsMediaStatus::Failed);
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
        sync(&h.state, &h.sender, &np, &h.session);
        while let Ok(c) = h.rx.try_recv() {
            c(&mut h.state);
        }
        assert_eq!(h.state.os_media, OsMediaStatus::Unsupported);
    }
}

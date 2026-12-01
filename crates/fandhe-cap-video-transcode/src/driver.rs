//! Phase 11（端末機能の拡充ループ、親 #340）型サンプル「動画の変換」（Issue #1014）の effect ドライバ。
//! `fandhe_core::screens::video_transcode`（端末依存ゼロ）の要求を観測し、ワーカースレッドで
//! `crate::contract::VideoTranscode` を呼んで `CompletionSender` 経由で結果を返す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、`app::EffectFn` 参照）。契約（結果の種類・期限・解放の失敗・守る範囲）の SSOT は
//! `crate::contract`。
//!
//! # Web（wasm32）
//!
//! 公開入口の [`begin_video_transcode`] / [`poll_video_transcode`] / [`discard_video_transcode`] と、DOM 出力の画面
//! （`fandhe-web-dom` の `demo.rs`）用の同名の wasm32 版 `video_transcode_effect`（`fandhe_platform_web::Applier` を受け取る）が
//! `web.rs`（#1514 で `fandhe-web-dom` から移した）を使う。両者は slot と codec を共有しない（要求ごとに作って閉じるため）。
//! ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を使うため wasm32 では外す（`contract` の「Web（wasm32）」）。
//!
//! # OS 別の分担（dispatch は #1014 で最終形。後続の子は自分の OS のモジュールだけを埋める）
//!
//! - macOS: [`crate::apple::AppleVideoTranscode`]（#1014）
//! - iOS: `ios_video_transcode` 経由で `AppleVideoTranscode`（#1016 b-ios）
//! - Windows: `windows_video_transcode`（#1015。いまはスタブ）
//! - Android: `android_video_transcode`（#1017 b-android）
//! - それ以外（Linux）: `UnsupportedVideoTranscode` 固定（ダミーの成功実装へは倒さない）
//!
//! # 期限（契約表 3）
//!
//! 期限は本ドライバだけが持つ。起点は要求を観測した時の `Instant`（単調時計）。毎フレーム、
//! 処理中でセッションの世代が一致するとき `elapsed >= deadline` なら `Timeout` を確定して
//! セッションを空にし、まだなら `request_repaint_after` で次の判定を予約する。確定後に
//! ワーカーが返す結果は画面側の世代・状態照合（`finish_transcode`）で捨てられる。ワーカー自身も
//! 期限超過を `Timeout` にし、期限後に届いた成功を成功として扱わない。
//!
//! # 一時ファイルの追跡（契約表 9）
//!
//! 変換は一時ファイルを経由する実装（Apple・Windows）が使う [`Leftovers`] を本モジュールに置く。
//! 消せなかった一時ファイルは記録し、次の要求の開始前に [`Leftovers::ensure_released`] で再削除する。
//! 確かめられなければ OS を呼ばずに `RELEASE_PENDING` で失敗にする。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use crate::contract::TRANSCODE_DEADLINE;
use crate::contract::{
    EMPTY, MISMATCH, NOT_SMALLER, RELEASE_PENDING, SOURCE_HEIGHT, SOURCE_WIDTH, TIMEOUT,
    UNREADABLE, VideoTranscode, check_mp4_video, source_duration,
};
#[cfg(any(target_arch = "wasm32", test))]
use crate::contract::{SOURCE_FPS, TARGET_HEIGHT, TARGET_WIDTH, check_decoded};
use crate::error::VideoTranscodeError;
use fandhe_core::screens::video_transcode::{
    GENERIC_FAILED_MESSAGE, RELEASE_PENDING_MESSAGE, VideoContainer, VideoTranscodeFailure,
    VideoTranscodeOutput,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::video_transcode::{
    VideoTranscodePhase, VideoTranscodeState, finish_transcode, mark_running, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;
use fandhe_runtime::request_slot::RequestSlot;

/// 現在のプラットフォームに応じた `VideoTranscode` 実装を返す（dispatch の最終形）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える。
/// Web（wasm32）は移した後も `Unsupported` で、begin / poll を使う（`contract` の「Web（wasm32）」）。
pub fn platform_video_transcode() -> Arc<dyn VideoTranscode> {
    register_teardown();
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::apple::AppleVideoTranscode)
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    {
        Arc::new(crate::contract::UnsupportedVideoTranscode)
    }
}

/// 消せなかった一時ファイルの追跡（Apple・Windows の実装が使う）。
///
/// 解放の失敗を握りつぶして「閉じた」扱いにしない（契約表 9）。記録は次の要求の開始前に
/// [`Self::ensure_released`] が再削除して確かめる。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
    allow(dead_code)
)]
pub(crate) struct Leftovers(Mutex<Vec<PathBuf>>);

/// プロセス内で 1 つの追跡表（一時ファイルは `temp_dir` の共有領域に置かれるため）。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
    allow(dead_code)
)]
pub(crate) static LEFTOVERS: Leftovers = Leftovers::new();

/// ファイルを消す。存在しなければ成功扱い。
fn remove_if_exists(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
    allow(dead_code)
)]
impl Leftovers {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `paths` を消す。NotFound は成功扱い、それ以外の失敗は未解放として記録する。
    pub(crate) fn release(&self, paths: &[&Path]) {
        for p in paths {
            if !remove_if_exists(p) {
                self.mark_unreleased(p);
            }
        }
    }

    /// OS 操作がまだ終わっている保証がないなど、消す前に戻る経路で未解放として記録する。
    pub(crate) fn mark_unreleased(&self, path: &Path) {
        let mut g = self.lock();
        if !g.iter().any(|q| q == path) {
            g.push(path.to_path_buf());
        }
    }

    /// 記録を消し直す。消せないものが残れば `Internal(RELEASE_PENDING)`。
    pub(crate) fn ensure_released(&self) -> Result<(), VideoTranscodeError> {
        let mut g = self.lock();
        g.retain(|p| !remove_if_exists(p));
        if g.is_empty() {
            Ok(())
        } else {
            Err(VideoTranscodeError::Internal(RELEASE_PENDING))
        }
    }
}

/// 元動画と出力の一時ファイル `(src, out)` のパスを作る（内部生成のみ。外部入力を含めない）。
/// `temp_dir()/fandhe-video-transcode-<pid>-<seq>-{src,out}.mp4`。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
    allow(dead_code)
)]
pub(crate) fn temp_pair() -> (PathBuf, PathBuf) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir();
    let stem = format!("fandhe-video-transcode-{}-{seq}", std::process::id());
    (
        dir.join(format!("{stem}-src.mp4")),
        dir.join(format!("{stem}-out.mp4")),
    )
}

/// ドライバの可変状態（ネイティブのみ）。テストが並列で干渉しないよう static から切り出して引数で渡す。
///
/// 要求 1 件の追跡（採番・二重発送防止・破棄）は共通部品 [`RequestSlot`] に任せる。
/// `poll_and_finish` は通さない: 結果を置く側が OS コールバックではなく本ドライバ自身の
/// ワーカーで、完了は `CompletionSender` へ直接 push できるため。
/// 変換固有の期限管理（受付時刻と画面の世代）だけを `timing` に残す。
#[cfg(not(target_arch = "wasm32"))]
struct Session {
    slot: RequestSlot<()>,
    /// 進行中の要求の `(request_id, 画面の世代, 受付時刻)`。
    timing: Mutex<Option<(u64, u64, Instant)>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    const fn new() -> Self {
        Self {
            slot: RequestSlot::new(),
            timing: Mutex::new(None),
        }
    }

    fn reset(&self) {
        self.slot.reset();
        *self.timing.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
static SESSION: std::sync::OnceLock<Arc<Session>> = std::sync::OnceLock::new();

/// Activity 再生成時（`android_main` の再実行）と画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）に、ドライバの処理済み記録を破棄する。
/// 画面状態は `default()`（世代 0）に戻るため、完了後も残る記録（世代 1）を残すと次の
/// 「変換する」が発送されず飲み込まれる。古いワーカーの結果は古いアプリのチャネルへ届くので
/// 新しい画面には適用されない。走っている OS 呼び出しは止めず走り切らせる。
/// Web の DOM 出力の画面はマウントの破棄（`on_mount_release`）が片付けるため、ここでは何もしない。
pub fn reset_pending_tracking() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = SESSION.get() {
        s.reset();
    }
}

/// `VideoTranscodeError` を画面の失敗種別へ写す。内部識別子・OS コードは画面にもログにも出さず、
/// 上記以外は固定文言にする（security.md A09）。
pub(crate) fn to_failure(e: VideoTranscodeError) -> VideoTranscodeFailure {
    match e {
        VideoTranscodeError::Unsupported => VideoTranscodeFailure::Unsupported,
        VideoTranscodeError::Internal(TIMEOUT) => VideoTranscodeFailure::Timeout,
        VideoTranscodeError::Internal(EMPTY) => VideoTranscodeFailure::Empty,
        VideoTranscodeError::Internal(UNREADABLE) => VideoTranscodeFailure::Unreadable,
        VideoTranscodeError::Internal(NOT_SMALLER) => VideoTranscodeFailure::NotSmaller,
        VideoTranscodeError::Internal(MISMATCH) => VideoTranscodeFailure::Mismatch,
        VideoTranscodeError::Internal(RELEASE_PENDING) => {
            VideoTranscodeFailure::Failed(RELEASE_PENDING_MESSAGE.to_string())
        }
        _ => VideoTranscodeFailure::Failed(GENERIC_FAILED_MESSAGE.to_string()),
    }
}

/// ワーカーの本体: 変換 → 期限の確認 → 出力の読み直し。
#[cfg(not(target_arch = "wasm32"))]
fn run_worker(
    imp: &dyn VideoTranscode,
    started: Instant,
    deadline: Duration,
) -> Result<VideoTranscodeOutput, VideoTranscodeFailure> {
    let result = imp.transcode(deadline.saturating_sub(started.elapsed()));
    // 期限後に届いた結果は成功にしない（中身は見ない）。
    if started.elapsed() > deadline {
        return Err(VideoTranscodeFailure::Timeout);
    }
    let bytes = result.map_err(to_failure)?;
    let info = check_mp4_video(&bytes).map_err(to_failure)?;
    Ok(VideoTranscodeOutput {
        container: VideoContainer::Mp4,
        // 画面へ出す文字列は英数字だけ通す（出力由来の値をそのまま表示しない）。
        codec: info
            .codec
            .iter()
            .filter(|b| b.is_ascii_alphanumeric())
            .map(|b| char::from(*b))
            .collect(),
        source_width: SOURCE_WIDTH,
        source_height: SOURCE_HEIGHT,
        source_ms: source_duration().as_millis() as u64,
        output_width: info.width,
        output_height: info.height,
        output_ms: info.length().as_millis() as u64,
        output_bytes: bytes.len() as u64,
    })
}

/// 1 フレームぶんの処理。要求の発送と期限判定を行う。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &VideoTranscodeState,
    sender: &CompletionSender<VideoTranscodeState>,
    imp: &Arc<dyn VideoTranscode>,
    session: &Arc<Session>,
    deadline: Duration,
) {
    // 要求の観測と記録は同じロックの内側で行い、二重発送を防ぐ。
    let new_request = {
        let mut g = session.timing.lock().unwrap_or_else(|e| e.into_inner());
        match take_request(state) {
            Some(generation) if session.slot.snapshot().is_none() => {
                let started = Instant::now();
                let request_id = session.slot.begin();
                *g = Some((request_id, generation, started));
                Some((request_id, generation, started))
            }
            _ => {
                // 期限判定: 処理中でセッションの世代が一致するときだけ。
                if let (Some((request_id, r#gen, started)), VideoTranscodePhase::Running) =
                    (*g, &state.phase)
                    && r#gen == state.generation
                {
                    let elapsed = started.elapsed();
                    if elapsed >= deadline {
                        *g = None;
                        session.slot.clear(request_id);
                        let _ = sender.send(Box::new(move |s: &mut VideoTranscodeState| {
                            finish_transcode(s, r#gen, Err(VideoTranscodeFailure::Timeout));
                        }));
                    } else {
                        sender.request_repaint_after(deadline - elapsed);
                    }
                }
                None
            }
        }
    };
    let Some((request_id, generation, started)) = new_request else {
        return;
    };
    let _ = sender.send(Box::new(mark_running));
    sender.request_repaint_after(deadline);

    let worker_sender = sender.clone();
    let worker_imp = imp.clone();
    let worker_session = session.clone();
    let spawned = std::thread::Builder::new()
        .name("video-transcode".into())
        .spawn(move || {
            let result = run_worker(&*worker_imp, started, deadline);
            let _ = worker_sender.send(Box::new(move |s: &mut VideoTranscodeState| {
                // 完了キューの適用が遅れた場合も期限を守る（UI スレッド停止後の適用）。
                let result = match result {
                    Ok(_) if started.elapsed() > deadline => Err(VideoTranscodeFailure::Timeout),
                    r => r,
                };
                finish_transcode(s, generation, result);
                worker_session.slot.clear(request_id);
            }));
        });
    if spawned.is_err() {
        let session = session.clone();
        let _ = sender.send(Box::new(move |s: &mut VideoTranscodeState| {
            // `mark_running` の後に適用されるよう同じキューへ積む。
            finish_transcode(
                s,
                generation,
                Err(VideoTranscodeFailure::Failed(
                    GENERIC_FAILED_MESSAGE.to_string(),
                )),
            );
            session.slot.clear(request_id);
        }));
    }
}

/// `registry.rs` の `effect` 区画から `video_transcode` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn video_transcode_effect(
    state: &VideoTranscodeState,
    sender: &CompletionSender<VideoTranscodeState>,
) {
    register_teardown();
    static IMPL: std::sync::OnceLock<Arc<dyn VideoTranscode>> = std::sync::OnceLock::new();
    let imp = IMPL.get_or_init(platform_video_transcode);
    drive(
        state,
        sender,
        imp,
        SESSION.get_or_init(|| Arc::new(Session::default())),
        TRANSCODE_DEADLINE,
    );
}

/// Web の結果の検査（画面と公開入口で共通）。出力が 0 バイト → `EMPTY`、復号できない → `UNREADABLE`、
/// その後は [`check_decoded`]（寸法と長さ）。成功なら復号し直したフレームから測った長さを返す。
#[cfg(any(target_arch = "wasm32", test))]
fn verified_length(e: &crate::web::Encoded) -> Result<std::time::Duration, VideoTranscodeError> {
    let bytes: u64 = e.chunks.iter().map(|c| c.data.len() as u64).sum();
    let chunks = if bytes == 0 { 0 } else { e.chunks.len() };
    if chunks > 0 && e.decode_failed {
        return Err(VideoTranscodeError::Internal(UNREADABLE));
    }
    check_decoded(chunks, &e.frames, TARGET_WIDTH, TARGET_HEIGHT)
}

/// Web の結果 → 画面の表示（移す前の DOM 出力の画面と同じ。出力はコンテナなしで、寸法と長さは復号し直したフレームから求める）。
#[cfg(any(target_arch = "wasm32", test))]
fn screen_output(e: &crate::web::Encoded) -> Result<VideoTranscodeOutput, VideoTranscodeError> {
    let len = verified_length(e)?;
    // verified_length が非空・全フレーム同寸法を確かめ済み。
    let first = e.frames[0];
    Ok(VideoTranscodeOutput {
        container: VideoContainer::Raw,
        codec: e.label.to_string(),
        source_width: SOURCE_WIDTH,
        source_height: SOURCE_HEIGHT,
        source_ms: source_duration().as_millis() as u64,
        output_width: first.width,
        output_height: first.height,
        output_ms: len.as_millis() as u64,
        output_bytes: e.chunks.iter().map(|c| c.data.len() as u64).sum(),
    })
}

/// チャンクの時刻（マイクロ秒）→ 各サンプルの長さ。次のチャンクとの差で、最後は 1 フレーム分。
/// 時刻が増えていない・差が 32 bit に収まらないときは `None`（包まない）。
#[cfg(any(target_arch = "wasm32", test))]
fn sample_durations(timestamps: &[u64]) -> Option<Vec<u32>> {
    let last = 1_000_000 / SOURCE_FPS;
    timestamps
        .iter()
        .enumerate()
        .map(|(i, &t)| match timestamps.get(i + 1) {
            Some(&next) => next
                .checked_sub(t)
                .filter(|d| *d > 0)
                .and_then(|d| u32::try_from(d).ok()),
            None => Some(last),
        })
        .collect()
}

/// Web の結果 → 公開入口の MP4。H.264 のチャンクを `fandhe_device::mp4_mux::mux_h264`（時間軸はマイクロ秒）で包み、
/// ネイティブと同じ [`check_mp4_video`] に通す。包む前に画面と同じ検査（復号し直した寸法と長さ）を通す。
/// 包めない（avcC が無い・時刻が増えていない・先頭がキーフレームでない）は `Internal(UNREADABLE)`。
#[cfg(any(target_arch = "wasm32", test))]
fn to_mp4(e: &crate::web::Encoded) -> Result<Vec<u8>, VideoTranscodeError> {
    use fandhe_device::mp4_mux::{Sample, mux_h264};
    verified_length(e)?;
    let unreadable = VideoTranscodeError::Internal(UNREADABLE);
    let ts: Vec<u64> = e.chunks.iter().map(|c| c.timestamp_us).collect();
    let durations = sample_durations(&ts).ok_or(unreadable)?;
    let samples: Vec<Sample<'_>> = e
        .chunks
        .iter()
        .zip(durations)
        .map(|(c, duration)| Sample {
            data: &c.data,
            duration,
            sync: c.key,
        })
        .collect();
    let mp4 = mux_h264(
        &e.description,
        TARGET_WIDTH as u16,
        TARGET_HEIGHT as u16,
        1_000_000,
        &samples,
    )
    .map_err(|_| unreadable)?;
    check_mp4_video(&mp4)?;
    Ok(mp4)
}

/// マウント → （画面の世代, 走っている要求）。
#[cfg(target_arch = "wasm32")]
type ScreenJobs = std::collections::HashMap<u64, (u64, Option<std::rc::Rc<crate::web::Job>>)>;

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// マウントごとの画面の要求（世代と走っている要求）。DOM の effect はマイクロタスクへ遅らせて走るため、同じ世代を
    /// 観測し直しても二度始めない。マウントの破棄で外す。
    static SCREEN_JOBS: std::cell::RefCell<ScreenJobs> = std::cell::RefCell::new(ScreenJobs::new());
}

/// マウントの破棄（`fandhe_platform_web::on_mount_release`）。そのマウントの要求だけを止める（何も書き戻さない）。
#[cfg(target_arch = "wasm32")]
fn release_screen_mount(mount: u64) {
    let old = SCREEN_JOBS.with(|m| m.borrow_mut().remove(&mount));
    if let Some((_, Some(job))) = old {
        job.cancel();
    }
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// マウントごとに要求を 1 件走らせ、H.264 に対応しなければ VP9 → VP8 へ落とす（移す前と同じ）。`pagehide` は中断として書き戻す。
#[cfg(target_arch = "wasm32")]
pub fn video_transcode_effect(
    state: &fandhe_core::screens::video_transcode::VideoTranscodeState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::video_transcode::VideoTranscodeState,
    >,
) {
    register_teardown();
    use fandhe_core::screens::video_transcode::{
        finish_transcode, interrupt_transcode, mark_running, take_request,
    };

    fandhe_platform_web::on_mount_release("video-transcode", release_screen_mount);
    let mount = applier.mount_id();
    let Some(g) = take_request(state) else { return };
    if SCREEN_JOBS.with(|m| m.borrow().get(&mount).is_some_and(|(old, _)| *old == g)) {
        return;
    }
    release_screen_mount(mount);
    SCREEN_JOBS.with(|m| m.borrow_mut().insert(mount, (g, None)));
    applier.apply(mark_running);
    if !crate::web::available() {
        applier.apply(move |s| finish_transcode(s, g, Err(VideoTranscodeFailure::Unsupported)));
        return;
    }
    let a = applier.clone();
    let job = crate::web::start(false, move |r| match r {
        None => {}
        Some(Err(VideoTranscodeError::Internal(crate::web::INTERRUPTED))) => {
            a.apply(move |s| interrupt_transcode(s, g));
        }
        Some(r) => {
            let r = r.and_then(|e| screen_output(&e)).map_err(to_failure);
            a.apply(move |s| finish_transcode(s, g, r));
        }
    });
    SCREEN_JOBS.with(|m| m.borrow_mut().insert(mount, (g, Some(job))));
}

/// 公開入口（Web）の要求の記録。画面とは共有しない（`contract` の「Web（wasm32）」）。
#[cfg(target_arch = "wasm32")]
mod public {
    use fandhe_runtime::request_slot::{PublicEntry, SlotOwner};

    use super::{RequestSlot, VideoTranscodeError};

    pub(super) static SLOT: RequestSlot<Result<Vec<u8>, VideoTranscodeError>> = RequestSlot::new();
    pub(super) static ENTRY: PublicEntry = PublicEntry::new();
    /// 画面は slot を共有しないため、持ち主の印は常に空（`PublicEntry::begin` の引数を埋めるだけ）。
    pub(super) static NO_SCREEN: SlotOwner = SlotOwner::new();

    thread_local! {
        /// 公開入口の最後の要求（discard で止めるため）。
        pub(super) static JOB: std::cell::RefCell<Option<(u64, std::rc::Rc<crate::web::Job>)>> =
            const { std::cell::RefCell::new(None) };
    }
}

/// 画面の状態型に依存しない非同期の入口（Web だけ）。実行時に作った元動画を 640×360 の H.264 の MP4 へ変換する要求を始め、
/// 要求 id を返す。結果は [`poll_video_transcode`] で 1 度だけ取り、使わない要求は [`discard_video_transcode`] で捨てる。
///
/// secure context でない・WebCodecs が無い → `Unsupported`、公開入口の要求が途中・未取得 → `Internal("video_transcode busy")`。
/// どれも結果は届かない。H.264 の符号化と復号に対応しないブラウザは、その後に結果として `Err(Unsupported)` が届く。
/// Web 以外は `Unsupported`（同期の [`platform_video_transcode`] を使う）。
pub fn begin_video_transcode() -> Result<u64, VideoTranscodeError> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        if !crate::web::available() {
            return Err(VideoTranscodeError::Unsupported);
        }
        let id = public::ENTRY
            .begin(&public::SLOT, &public::NO_SCREEN)
            .ok_or(VideoTranscodeError::Internal(crate::web::BUSY))?;
        let job = crate::web::start(true, move |r| match r {
            Some(r) => {
                public::SLOT.deliver(id, r.and_then(|e| to_mp4(&e)));
                // `#[fandhe::main]` の画面が poll し直すよう、次の描画を起こす。
                fandhe_runtime::request_repaint();
            }
            // 取り消した要求の連なりが終わった。ここまで次の begin は busy。
            None => {
                public::SLOT.clear_if_pending(id);
            }
        });
        public::JOB.with(|j| *j.borrow_mut() = Some((id, job)));
        Ok(id)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(VideoTranscodeError::Unsupported)
    }
}

/// [`begin_video_transcode`] の結果を取り出す。届いていれば 1 度だけ `Some`（成功は [`check_mp4_video`] を満たした MP4 のバイト列）、
/// 未着・他の id・取り出し済み・捨てた id・Web 以外は `None`。`pagehide` で止めた要求は `Internal("video_transcode interrupted")`。
pub fn poll_video_transcode(request_id: u64) -> Option<Result<Vec<u8>, VideoTranscodeError>> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        public::ENTRY.poll(&public::SLOT, request_id, || {
            Err(VideoTranscodeError::Internal(crate::web::FAILED))
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_video_transcode`] の自分の要求を捨てる。途中なら codec を閉じて取り消す。自分の現在の要求のときだけ `true`
/// （他の id・取り出し済み・0・Web 以外は `false`）。Promise の連なりが終わるまで次の begin は busy で、遅れた結果は捨てる。
pub fn discard_video_transcode(request_id: u64) -> bool {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        if !public::ENTRY.discard(&public::SLOT, request_id) {
            return false;
        }
        let job = public::JOB.with(|j| {
            let mut j = j.borrow_mut();
            if j.as_ref().is_some_and(|(id, _)| *id == request_id) {
                j.take()
            } else {
                None
            }
        });
        if let Some((_, job)) = job {
            job.cancel();
        }
        true
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("video-transcode")
        .on_screen_drop(crate::reset_pending_tracking);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::{UnsupportedVideoTranscode, minimal_mp4_video};
    use fandhe_core::screens::video_transcode::{error_text, request_transcode};
    use std::sync::mpsc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<VideoTranscodeState>>;

    fn channel() -> (CompletionSender<VideoTranscodeState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 元動画の半分の寸法・同じ長さの最小の MP4。
    fn good() -> Vec<u8> {
        minimal_mp4_video(b"avc1", 640, 360, 15_000, 30_000, 30, false)
    }

    /// 指定の結果を返し、`sleep` だけ待つフェイク。
    struct Fake {
        result: fn() -> Result<Vec<u8>, VideoTranscodeError>,
        sleep: Duration,
    }
    impl VideoTranscode for Fake {
        fn transcode(&self, _: Duration) -> Result<Vec<u8>, VideoTranscodeError> {
            std::thread::sleep(self.sleep);
            (self.result)()
        }
    }

    fn fake(result: fn() -> Result<Vec<u8>, VideoTranscodeError>) -> Arc<dyn VideoTranscode> {
        Arc::new(Fake {
            result,
            sleep: Duration::ZERO,
        })
    }

    /// 要求を立てて 1 フレーム回し、届いた完了を `n` 件適用した状態を返す。
    fn run(imp: Arc<dyn VideoTranscode>, n: usize) -> VideoTranscodeState {
        let (sender, rx) = channel();
        let session = Arc::new(Session::default());
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        for _ in 0..n {
            let c = rx.recv_timeout(Duration::from_secs(5)).expect("完了が届く");
            c(&mut state);
        }
        state
    }

    fn failed(s: &VideoTranscodeState) -> &VideoTranscodeFailure {
        match &s.phase {
            VideoTranscodePhase::Failed(f) => f,
            p => panic!("失敗のはず: {p:?}"),
        }
    }

    #[test]
    fn no_request_does_nothing() {
        let (sender, rx) = channel();
        drive(
            &VideoTranscodeState::default(),
            &sender,
            &fake(|| Ok(good())),
            &Arc::new(Session::default()),
            Duration::from_secs(1),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn success_fills_dimensions_and_durations() {
        let s = run(fake(|| Ok(good())), 2);
        match s.phase {
            VideoTranscodePhase::Done(o) => {
                assert_eq!(o.container, VideoContainer::Mp4);
                assert_eq!(o.codec, "avc1");
                assert_eq!((o.source_width, o.source_height), (1280, 720));
                assert_eq!((o.output_width, o.output_height), (640, 360));
                assert_eq!((o.source_ms, o.output_ms), (2000, 2000));
                assert_eq!(o.output_bytes, good().len() as u64);
            }
            p => panic!("成功のはず: {p:?}"),
        }
    }

    #[test]
    fn codec_text_keeps_only_alphanumerics() {
        let m = minimal_mp4_video(b"a\x00<b", 640, 360, 15_000, 30_000, 30, false);
        let r = run_worker(
            &Fake {
                result: || Ok(Vec::new()),
                sleep: Duration::ZERO,
            },
            Instant::now(),
            Duration::from_secs(30),
        );
        assert_eq!(r, Err(VideoTranscodeFailure::Empty));
        struct Once(Vec<u8>);
        impl VideoTranscode for Once {
            fn transcode(&self, _: Duration) -> Result<Vec<u8>, VideoTranscodeError> {
                Ok(self.0.clone())
            }
        }
        let o = run_worker(&Once(m), Instant::now(), Duration::from_secs(30)).unwrap();
        assert_eq!(o.codec, "ab");
    }

    #[test]
    fn failures_map_to_their_kinds() {
        let s = run(fake(|| Ok(Vec::new())), 2);
        assert_eq!(failed(&s), &VideoTranscodeFailure::Empty);
        let s = run(fake(|| Ok(b"garbage".to_vec())), 2);
        assert_eq!(failed(&s), &VideoTranscodeFailure::Unreadable);
        let s = run(
            fake(|| {
                Ok(minimal_mp4_video(
                    b"avc1", 1280, 720, 15_000, 30_000, 30, false,
                ))
            }),
            2,
        );
        assert_eq!(failed(&s), &VideoTranscodeFailure::NotSmaller);
        let s = run(
            fake(|| Ok(minimal_mp4_video(b"avc1", 640, 360, 1000, 500, 30, false))),
            2,
        );
        assert_eq!(failed(&s), &VideoTranscodeFailure::Mismatch);
        let s = run(Arc::new(UnsupportedVideoTranscode), 2);
        assert_eq!(failed(&s), &VideoTranscodeFailure::Unsupported);
        let s = run(fake(|| Err(VideoTranscodeError::Internal(TIMEOUT))), 2);
        assert_eq!(failed(&s), &VideoTranscodeFailure::Timeout);
    }

    #[test]
    fn internal_ids_never_reach_screen_text() {
        let s = run(
            fake(|| Err(VideoTranscodeError::Internal("secret os detail"))),
            2,
        );
        let text = error_text(&s);
        assert!(!text.contains("secret"), "{text}");
        assert!(matches!(failed(&s), VideoTranscodeFailure::Failed(_)));
    }

    #[test]
    fn release_pending_is_a_fixed_message_failure() {
        let s = run(
            fake(|| Err(VideoTranscodeError::Internal(RELEASE_PENDING))),
            2,
        );
        let text = error_text(&s);
        assert!(text.contains(RELEASE_PENDING_MESSAGE), "{text}");
        assert!(!text.contains("video_transcode"), "{text}");
    }

    #[test]
    fn worker_past_deadline_is_timeout_even_with_good_output() {
        let imp: Arc<dyn VideoTranscode> = Arc::new(Fake {
            result: || Ok(good()),
            sleep: Duration::from_millis(60),
        });
        let (sender, rx) = channel();
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        drive(
            &state,
            &sender,
            &imp,
            &Arc::new(Session::default()),
            Duration::from_millis(20),
        );
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(5)).unwrap()(&mut state);
        }
        assert_eq!(failed(&state), &VideoTranscodeFailure::Timeout);
    }

    #[test]
    fn late_apply_past_deadline_is_timeout() {
        let (sender, rx) = channel();
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        drive(
            &state,
            &sender,
            &fake(|| Ok(good())),
            &Arc::new(Session::default()),
            Duration::from_millis(100),
        );
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        first(&mut state);
        second(&mut state);
        assert_eq!(failed(&state), &VideoTranscodeFailure::Timeout);
    }

    #[test]
    fn frame_deadline_times_out_and_late_worker_result_is_ignored() {
        let imp: Arc<dyn VideoTranscode> = Arc::new(Fake {
            result: || Ok(good()),
            sleep: Duration::from_millis(300),
        });
        let (sender, rx) = channel();
        let session = Arc::new(Session::default());
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        let deadline = Duration::from_millis(30);
        drive(&state, &sender, &imp, &session, deadline);
        // mark_running を適用
        rx.recv_timeout(Duration::from_secs(5)).unwrap()(&mut state);
        std::thread::sleep(Duration::from_millis(60));
        drive(&state, &sender, &imp, &session, deadline);
        rx.recv_timeout(Duration::from_secs(5)).unwrap()(&mut state);
        assert_eq!(failed(&state), &VideoTranscodeFailure::Timeout);
        // 遅れて届いたワーカーの結果は無視される
        rx.recv_timeout(Duration::from_secs(5)).unwrap()(&mut state);
        assert_eq!(failed(&state), &VideoTranscodeFailure::Timeout);
    }

    #[test]
    fn double_drive_before_mark_applied_runs_once() {
        let (sender, rx) = channel();
        let imp = fake(|| Ok(good()));
        let session = Arc::new(Session::default());
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(200));
        // mark_running 1 + finish 1
        let mut n = 0;
        while rx.try_recv().is_ok() {
            n += 1;
        }
        assert_eq!(n, 2);
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が [`SESSION`] の発送の守り（slot）と期限の記録を空ける（#1741）。
    /// OS 実装は呼ばない。[`SESSION`] を触るのはこの試験だけ。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        let s = SESSION.get_or_init(|| Arc::new(Session::default()));
        let id = s.slot.begin();
        *s.timing.lock().unwrap() = Some((id, 1, Instant::now()));
        fandhe_runtime::teardown::run_screen_drop();
        assert!(s.slot.snapshot().is_none() && s.timing.lock().unwrap().is_none());
    }

    #[test]
    fn reset_lets_a_fresh_screen_dispatch_again() {
        let (sender, rx) = channel();
        let imp = fake(|| Ok(good()));
        let session = Arc::new(Session::default());
        session.slot.begin();
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        assert!(rx.try_recv().is_err(), "記録が残ると飲み込まれる");
        session.reset();
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn reset_then_stale_clear_does_not_consume_new_request() {
        let (sender, _rx) = channel();
        let imp = fake(|| Ok(good()));
        let session = Arc::new(Session::default());
        let old_id = session.slot.begin();
        session.reset();
        let mut state = VideoTranscodeState::default();
        request_transcode(&mut state);
        drive(&state, &sender, &imp, &session, Duration::from_secs(30));
        // 古い要求の後始末が、reset 後の新しい要求の記録を消さない。
        session.slot.clear(old_id);
        assert!(session.slot.snapshot().is_some());
    }

    #[test]
    fn fallback_platform_is_unsupported_on_linux() {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_os = "android"
        )))]
        assert!(matches!(
            platform_video_transcode().transcode(Duration::ZERO),
            Err(VideoTranscodeError::Unsupported)
        ));
    }

    /// テスト専用の一時ディレクトリ（プロセス・連番で一意）。
    fn scratch(tag: &str) -> PathBuf {
        let (p, _) = temp_pair();
        let dir = p.with_file_name(format!("fandhe-vt-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn leftovers_missing_file_is_success_and_unremovable_is_tracked() {
        let dir = scratch("leftovers");
        let l = Leftovers::new();
        // 存在しないファイルは成功扱い
        l.release(&[&dir.join("none.mp4")]);
        assert!(l.ensure_released().is_ok());
        // 消せないもの（空でないディレクトリ）は記録され、ensure_released が Err を返す
        let stuck = dir.join("stuck.mp4");
        std::fs::create_dir_all(stuck.join("inner")).unwrap();
        l.release(&[&stuck]);
        assert!(matches!(
            l.ensure_released(),
            Err(VideoTranscodeError::Internal(RELEASE_PENDING))
        ));
        // 解消すれば通る
        std::fs::remove_dir_all(&stuck).unwrap();
        assert!(l.ensure_released().is_ok());
        // 実在するファイルは消える
        let f = dir.join("a.mp4");
        std::fs::write(&f, b"x").unwrap();
        l.release(&[&f]);
        assert!(!f.exists());
        assert!(l.ensure_released().is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_pair_is_unique_and_internal_only() {
        let (a, b) = temp_pair();
        let (c, _) = temp_pair();
        assert_ne!(a, c);
        assert_ne!(a, b);
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("fandhe-video-transcode-"), "{name}");
    }
}

/// Web の結果の写像（`screen_output`・`to_mp4`）はブラウザに依らないため、ホストのテストで確かめる。
#[cfg(test)]
mod web_tests {
    use super::*;
    use crate::contract::{DecodedFrame, SOURCE_FRAMES};
    use crate::web::{Chunk, Encoded};

    const FRAME_US: u64 = 1_000_000 / SOURCE_FPS as u64;

    /// 15 fps・30 フレーム・640×360 の結果（avcC と長さ前置きの NAL 1 つ）。
    fn encoded() -> Encoded {
        Encoded {
            label: "avc1",
            chunks: (0..u64::from(SOURCE_FRAMES))
                .map(|i| Chunk {
                    data: vec![0, 0, 0, 2, 0x65, 0x88],
                    timestamp_us: i * FRAME_US,
                    key: i == 0,
                })
                .collect(),
            description: vec![1, 0x42, 0, 0x1f, 0xff, 0xe1, 0, 0],
            frames: (0..u64::from(SOURCE_FRAMES))
                .map(|i| DecodedFrame {
                    width: 640,
                    height: 360,
                    timestamp_us: i * FRAME_US,
                })
                .collect(),
            decode_failed: false,
        }
    }

    #[test]
    fn screen_output_matches_the_dom_screen() {
        let o = screen_output(&encoded()).unwrap();
        assert_eq!(o.container, VideoContainer::Raw);
        assert_eq!(o.codec, "avc1");
        assert_eq!(
            (o.source_width, o.source_height, o.source_ms),
            (1280, 720, 2000)
        );
        assert_eq!((o.output_width, o.output_height), (640, 360));
        assert_eq!(o.output_bytes, 6 * 30);
        assert!(o.output_ms.abs_diff(2000) <= 200);
        let fail = |e: Encoded| screen_output(&e).map_err(to_failure).unwrap_err();
        let mut e = encoded();
        e.chunks.iter_mut().for_each(|c| c.data.clear());
        assert_eq!(fail(e), VideoTranscodeFailure::Empty);
        assert_eq!(
            fail(Encoded {
                decode_failed: true,
                ..encoded()
            }),
            VideoTranscodeFailure::Unreadable
        );
        let mut e = encoded();
        e.frames
            .iter_mut()
            .for_each(|f| (f.width, f.height) = (1280, 720));
        assert_eq!(fail(e), VideoTranscodeFailure::NotSmaller);
        let mut e = encoded();
        e.frames.truncate(15);
        assert_eq!(fail(e), VideoTranscodeFailure::Mismatch);
    }

    #[test]
    fn to_mp4_wraps_and_checks() {
        let mp4 = to_mp4(&encoded()).unwrap();
        let info = check_mp4_video(&mp4).unwrap();
        assert_eq!(&info.codec, b"avc1");
        assert_eq!((info.width, info.height), (640, 360));
        assert_eq!(info.sample_count, SOURCE_FRAMES);
        assert!(info.length().as_millis().abs_diff(2000) <= 200);
        let unreadable = Err(VideoTranscodeError::Internal(UNREADABLE));
        // avcC が無い・先頭がキーフレームでない・時刻が増えていない
        assert_eq!(
            to_mp4(&Encoded {
                description: Vec::new(),
                ..encoded()
            }),
            unreadable
        );
        let mut e = encoded();
        e.chunks[0].key = false;
        assert_eq!(to_mp4(&e), unreadable);
        let mut e = encoded();
        e.chunks[3].timestamp_us = e.chunks[2].timestamp_us;
        assert_eq!(to_mp4(&e), unreadable);
        // 復号の検査を先に通す（包めても長さが合わなければ包まない）
        let mut e = encoded();
        e.frames.truncate(15);
        assert_eq!(to_mp4(&e), Err(VideoTranscodeError::Internal(MISMATCH)));
        // チャンクが落ちて MP4 の長さが合わない
        let mut e = encoded();
        e.chunks.truncate(10);
        assert_eq!(to_mp4(&e), Err(VideoTranscodeError::Internal(MISMATCH)));
    }

    #[test]
    fn durations_follow_timestamps() {
        assert_eq!(sample_durations(&[0, 10, 30]), Some(vec![10, 20, 66_666]));
        assert_eq!(sample_durations(&[]), Some(vec![]));
        assert_eq!(sample_durations(&[5, 5]), None);
        assert_eq!(sample_durations(&[0, u64::from(u32::MAX) + 1]), None);
    }

    #[test]
    fn web_entries_are_unsupported_off_the_web() {
        assert_eq!(
            begin_video_transcode(),
            Err(VideoTranscodeError::Unsupported)
        );
        assert_eq!(poll_video_transcode(1), None);
        assert!(!discard_video_transcode(1));
    }
}

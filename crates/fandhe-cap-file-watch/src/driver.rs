//! Phase 11 の拡充ループ（親 #1143）型サンプル「フォルダの変更監視」（Issue #1410）の effect ドライバ。
//! `fandhe_core::screens::file_watch_show`（端末依存ゼロ）の要求を `take_start` / `take_op` で観測し、
//! `crate::contract::FileWatch` を呼んで、結果を `CompletionSender` 経由で注入する
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる
//! 契約、`app::EffectFn` 参照）。契約の SSOT は `fandhe_cap_file_watch`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_file_watch`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `macos_file_watch`、Windows: `windows_file_watch`（#1411）、
//! iOS: `ios_file_watch`（#1412）、Android: `android_file_watch`（#1413））。それ以外は
//! `UnsupportedFileWatch` 固定で、ダミーの成功実装へは倒さない。Web は今は本ドライバを通らない（#1414。移した後は下の「Web（wasm32）」）。
//! OS のコールバックは [`register`] で得た `id` を持ち、[`fire`] を呼ぶ。macOS / iOS は
//! `extern "C"` の受け口 `fandhe_rust_file_watch_fire` を使う。
//!
//! # 方式と並行性
//!
//! 合図（`Changed`）は `pending` フラグに畳み、wake 用の空の完了を 1 件だけ送る（100 回届いても
//! 完了は 1 件）。記録は UI スレッドのこの effect が [`scan`] と [`diff`] で作る。開始・停止・
//! 操作・再走査は全てこの 1 本の effect に集約し（契約表 11）、OS コールバックが触るのは
//! `pending` と完了の送信だけ。共通コアは `fandhe-device` の型を持てず effect は `&S` しか受け取れない
//! ため、基準の走査結果は [`ACTIVE`] に置く。停止は guard の drop で、ロックの外で行う。
//!
//! # 選んだフォルダ（Issue #37）
//!
//! 「フォルダを選ぶ」は `take_pick` で観測し、UI スレッドから `fandhe_device::file_picker::pick_folder`
//! を同期で呼ぶ（file_pick と同じ。ダイアログを閉じるまでブロックする）。選んだパスは [`PICKED`] に
//! `id` つきで置き、コアの状態には表示名と `id` だけを渡す。開始時は `state.picked.id` が [`PICKED`] と
//! 一致するときだけそのパスを監視し、不一致なら開始失敗にする（作業フォルダへ黙って倒さない）。
//! 選んだフォルダでは `create_dir_all` も確認用の操作もしない（コア側が操作要求を立てない）。
//!
//! エラー文言・ログにパス・ファイル名・OS のメッセージを出さない（security.md A09）。
//!
//! # Web（wasm32）
//!
//! 本 crate の `web.rs` へ移した後（#1514）は、[`platform_file_watch`] の wasm32 分岐が Web の実装（`FileSystemObserver` + OPFS）を返し、
//! 公開入口の `begin_file_watch_scan` / `poll_file_watch_scan` / `discard_file_watch_scan` と、DOM 出力の画面用の同名の wasm32 版
//! `file_watch_show_effect`（`fandhe_platform_web::Applier` を受け取る）が `web.rs` を使う。公開入口と画面は observer と記録を
//! 共有しない。ネイティブ版の effect は `std::fs` の走査とフォルダ選択を使うため wasm32 では外す（`contract` の「Web（wasm32）」）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android"
)))]
use crate::contract::UnsupportedFileWatch;
use crate::contract::{
    ChangeKind, FileWatch, FolderScan, OnSignal, WatchGuard, WatchSignal, create_sample,
    delete_sample, diff, scan, update_sample,
};
use crate::error::FileWatchError;
use fandhe_core::screens::file_watch_show::{
    FileWatchShowState, OpKind, PickedFolder, RecordKind, StartInfo, WatchFailure, WatchPhase,
    apply_scan, finish_op, finish_pick, finish_start, mark_failed, take_op, take_pick, take_start,
};

use fandhe_runtime::CompletionSender;

/// 画面へ出す固定の失敗文言（OS の生コード・名前は出さない）。
const START_FAILED: &str = "監視の開始";
const OP_FAILED: &str = "ファイルの操作";
const PICK_FAILED: &str = "フォルダの選択";

/// 作業フォルダの名前（デスクトップは `~/.fandhe/file-watch`）。
const WORK_DIR_NAME: &str = "file-watch";

/// 現在のプラットフォームに応じた `FileWatch` 実装を返す（状態を持たないため呼び出しごとに構築）。
/// Web（wasm32）は移した後に Web の実装を返す（走査は begin / poll。`contract` の「Web（wasm32）」）。
pub fn platform_file_watch() -> Arc<dyn FileWatch> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    {
        Arc::new(UnsupportedFileWatch)
    }
}

// ---- 登録表（全 OS 共通）-------------------------------------------------------------------

// 登録表は macOS 以外では後続の子（#1411〜#1413）が使い始めるまで未使用。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
type Callbacks = Mutex<HashMap<u64, OnSignal>>;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
static CALLBACKS: std::sync::LazyLock<Callbacks> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// OS コールバックが引く `id` を発行して合図の送り先を登録する。OS 側は生ポインタではなく
/// この `id` だけを持ち、停止後に遅れて届いた呼び出しは [`fire`] が捨てる。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn register(cb: OnSignal) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock(&CALLBACKS).insert(id, cb);
    id
}

/// 登録を外す。停止の最初に呼び、以後の [`fire`] は何もしない。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn unregister(id: u64) {
    lock(&CALLBACKS).remove(&id);
}

/// 合図を送る。ロックの内側では呼ばず、登録表に無い `id`（停止後の遅れた呼び出し）は捨てる。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn fire(id: u64, signal: WatchSignal) {
    let cb = lock(&CALLBACKS).get(&id).cloned();
    if let Some(cb) = cb {
        cb(signal);
    }
}

/// 受け口の `kind`（0 = 変化の合図）を合図へ写す。未知の値で「動いている」を装わず `Failed`。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", test)),
    allow(dead_code)
)]
fn signal_from_code(kind: i32) -> WatchSignal {
    if kind == 0 {
        WatchSignal::Changed
    } else {
        WatchSignal::Failed
    }
}

/// `.m`（macOS / iOS）のコールバックから呼ばれる受け口。`kind` は 0 = 変化、それ以外 = 失敗。
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_file_watch_fire(id: u64, kind: i32) {
    fire(id, signal_from_code(kind));
}

// ---- ドライバ ------------------------------------------------------------------------------

/// 実行中の監視 1 件。
struct ActiveWatch {
    /// drop で OS の監視を止める。
    _guard: Box<dyn WatchGuard>,
    /// 開始要求の世代。
    generation: u64,
    /// 作業フォルダ（実パス）。
    dir: PathBuf,
    /// 基準の走査結果。
    prev: FolderScan,
    /// 再走査待ちの合図があるか（まとめ送り用）。
    pending: Arc<AtomicBool>,
}

static ACTIVE: Mutex<Option<ActiveWatch>> = Mutex::new(None);

/// 利用者が選んだフォルダ `(id, 実パス)`。パスはコアの状態へ渡さない。
type PickedSlot = Mutex<Option<(u64, PathBuf)>>;
static PICKED: PickedSlot = Mutex::new(None);
thread_local! {
    /// `do_pick` 実行中の世代（再入ガード。drive は UI スレッドからのみ呼ばれる）。
    static PICK_IN_FLIGHT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
static NEXT_PICK_ID: AtomicU64 = AtomicU64::new(1);

/// 選択要求を処理して `finish_pick` を送る。`canonicalize` で実在を確かめてから保持する。
fn do_pick(
    sender: &Sender,
    picked: &PickedSlot,
    pick: &dyn Fn() -> Result<Option<PathBuf>, FileWatchError>,
    generation: u64,
) {
    let result = pick()
        .and_then(|o| match o {
            None => Ok(None),
            Some(p) => {
                let real = std::fs::canonicalize(&p).map_err(|_| FileWatchError::Internal)?;
                let label = real
                    .file_name()
                    .and_then(|n| fandhe_device::device_info::clean_text(&n.to_string_lossy()))
                    .unwrap_or_else(|| "選んだフォルダ".to_string());
                let id = NEXT_PICK_ID.fetch_add(1, Ordering::Relaxed);
                *lock(picked) = Some((id, real));
                Ok(Some(PickedFolder { id, label }))
            }
        })
        .map_err(|e| to_failure(e, PICK_FAILED));
    let _ = sender.send(Box::new(move |s: &mut FileWatchShowState| {
        finish_pick(s, generation, result)
    }));
}

/// 作業フォルダを解決して作る。外部入力からパスを組み立てない。
fn work_dir() -> Result<PathBuf, FileWatchError> {
    #[cfg(target_os = "ios")]
    let base = {
        // iOS はアプリコンテナ直下の `Documents/`（`$HOME` がコンテナのルートを指す）。
        // iOS は対応 OS のため、保存先を解決できないのは「非対応」ではなく開始の失敗（Android 分岐と同じ `Internal`）。
        #[allow(deprecated)]
        std::env::home_dir()
            .map(|home| home.join("Documents"))
            .ok_or(FileWatchError::Internal)?
    };
    #[cfg(target_os = "android")]
    let base = fandhe_platform_android::android_app()
        .and_then(|app| app.internal_data_path())
        .ok_or(FileWatchError::Internal)?;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    let base = fandhe_device::storage::FsStorage::desktop_default()
        .map_err(|_| FileWatchError::Internal)?
        .0;
    let dir = base.join(WORK_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(|_| FileWatchError::Internal)?;
    Ok(dir)
}

fn to_failure(e: FileWatchError, message: &str) -> WatchFailure {
    match e {
        FileWatchError::Unsupported => WatchFailure::Unsupported,
        _ => WatchFailure::Failed(message.to_string()),
    }
}

fn to_record_kind(k: ChangeKind) -> RecordKind {
    match k {
        ChangeKind::Created => RecordKind::Created,
        ChangeKind::Modified => RecordKind::Modified,
        ChangeKind::Deleted => RecordKind::Deleted,
    }
}

type Sender = CompletionSender<FileWatchShowState>;

/// 開始を処理する。失敗した経路では guard（登録解除 + 停止）を drop してから失敗を返す。
fn do_start(
    sender: &Sender,
    active: &Mutex<Option<ActiveWatch>>,
    fw: &dyn FileWatch,
    resolve_dir: &dyn Fn() -> Result<PathBuf, FileWatchError>,
    generation: u64,
) -> Result<StartInfo, WatchFailure> {
    let fail = |e| to_failure(e, START_FAILED);
    let dir = resolve_dir().map_err(fail)?;
    let pending = Arc::new(AtomicBool::new(false));
    let cb: OnSignal = {
        let (sender, pending) = (sender.clone(), pending.clone());
        Arc::new(move |sig| match sig {
            WatchSignal::Changed => {
                if !pending.swap(true, Ordering::SeqCst) {
                    // wake 用の空の完了。送信失敗（終了中）は無視してよい。
                    let _ = sender.send(Box::new(|_: &mut FileWatchShowState| {}));
                }
            }
            WatchSignal::Failed => {
                let _ = sender.send(Box::new(move |s: &mut FileWatchShowState| {
                    mark_failed(s, generation)
                }));
            }
        })
    };
    // 登録 → OS 開始 → 基準の走査の順。走査の失敗では guard をここで drop する。
    let guard = fw.start(&dir, cb).map_err(fail)?;
    let prev = scan(&dir).map_err(fail)?;
    let info = StartInfo {
        folder: dir.display().to_string(),
        count: prev.files.len(),
        truncated: prev.truncated,
    };
    *lock(active) = Some(ActiveWatch {
        _guard: guard,
        generation,
        dir,
        prev,
        pending,
    });
    Ok(info)
}

fn do_op(dir: &std::path::Path, kind: OpKind) -> Result<bool, FileWatchError> {
    match kind {
        OpKind::Create => create_sample(dir).map(|_| true),
        OpKind::Update => update_sample(dir),
        OpKind::Delete => delete_sample(dir),
    }
}

/// 毎フレーム 1 回、UI スレッドで同期に処理する（テストから任意の実装を差し込めるよう切り出す）。
fn drive(
    state: &FileWatchShowState,
    sender: &Sender,
    active: &Mutex<Option<ActiveWatch>>,
    fw: &dyn FileWatch,
    resolve_dir: &dyn Fn() -> Result<PathBuf, FileWatchError>,
    picked: &PickedSlot,
    pick: &dyn Fn() -> Result<Option<PathBuf>, FileWatchError>,
) {
    // 0. フォルダ選択（UI スレッドで同期。開始より前に処理して、選択後の開始が新しい選択を使う）。
    // macOS の NSOpenPanel は入れ子 run loop を回すため、ダイアログ表示中に drive が再入しうる。
    // 処理中の世代は飛ばし、同じ世代でダイアログを二重に開かない（UI スレッド限定の in-flight ガード）。
    if let Some(generation) = take_pick(state)
        && PICK_IN_FLIGHT.with(|c| c.replace(Some(generation))) != Some(generation)
    {
        do_pick(sender, picked, pick, generation);
        PICK_IN_FLIGHT.with(|c| c.set(None));
    }

    // 1. 照合: 画面が監視中でない / 世代が違う監視は止める。利用者の停止、`Failed` の合図、
    //    Android の Activity 再生成後の初期 state、古い世代をここ 1 か所で吸収する。
    let stale = {
        let mut g = lock(active);
        let keep = g.as_ref().is_some_and(|w| {
            state.phase != WatchPhase::Idle && state.watch_generation == w.generation
        });
        if keep { None } else { g.take() }
    };
    drop(stale); // 停止の待ちはロックの外。

    // 2. 開始（完了が届くまでの再実行で二重に起こさない）。
    if let Some(generation) = take_start(state)
        && lock(active).is_none()
    {
        // 選んだフォルダがあればその実パス（id 不一致は失敗）、無ければ作業フォルダ。
        let resolve = || match &state.picked {
            Some(p) => match lock(picked).as_ref() {
                Some((id, path)) if *id == p.id => Ok(path.clone()),
                _ => Err(FileWatchError::Internal),
            },
            None => resolve_dir(),
        };
        let label = state.picked.as_ref().map(|p| p.label.clone());
        let result = do_start(sender, active, fw, &resolve, generation).map(|mut info| {
            if let Some(l) = label {
                info.folder = l; // 選んだフォルダはフルパスを出さない。
            }
            info
        });
        let _ = sender.send(Box::new(move |s: &mut FileWatchShowState| {
            finish_start(s, generation, result)
        }));
    }

    // 3. 操作。変化そのものは合図 → 再走査の経路で記録に出る。
    if let Some(op) = take_op(state) {
        let dir = lock(active).as_ref().map(|w| w.dir.clone());
        let result = match dir {
            Some(d) => do_op(&d, op.kind).map_err(|e| to_failure(e, OP_FAILED)),
            None => Err(WatchFailure::Failed(OP_FAILED.to_string())),
        };
        let _ = sender.send(Box::new(move |s: &mut FileWatchShowState| {
            finish_op(s, op.generation, result)
        }));
    }

    // 4. 再走査。走査中に来た合図は `pending` が立ち直して次フレームを起こす。
    let mut failed = None;
    {
        let mut g = lock(active);
        if let Some(w) = g.as_mut()
            && w.pending.swap(false, Ordering::SeqCst)
        {
            match scan(&w.dir) {
                Ok(next) => {
                    let changes: Vec<_> = diff(&w.prev, &next)
                        .into_iter()
                        .map(|c| {
                            let name = fandhe_device::device_info::clean_text(&c.name)
                                .unwrap_or_else(|| "?".to_string());
                            (to_record_kind(c.kind), name)
                        })
                        .collect();
                    let (generation, count, truncated) =
                        (w.generation, next.files.len(), next.truncated);
                    w.prev = next;
                    let _ = sender.send(Box::new(move |s: &mut FileWatchShowState| {
                        apply_scan(s, generation, changes, count, truncated)
                    }));
                }
                // フォルダ消失・走査失敗は止まった監視として失敗にする。
                Err(_) => failed = g.take(),
            }
        }
    }
    if let Some(w) = failed {
        let generation = w.generation;
        drop(w);
        let _ = sender.send(Box::new(move |s: &mut FileWatchShowState| {
            mark_failed(s, generation)
        }));
    }
}

/// `registry.rs` の `effect` 区画から `file_watch_show` 画面用に配線される effect ドライバ。
pub fn file_watch_show_effect(state: &FileWatchShowState, sender: &Sender) {
    drive(
        state,
        sender,
        &ACTIVE,
        platform_file_watch().as_ref(),
        &work_dir,
        &PICKED,
        &pick_folder,
    );
}

/// フォルダ選択ダイアログを 1 回開く（「選んだフォルダ」用、Issue #37）。
///
/// 結果は 3 値: 選択 `Ok(Some(path))` / キャンセル `Ok(None)` / 失敗 `Err`。固定タイムアウトは掛けない。
/// macOS の `NSOpenPanel`（rfd）はメインスレッド必須のため、UI スレッドから同期で呼ぶ。Windows は
/// `fandhe-device` の PowerShell ダイアログ（`run_windows_dialog`）を使い、失敗をキャンセルへ畳まない。
/// macOS・Windows 以外は `Unsupported`。返したパスは本ドライバが保持し、画面状態へは渡さない（表示はフォルダ名のみ）。
fn pick_folder() -> Result<Option<std::path::PathBuf>, FileWatchError> {
    #[cfg(target_os = "macos")]
    {
        Ok(rfd::FileDialog::new().pick_folder())
    }
    #[cfg(target_os = "windows")]
    {
        use fandhe_device::file_picker::{run_windows_dialog, windows_folder_command};
        // OS の文言は持ち込まない。
        run_windows_dialog(windows_folder_command())
            .map(|o| o.map(std::path::PathBuf::from))
            .map_err(|_| FileWatchError::Internal)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Err(FileWatchError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    /// フォルダ選択は macOS・Windows 以外で `Unsupported`（成功にも別種の失敗にもしない）。#1194 で `fandhe-device` から移した。
    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn pick_folder_is_unsupported_off_desktop() {
        assert!(matches!(
            super::pick_folder(),
            Err(crate::error::FileWatchError::Unsupported)
        ));
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use super::*;
    use fandhe_core::screens::file_watch_show::{
        FAILED_PREFIX, MONITOR_STOPPED_ERROR, NO_TARGET_STATUS, PICK_UNSUPPORTED_STATUS,
        UNSUPPORTED_STATUS, WATCHING_STATUS, create, delete, pick_folder, start, stop, update,
    };
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    struct FakeGuard(Arc<AtomicUsize>);
    impl WatchGuard for FakeGuard {}
    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct Fake {
        fail: Option<FileWatchError>,
        cb: Mutex<Option<OnSignal>>,
        drops: Arc<AtomicUsize>,
        starts: AtomicUsize,
    }
    impl Fake {
        fn signal(&self, s: WatchSignal) {
            let cb = lock(&self.cb).clone().expect("start 済み");
            cb(s);
        }
    }
    impl FileWatch for Fake {
        fn start(
            &self,
            _dir: &std::path::Path,
            on_signal: OnSignal,
        ) -> Result<Box<dyn WatchGuard>, FileWatchError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            match &self.fail {
                Some(FileWatchError::Unsupported) => Err(FileWatchError::Unsupported),
                Some(_) => Err(FileWatchError::Internal),
                None => {
                    *lock(&self.cb) = Some(on_signal);
                    Ok(Box::new(FakeGuard(self.drops.clone())))
                }
            }
        }
    }

    struct Env {
        dir: PathBuf,
        active: Mutex<Option<ActiveWatch>>,
        fake: Fake,
        state: FileWatchShowState,
        sender: Sender,
        rx: mpsc::Receiver<fandhe_runtime::Completion<FileWatchShowState>>,
        picked: PickedSlot,
        /// 次の `pick` 呼び出しの結果（テストが差し替える）。
        pick_result: Mutex<Result<Option<PathBuf>, FileWatchError>>,
    }
    impl Env {
        fn new(tag: &str, fake: Fake) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "fandhe-fw-driver-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (tx, rx) = mpsc::channel();
            Self {
                dir,
                active: Mutex::new(None),
                fake,
                state: FileWatchShowState::default(),
                sender: CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
                rx,
                picked: Mutex::new(None),
                pick_result: Mutex::new(Ok(None)),
            }
        }
        fn tick(&mut self) {
            let dir = self.dir.clone();
            let pr = &self.pick_result;
            drive(
                &self.state,
                &self.sender,
                &self.active,
                &self.fake,
                &|| Ok(dir.clone()),
                &self.picked,
                &|| match &*lock(pr) {
                    Ok(o) => Ok(o.clone()),
                    Err(FileWatchError::Unsupported) => Err(FileWatchError::Unsupported),
                    Err(_) => Err(FileWatchError::Internal),
                },
            );
            while let Ok(c) = self.rx.try_recv() {
                c(&mut self.state);
            }
        }
        fn watching(tag: &str) -> Self {
            let mut e = Self::new(tag, Fake::default());
            start(&mut e.state);
            e.tick();
            assert_eq!(e.state.phase, WatchPhase::Watching);
            e
        }
        fn drops(&self) -> usize {
            self.fake.drops.load(Ordering::SeqCst)
        }
    }
    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn start_success_reports_count() {
        let mut e = Env::new("start", Fake::default());
        std::fs::write(e.dir.join("a.txt"), "x").unwrap();
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, WatchPhase::Watching);
        assert_eq!(e.state.file_count, 1);
        assert_eq!(e.state.status, WATCHING_STATUS);
        // 完了が届く前の再実行で二重に開始しない。
        e.tick();
        assert_eq!(e.fake.starts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn signal_triggers_rescan_and_record() {
        let mut e = Env::watching("rescan");
        std::fs::write(e.dir.join("new.txt"), "x").unwrap();
        e.fake.signal(WatchSignal::Changed);
        e.tick();
        assert_eq!(e.state.records.len(), 1);
        assert_eq!(e.state.records[0].name, "new.txt");
        assert_eq!(e.state.records[0].kind, RecordKind::Created);
        assert_eq!(e.state.file_count, 1);
    }

    #[test]
    fn many_signals_coalesce_into_one_wake() {
        let e = Env::watching("coalesce");
        for _ in 0..100 {
            e.fake.signal(WatchSignal::Changed);
        }
        assert_eq!(e.rx.try_iter().count(), 1);
    }

    #[test]
    fn signal_during_idle_scan_is_not_lost() {
        let mut e = Env::watching("again");
        e.fake.signal(WatchSignal::Changed);
        e.tick();
        // 走査の後に届いた合図は次のフレームで再び走査を起こす。
        std::fs::write(e.dir.join("late.txt"), "x").unwrap();
        e.fake.signal(WatchSignal::Changed);
        e.tick();
        assert_eq!(e.state.records.len(), 1);
    }

    #[test]
    fn stop_drops_guard_and_is_not_failure() {
        let mut e = Env::watching("stop");
        stop(&mut e.state);
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(lock(&e.active).is_none());
        assert!(e.state.error.is_empty());
        // 停止後の合図は反映されない。
        e.fake.signal(WatchSignal::Failed);
        e.tick();
        assert!(e.state.error.is_empty());
    }

    #[test]
    fn failed_signal_marks_failed_and_releases() {
        let mut e = Env::watching("failed");
        e.fake.signal(WatchSignal::Failed);
        e.tick();
        assert_eq!(e.state.error, MONITOR_STOPPED_ERROR);
        e.tick();
        assert_eq!(e.drops(), 1);
    }

    #[test]
    fn idle_state_with_active_watch_is_stopped() {
        // Activity 再生成で state だけが初期化された想定。
        let mut e = Env::watching("recreate");
        e.state = FileWatchShowState::default();
        e.tick();
        assert_eq!(e.drops(), 1);
        assert!(lock(&e.active).is_none());
    }

    #[test]
    fn start_failure_leaves_nothing_and_is_not_success() {
        let mut e = Env::new(
            "startfail",
            Fake {
                fail: Some(FileWatchError::Internal),
                ..Fake::default()
            },
        );
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, WatchPhase::Idle);
        assert!(e.state.error.starts_with(FAILED_PREFIX));
        assert!(lock(&e.active).is_none());
    }

    #[test]
    fn unsupported_start_shows_unsupported() {
        let mut e = Env::new(
            "unsup",
            Fake {
                fail: Some(FileWatchError::Unsupported),
                ..Fake::default()
            },
        );
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.error, UNSUPPORTED_STATUS);
        assert_eq!(e.state.phase, WatchPhase::Idle);
    }

    #[test]
    fn baseline_scan_failure_releases_guard() {
        let mut e = Env::new("scanfail", Fake::default());
        start(&mut e.state);
        let gone = e.dir.join("missing");
        drive(
            &e.state,
            &e.sender,
            &e.active,
            &e.fake,
            &|| Ok(gone.clone()),
            &e.picked,
            &|| Ok(None),
        );
        while let Ok(c) = e.rx.try_recv() {
            c(&mut e.state);
        }
        assert_eq!(e.drops(), 1);
        assert!(lock(&e.active).is_none());
        assert!(e.state.error.starts_with(FAILED_PREFIX));
    }

    #[test]
    fn rescan_failure_stops_with_failure() {
        let mut e = Env::watching("rescanfail");
        std::fs::remove_dir_all(&e.dir).unwrap();
        e.fake.signal(WatchSignal::Changed);
        e.tick();
        assert_eq!(e.state.error, MONITOR_STOPPED_ERROR);
        assert_eq!(e.drops(), 1);
        std::fs::create_dir_all(&e.dir).unwrap();
    }

    #[test]
    fn operations_change_folder_and_report_missing_target() {
        let mut e = Env::watching("ops");
        delete(&mut e.state);
        e.tick();
        assert_eq!(e.state.status, NO_TARGET_STATUS);
        create(&mut e.state);
        e.tick();
        assert!(e.dir.join("sample-1.txt").exists());
        e.fake.signal(WatchSignal::Changed);
        update(&mut e.state);
        e.tick();
        assert!(e.state.records.iter().any(|r| r.name == "sample-1.txt"));
    }

    fn pick_dir(e: &Env, name: &str) -> PathBuf {
        let d = e.dir.join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn reentrant_drive_opens_pick_dialog_once() {
        let mut e = Env::new("pickreenter", Fake::default());
        let d = pick_dir(&e, "chosen");
        pick_folder(&mut e.state);
        let calls = std::cell::Cell::new(0);
        let pick = || {
            calls.set(calls.get() + 1);
            // NSOpenPanel の入れ子 run loop による drive 再入を模す。
            drive(
                &e.state,
                &e.sender,
                &e.active,
                &e.fake,
                &|| Ok(e.dir.clone()),
                &e.picked,
                &|| panic!("再入でダイアログを開いてはならない"),
            );
            Ok(Some(d.clone()))
        };
        drive(
            &e.state,
            &e.sender,
            &e.active,
            &e.fake,
            &|| Ok(e.dir.clone()),
            &e.picked,
            &pick,
        );
        assert_eq!(calls.get(), 1);
        while let Ok(c) = e.rx.try_recv() {
            c(&mut e.state);
        }
        assert_eq!(e.state.picked.as_ref().unwrap().label, "chosen");
    }

    #[test]
    fn picked_folder_is_watched_instead_of_work_dir() {
        let mut e = Env::new("picked", Fake::default());
        let d = pick_dir(&e, "chosen");
        std::fs::write(d.join("a.txt"), "x").unwrap();
        *lock(&e.pick_result) = Ok(Some(d.clone()));
        pick_folder(&mut e.state);
        e.tick();
        assert_eq!(e.state.picked.as_ref().unwrap().label, "chosen");
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, WatchPhase::Watching);
        assert_eq!(e.state.file_count, 1);
        assert_eq!(e.state.folder, "chosen", "フルパスを出さない");
        std::fs::write(d.join("b.txt"), "x").unwrap();
        e.fake.signal(WatchSignal::Changed);
        e.tick();
        assert_eq!(e.state.records[0].name, "b.txt");
        // 選んだフォルダでは操作要求が立たない。
        create(&mut e.state);
        e.tick();
        assert!(!d.join("sample-1.txt").exists());
    }

    #[test]
    fn cancelled_pick_keeps_work_dir() {
        let mut e = Env::new("pickcancel", Fake::default());
        pick_folder(&mut e.state);
        e.tick();
        assert!(e.state.picked.is_none() && e.state.pick.is_none());
        assert!(e.state.error.is_empty());
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, WatchPhase::Watching);
    }

    #[test]
    fn unsupported_pick_shows_message_and_failure_is_not_success() {
        let mut e = Env::new("pickunsup", Fake::default());
        *lock(&e.pick_result) = Err(FileWatchError::Unsupported);
        pick_folder(&mut e.state);
        e.tick();
        assert_eq!(e.state.error, PICK_UNSUPPORTED_STATUS);
        *lock(&e.pick_result) = Ok(Some(e.dir.join("missing")));
        pick_folder(&mut e.state);
        e.tick();
        assert!(e.state.error.starts_with(FAILED_PREFIX));
        assert!(e.state.picked.is_none());
    }

    #[test]
    fn deleted_picked_folder_fails_start_and_releases_guard() {
        let mut e = Env::new("pickgone", Fake::default());
        let d = pick_dir(&e, "gone");
        *lock(&e.pick_result) = Ok(Some(d.clone()));
        pick_folder(&mut e.state);
        e.tick();
        std::fs::remove_dir_all(&d).unwrap();
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, WatchPhase::Idle);
        assert!(e.state.error.starts_with(FAILED_PREFIX));
        assert!(lock(&e.active).is_none());
        assert_eq!(e.drops(), e.fake.starts.load(Ordering::SeqCst));
    }

    #[test]
    fn picked_id_mismatch_fails_start() {
        let mut e = Env::new("pickid", Fake::default());
        e.state.picked = Some(PickedFolder {
            id: u64::MAX,
            label: "x".into(),
        });
        start(&mut e.state);
        e.tick();
        assert_eq!(e.state.phase, WatchPhase::Idle);
        assert!(e.state.error.starts_with(FAILED_PREFIX));
        assert_eq!(e.fake.starts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn registry_drops_late_calls() {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let id = register(Arc::new(move |_| {
            h.fetch_add(1, Ordering::SeqCst);
        }));
        fire(id, WatchSignal::Changed);
        unregister(id);
        fire(id, WatchSignal::Changed);
        fire(u64::MAX, WatchSignal::Failed);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unknown_code_is_failed() {
        assert_eq!(signal_from_code(0), WatchSignal::Changed);
        assert_eq!(signal_from_code(1), WatchSignal::Failed);
        assert_eq!(signal_from_code(-7), WatchSignal::Failed);
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    #[test]
    fn dispatch_without_implementation_is_unsupported() {
        let r = platform_file_watch().start(std::path::Path::new("."), Arc::new(|_| {}));
        assert!(matches!(r, Err(FileWatchError::Unsupported)));
    }
}

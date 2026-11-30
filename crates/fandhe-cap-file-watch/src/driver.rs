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
//! `UnsupportedFileWatch` 固定で、ダミーの成功実装へは倒さない。Web は下の「Web（wasm32）」。
//! OS のコールバックは [`register`] で得た `id` を持ち、[`fire`] を呼ぶ。macOS / iOS は
//! `extern "C"` の受け口 `fandhe_rust_file_watch_fire` を使う。
//!
//! # 方式と並行性
//!
//! 合図（`Changed`）は `pending` フラグに畳み、wake 用の空の完了を 1 件だけ送る（100 回届いても
//! 完了は 1 件）。記録は UI スレッドのこの effect が [`scan`] と [`diff`] で作る。開始・停止・
//! 操作・再走査は全てこの 1 本の effect に集約し（契約表 11）、OS コールバックが触るのは
//! `pending` と完了の送信だけ。共通コアは `fandhe-device` の型を持てず effect は `&S` しか受け取れない
//! ため、基準の走査結果は `ACTIVE` に置く。停止は guard の drop で、ロックの外で行う。
//!
//! # 選んだフォルダ（Issue #37）
//!
//! 「フォルダを選ぶ」は `take_pick` で観測し、UI スレッドから `fandhe_device::file_picker::pick_folder`
//! を同期で呼ぶ（file_pick と同じ。ダイアログを閉じるまでブロックする）。選んだパスは `PICKED` に
//! `id` つきで置き、コアの状態には表示名と `id` だけを渡す。開始時は `state.picked.id` が `PICKED` と
//! 一致するときだけそのパスを監視し、不一致なら開始失敗にする（作業フォルダへ黙って倒さない）。
//! 選んだフォルダでは `create_dir_all` も確認用の操作もしない（コア側が操作要求を立てない）。
//!
//! エラー文言・ログにパス・ファイル名・OS のメッセージを出さない（security.md A09）。
//!
//! # Web（wasm32）
//!
//! #1514 で `fandhe-web-dom` から本 crate の `web.rs` へ移した。[`platform_file_watch`] の wasm32 分岐が Web の実装（`FileSystemObserver` + OPFS）を返し、
//! 公開入口の `begin_file_watch_scan` / `poll_file_watch_scan` / `discard_file_watch_scan` と、DOM 出力の画面用の同名の wasm32 版
//! `file_watch_show_effect`（`fandhe_platform_web::Applier` を受け取る）が `web.rs` を使う。公開入口と画面は observer と記録を
//! 共有しない。ネイティブ版の effect は `std::fs` の走査とフォルダ選択を使うため wasm32 では外す（`contract` の「Web（wasm32）」）。

use std::collections::HashMap;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedFileWatch;
use crate::contract::{ChangeKind, FileWatch, FolderScan, OnSignal, WatchSignal, diff};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{WatchGuard, create_sample, delete_sample, scan, update_sample};
use crate::error::FileWatchError;
use fandhe_core::screens::file_watch_show::RecordKind;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::file_watch_show::{
    FileWatchShowState, OpKind, PickedFolder, StartInfo, WatchFailure, WatchPhase, apply_scan,
    finish_op, finish_pick, finish_start, mark_failed, take_op, take_pick, take_start,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;
#[cfg(target_arch = "wasm32")]
use fandhe_runtime::request_slot::RequestSlot;

/// 画面へ出す固定の失敗文言（OS の生コード・名前は出さない）。
const START_FAILED: &str = "監視の開始";
const OP_FAILED: &str = "ファイルの操作";
#[cfg(not(target_arch = "wasm32"))]
const PICK_FAILED: &str = "フォルダの選択";

/// 作業フォルダの名前（デスクトップは `~/.fandhe/file-watch`、Web は OPFS 直下の `file-watch`）。
const WORK_DIR_NAME: &str = "file-watch";

/// 現在のプラットフォームに応じた `FileWatch` 実装を返す（状態を持たないため呼び出しごとに構築）。
/// Web（wasm32）は Web の実装を返す（走査は begin / poll。`contract` の「Web（wasm32）」）。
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
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebFileWatch)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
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
    not(any(
        target_os = "macos",
        target_os = "ios",
        all(test, not(target_arch = "wasm32"))
    )),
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
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
static ACTIVE: Mutex<Option<ActiveWatch>> = Mutex::new(None);

/// 利用者が選んだフォルダ `(id, 実パス)`。パスはコアの状態へ渡さない。
#[cfg(not(target_arch = "wasm32"))]
type PickedSlot = Mutex<Option<(u64, PathBuf)>>;
#[cfg(not(target_arch = "wasm32"))]
static PICKED: PickedSlot = Mutex::new(None);
#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// `do_pick` 実行中の世代（再入ガード。drive は UI スレッドからのみ呼ばれる）。
    static PICK_IN_FLIGHT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
#[cfg(not(target_arch = "wasm32"))]
static NEXT_PICK_ID: AtomicU64 = AtomicU64::new(1);

/// 選択要求を処理して `finish_pick` を送る。`canonicalize` で実在を確かめてから保持する。
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
fn to_failure(e: FileWatchError, message: &str) -> WatchFailure {
    match e {
        FileWatchError::Unsupported => WatchFailure::Unsupported,
        _ => WatchFailure::Failed(message.to_string()),
    }
}

/// 前回と今回の走査の差分を画面の記録へ写す。表示名は整形し、空になれば `?`（ネイティブと Web の画面で共用）。
fn records_from(prev: &FolderScan, next: &FolderScan) -> Vec<(RecordKind, String)> {
    diff(prev, next)
        .into_iter()
        .map(|c| {
            let kind = match c.kind {
                ChangeKind::Created => RecordKind::Created,
                ChangeKind::Modified => RecordKind::Modified,
                ChangeKind::Deleted => RecordKind::Deleted,
            };
            let name =
                fandhe_device::device_info::clean_text(&c.name).unwrap_or_else(|| "?".to_string());
            (kind, name)
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
type Sender = CompletionSender<FileWatchShowState>;

/// 開始を処理する。失敗した経路では guard（登録解除 + 停止）を drop してから失敗を返す。
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
fn do_op(dir: &Path, kind: OpKind) -> Result<bool, FileWatchError> {
    match kind {
        OpKind::Create => create_sample(dir).map(|_| true),
        OpKind::Update => update_sample(dir),
        OpKind::Delete => delete_sample(dir),
    }
}

/// 毎フレーム 1 回、UI スレッドで同期に処理する（テストから任意の実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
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
                    let changes = records_from(&w.prev, &next);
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
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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

/// DOM 出力の画面の `p`（状態・失敗・記録の行）に出す文（#844）。記録は `ul > li > p` の 1 行 1 件で、新しい順。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::file_watch_show::FileWatchShowState) -> Vec<String> {
    use fandhe_core::Node;
    use fandhe_core::screens::file_watch_show::{error_text, record_row, status_text};
    let rows = (0..s.records.len()).map(|i| match record_row(s, i) {
        Node::Text(t) => t,
        _ => String::new(),
    });
    [status_text(s), error_text(s)]
        .into_iter()
        .chain(rows)
        .collect()
}

// ---- Web の DOM 出力の画面（wasm32）---------------------------------------------------------

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面。マウントごとに observer を 1 つ持ち、OPFS 直下の
/// `file-watch` フォルダを見張る（移す前の `fandhe-web-dom::file_watch` と同じ挙動）。
///
/// 合図ごとに作業フォルダ直下を再走査し、前回との差分を記録にする。合図が走査中に届いたら `dirty` を立て、
/// 走査が終わったらもう 1 周する（捨てない）。利用者の停止・破棄は正常（observer を drop して `disconnect`）、
/// `errored`・走査失敗は `mark_failed`、非対応は `Unsupported`、OPFS を開けない・`observe` の失敗は開始の失敗。
///
/// 守る: 嘘の成功の禁止（`truncated` の表示を含む）、1 マウント内の「合図 → 再走査 → 差分」の順序と世代照合
/// （await 再開後は生存と世代を再確認）、停止・破棄・開始失敗で observer を解放、`sample-N.txt` 以外を作らない・消さない。
/// 守らない: Chromium デスクトップ以外（非対応と表示）、複数タブ・複数マウントが同じ OPFS フォルダを書く場合の
/// 表示の食い違い（書き込み操作自体は Web Locks で排他し、追記は失わない。Web Locks が無ければ操作は失敗）、
/// 走査と走査の間の「作成して即削除」、名前変更の区別（削除 + 作成で出す）、合図から反映までのタスク順による遅れ、64 件超、
/// `mount` が `Screen<S>` を作り直さないためのトグルボタンのラベル固定（`demo.rs` に停止ボタンを足して回避）。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    use fandhe_core::screens::file_watch_show::{
        FileWatchShowState, OpKind, OpRequest, StartInfo, WEB_FOLDER_LABEL, WatchFailure,
        WatchPhase, apply_scan, finish_op, finish_pick, finish_start, mark_failed, take_op,
        take_pick, take_start,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use js_sys::Function;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::spawn_local;

    use super::{OP_FAILED, START_FAILED, WORK_DIR_NAME, paragraphs, records_from};
    use crate::contract::{FolderScan, WatchSignal};
    use crate::web::{self, Observer, SampleOp};

    type State = FileWatchShowState;

    /// マウントごとの監視 1 件。drop で observer を `disconnect` する。
    struct Watch {
        generation: u64,
        _observer: Observer,
        dir: JsValue,
        /// 基準の走査が済むまで `None`（その間の合図は `dirty` に溜める）。
        prev: Option<FolderScan>,
        scanning: bool,
        dirty: bool,
    }

    thread_local! {
        /// 発送済みの開始世代（同じ世代を二重に始めない）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
        /// 発送済みの操作世代。
        static OP_DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
        static WATCHES: RefCell<HashMap<u64, Watch>> = RefCell::new(HashMap::new());
        /// effect が最後に見た状態（開始世代, Idle 以外か）。登録直前に「今も現在の開始か」を照合する。
        static START_STATE: RefCell<HashMap<u64, (u64, bool)>> = RefCell::new(HashMap::new());
        /// 実行中のファイル操作があるマウント。停止・再開始をまたいでも操作を直列化する。
        static OP_BUSY: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
        /// 実行中の操作の後ろで待つ未開始の操作（最新 1 件。停止で取り消す）。
        static OP_PENDING: RefCell<HashMap<u64, OpRequest>> = RefCell::new(HashMap::new());
    }

    /// この開始要求がまだ現在（停止・差し替えされていない）か。
    fn start_current(mount: u64, generation: u64) -> bool {
        START_STATE.with(|s| s.borrow().get(&mount) == Some(&(generation, true)))
    }

    fn with_watch<R>(mount: u64, generation: u64, f: impl FnOnce(&mut Watch) -> R) -> Option<R> {
        WATCHES.with(|w| {
            w.borrow_mut()
                .get_mut(&mount)
                .filter(|x| x.generation == generation)
                .map(f)
        })
    }

    fn still_mine(mount: u64, generation: u64) -> bool {
        is_live(mount) && with_watch(mount, generation, |_| ()).is_some()
    }

    /// `generation` の監視を外して解放する（世代が違えば触らない）。借用を外してから drop する。
    fn take_watch(mount: u64, generation: u64) {
        let taken = WATCHES.with(|w| {
            let mut w = w.borrow_mut();
            match w.get(&mount) {
                Some(x) if x.generation == generation => w.remove(&mount),
                _ => None,
            }
        });
        drop(taken);
    }

    /// マウントの破棄（`fandhe_platform_web::on_mount_release`）。そのマウントの記録と observer を解放する。
    fn release_mount(mount: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount));
        OP_DISPATCHED.with(|d| d.borrow_mut().remove(&mount));
        START_STATE.with(|d| d.borrow_mut().remove(&mount));
        OP_PENDING.with(|d| d.borrow_mut().remove(&mount));
        let w = WATCHES.with(|w| w.borrow_mut().remove(&mount));
        drop(w);
    }

    /// 合図ごとの再走査。走査中の合図は `dirty` で受け、終わったらもう 1 周する。
    fn kick_scan(applier: Applier<State>, mount: u64, generation: u64) {
        let start = with_watch(mount, generation, |w| {
            if w.prev.is_none() || w.scanning {
                w.dirty = true;
                false
            } else {
                w.scanning = true;
                true
            }
        })
        .unwrap_or(false);
        if start {
            spawn_local(scan_loop(applier, mount, generation));
        }
    }

    async fn scan_loop(applier: Applier<State>, mount: u64, generation: u64) {
        loop {
            let Some(dir) = with_watch(mount, generation, |w| {
                w.dirty = false;
                w.dir.clone()
            }) else {
                return;
            };
            let listed = web::list_raw(&dir).await;
            // await 再開後の再確認（契約表 2）。破棄・差し替え済みなら捨てる。
            if !still_mine(mount, generation) {
                return;
            }
            let Ok(raw) = listed else {
                with_watch(mount, generation, |w| w.scanning = false);
                applier.apply(move |s| mark_failed(s, generation));
                return;
            };
            let next = web::scan_from_listing(raw);
            let Some((changes, count, truncated, again)) = with_watch(mount, generation, |w| {
                let changes = w
                    .prev
                    .as_ref()
                    .map(|p| records_from(p, &next))
                    .unwrap_or_default();
                let (count, truncated) = (next.files.len(), next.truncated);
                w.prev = Some(next);
                let again = w.dirty;
                if !again {
                    w.scanning = false;
                }
                (changes, count, truncated, again)
            }) else {
                return;
            };
            // 記録の反映は全再構築せず、一覧の行と文だけを書き換える（#844。6 つのボタンの click を落とさない）。
            // 反映はフェーズを変えずボタンの並びも同じで、effect に観測させる要求も生まない。
            applier.apply_in_place(
                move |s| apply_scan(s, generation, changes, count, truncated),
                patch_records,
            );
            if !again {
                return;
            }
        }
    }

    /// 記録の一覧（root で唯一の `ul`）の `li > p` を記録の件数に合わせ、`p` の文を書き換える（#844）。
    /// 増えた行は一覧の先頭へ足し、上限で溢れた行は末尾から外す（`apply_scan` の `push_front`・`pop_back` と同じ向き）。
    fn patch_records(root: &web_sys::Element, s: &State) -> bool {
        let (Ok(Some(ul)), Some(doc)) = (
            root.query_selector("ul"),
            web_sys::window().and_then(|w| w.document()),
        ) else {
            return false;
        };
        let want = s.records.len();
        for _ in (ul.child_element_count() as usize)..want {
            let (Ok(li), Ok(p)) = (doc.create_element("li"), doc.create_element("p")) else {
                return false;
            };
            if li.append_child(&p).is_err() || ul.prepend_with_node_1(&li).is_err() {
                return false;
            }
        }
        while ul.child_element_count() as usize > want {
            match ul.last_element_child() {
                Some(li) => li.remove(),
                None => return false,
            }
        }
        fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
    }

    enum StartError {
        /// 世代・生存が変わった。後始末は照合側が済ませている。
        Stale,
        Failed,
    }

    async fn open_and_observe(
        applier: &Applier<State>,
        mount: u64,
        generation: u64,
        ctor: Function,
        storage: JsValue,
    ) -> Result<StartInfo, StartError> {
        let fail = |()| StartError::Failed;
        let dir = web::open_dir(&storage, &[WORK_DIR_NAME.to_string()], true)
            .await
            .map_err(fail)?;
        // 停止・差し替え済みの開始は登録しない（古い開始が新しい Watch を置換するのを防ぐ）。
        if !is_live(mount) || !start_current(mount, generation) {
            return Err(StartError::Stale);
        }
        let cb_applier = applier.clone();
        let observer = Observer::new(
            &ctor,
            Rc::new(move |signal| {
                let applier = cb_applier.clone();
                match signal {
                    WatchSignal::Failed => applier.apply(move |s| mark_failed(s, generation)),
                    WatchSignal::Changed => kick_scan(applier, mount, generation),
                }
            }),
        )
        .map_err(fail)?;
        let handle = observer.handle();
        // observe の前に登録する（登録から保存までの合図を落とさない。契約表 1）。
        let replaced = WATCHES.with(|w| {
            w.borrow_mut().insert(
                mount,
                Watch {
                    generation,
                    _observer: observer,
                    dir: dir.clone(),
                    prev: None,
                    scanning: false,
                    dirty: false,
                },
            )
        });
        // 念のため、既存の Watch を置換したときは借用の外で drop する（disconnect）。
        drop(replaced);
        // 以降の失敗・中断は、登録済みの Watch を呼び出し側が外して解放する。
        web::observe(&handle, &dir).await.map_err(fail)?;
        if !still_mine(mount, generation) || !start_current(mount, generation) {
            return Err(StartError::Stale);
        }
        let raw = web::list_raw(&dir).await.map_err(fail)?;
        if !still_mine(mount, generation) {
            return Err(StartError::Stale);
        }
        let scan = web::scan_from_listing(raw);
        let info = StartInfo {
            folder: WEB_FOLDER_LABEL.to_string(),
            count: scan.files.len(),
            truncated: scan.truncated,
        };
        let dirty = with_watch(mount, generation, |w| {
            w.prev = Some(scan);
            w.dirty
        })
        .ok_or(StartError::Stale)?;
        if dirty {
            // 準備中に届いた合図は、開始完了の反映後に再走査する。
            let a = applier.clone();
            spawn_local(async move { kick_scan(a, mount, generation) });
        }
        Ok(info)
    }

    async fn start_watch(
        applier: Applier<State>,
        mount: u64,
        generation: u64,
        ctor: Function,
        storage: JsValue,
    ) {
        let result = match open_and_observe(&applier, mount, generation, ctor, storage).await {
            Ok(info) => Ok(info),
            Err(StartError::Stale) => return,
            Err(StartError::Failed) => {
                // 確保済みのオブザーバーを外す（契約表 9）。
                take_watch(mount, generation);
                Err(WatchFailure::Failed(START_FAILED.to_string()))
            }
        };
        applier.apply(move |s| finish_start(s, generation, result));
    }

    fn sample_op(kind: OpKind) -> SampleOp {
        match kind {
            OpKind::Create => SampleOp::Create,
            OpKind::Update => SampleOp::Update,
            OpKind::Delete => SampleOp::Delete,
        }
    }

    /// 画面の effect。照合 → 開始 → 操作の順に、要求を 1 回ずつ発送する。
    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("file-watch", release_mount);
        let mount = applier.mount_id();
        // 0. フォルダ選択（Issue #37）。Web は未対応と答えて「選択中」のまま残さない。
        //    世代照合は finish_pick が持つため、二重に送っても後続は捨てられる。
        //    `showDirectoryPicker` での実装は後続。
        if let Some(generation) = take_pick(state) {
            applier.apply(move |s| finish_pick(s, generation, Err(WatchFailure::Unsupported)));
        }
        START_STATE.with(|s| {
            s.borrow_mut().insert(
                mount,
                (state.watch_generation, state.phase != WatchPhase::Idle),
            )
        });

        // 1. 照合。停止・失敗・古い世代を 1 か所で吸収する。
        let stale = WATCHES.with(|w| {
            let mut w = w.borrow_mut();
            let drop_it = w.get(&mount).is_some_and(|x| {
                state.phase == WatchPhase::Idle || state.watch_generation != x.generation
            });
            if drop_it { w.remove(&mount) } else { None }
        });
        drop(stale);

        // 2. 開始。
        if let Some(generation) = take_start(state) {
            let fresh =
                DISPATCHED.with(|d| d.borrow_mut().insert(mount, generation) != Some(generation));
            if fresh {
                match web::detect() {
                    // 非対応は同期区間で確定する（effect 実行中の apply は退避される）。
                    None => applier.apply(move |s| {
                        finish_start(s, generation, Err(WatchFailure::Unsupported))
                    }),
                    Some((ctor, storage)) => spawn_local(start_watch(
                        applier.clone(),
                        mount,
                        generation,
                        ctor,
                        storage,
                    )),
                }
            }
        }

        // 3. 操作。変化そのものは合図 → 再走査の経路で記録に出る。
        let Some(op) = take_op(state) else {
            // 停止などで取り消された未開始の操作は捨てる。
            OP_PENDING.with(|p| p.borrow_mut().remove(&mount));
            return;
        };
        let fresh = OP_DISPATCHED
            .with(|d| d.borrow_mut().insert(mount, op.generation) != Some(op.generation));
        if !fresh {
            return;
        }
        if OP_BUSY.with(|b| b.borrow().contains(&mount)) {
            // 前の操作（停止前のものを含む）の完了を待つ。
            OP_PENDING.with(|p| p.borrow_mut().insert(mount, op));
            return;
        }
        OP_BUSY.with(|b| b.borrow_mut().insert(mount));
        let applier = applier.clone();
        spawn_local(async move {
            let mut op = op;
            loop {
                let dir = WATCHES.with(|w| w.borrow().get(&mount).map(|x| x.dir.clone()));
                let result = match dir {
                    Some(d) => web::run_op_locked(d, sample_op(op.kind)).await,
                    None => Err(()),
                }
                .map_err(|()| WatchFailure::Failed(OP_FAILED.to_string()));
                OP_BUSY.with(|b| b.borrow_mut().remove(&mount));
                let generation = op.generation;
                applier.apply(move |s| finish_op(s, generation, result));
                let Some(next) = OP_PENDING.with(|p| p.borrow_mut().remove(&mount)) else {
                    return;
                };
                if OP_BUSY.with(|b| !b.borrow_mut().insert(mount)) {
                    // apply 中の effect が別の操作を始めた。直列性を保つため待機へ戻す。
                    OP_PENDING.with(|p| p.borrow_mut().insert(mount, next));
                    return;
                }
                op = next;
            }
        });
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect（`demo.rs` が渡す）。
#[cfg(target_arch = "wasm32")]
pub fn file_watch_show_effect(
    state: &fandhe_core::screens::file_watch_show::FileWatchShowState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::file_watch_show::FileWatchShowState,
    >,
) {
    web_screen::effect(state, applier);
}

// ---- 公開入口の走査（Web）-------------------------------------------------------------------

/// 公開入口（Web）の走査の記録。画面とは共有しない（`contract` の「Web（wasm32）」）。
#[cfg(target_arch = "wasm32")]
mod public {
    use fandhe_runtime::request_slot::{PublicEntry, SlotOwner};

    use super::{FileWatchError, FolderScan, RequestSlot};

    pub(super) static SLOT: RequestSlot<Result<FolderScan, FileWatchError>> = RequestSlot::new();
    pub(super) static ENTRY: PublicEntry = PublicEntry::new();
    /// 画面は slot を共有しないため、持ち主の印は常に空（`PublicEntry::begin` の引数を埋めるだけ）。
    pub(super) static NO_SCREEN: SlotOwner = SlotOwner::new();
}

/// 画面の状態型に依存しない非同期の入口（Web だけ）。オリジンの専用領域（OPFS）の根からの相対パス `dir` の直下を走査する
/// 要求を始め、要求 id を返す。結果は [`poll_file_watch_scan`] で 1 度だけ取り、使わない要求は [`discard_file_watch_scan`] で捨てる。
///
/// `dir` が空・絶対パス・`.` / `..`・dot 始まり・UTF-8 でない成分を含む → `Internal`、secure context でない・
/// `FileSystemObserver` か `navigator.storage.getDirectory` が無い → `Unsupported`、公開入口の走査が途中・未取得 → `Internal`。
/// どれも結果は届かない。フォルダは作らず、無ければ結果として `Err(Internal)` が届く。[`crate::SCAN_DEADLINE`] を
/// 過ぎたら `Err(Internal)`。Web 以外は `Unsupported`（同期の [`crate::scan`] を使う）。
pub fn begin_file_watch_scan(dir: &Path) -> Result<u64, FileWatchError> {
    #[cfg(target_arch = "wasm32")]
    {
        let components = crate::web::dir_components(dir).ok_or(FileWatchError::Internal)?;
        let (_, storage) = crate::web::detect().ok_or(FileWatchError::Unsupported)?;
        // 一覧は中止できないため、discard・期限の後も一覧が終わるまで busy。
        if crate::web::scan_running() {
            return Err(FileWatchError::Internal);
        }
        let id = public::ENTRY
            .begin(&public::SLOT, &public::NO_SCREEN)
            .ok_or(FileWatchError::Internal)?;
        crate::web::start_scan(storage, components, move |r| {
            if public::ENTRY.owner().current() == id {
                public::SLOT.deliver(id, r);
            } else {
                // 捨てた要求。結果を記録に残さない。
                public::SLOT.clear_if_pending(id);
            }
            // `#[fandhe::main]` の画面が poll し直すよう、次の描画を起こす。
            fandhe_runtime::request_repaint();
        });
        Ok(id)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = dir;
        Err(FileWatchError::Unsupported)
    }
}

/// [`begin_file_watch_scan`] の結果を取り出す。届いていれば 1 度だけ `Some`、未着・他の id・取り出し済み・捨てた id・
/// Web 以外は `None`。
pub fn poll_file_watch_scan(request_id: u64) -> Option<Result<FolderScan, FileWatchError>> {
    #[cfg(target_arch = "wasm32")]
    {
        public::ENTRY.poll(&public::SLOT, request_id, || Err(FileWatchError::Internal))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_file_watch_scan`] の自分の要求を捨てる。自分の現在の要求のときだけ `true`（他の id・取り出し済み・0・Web 以外は
/// `false`）。一覧は中止できないため記録を捨てるだけで、一覧が終わるまで次の begin は busy。
pub fn discard_file_watch_scan(request_id: u64) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        public::ENTRY.discard(&public::SLOT, request_id)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    /// 記録の反映を一覧の行と `p` の書き換えだけで済ませても、全再構築と同じ表示になる（#844）。
    /// ボタンは反映の前後で同じ並びのまま残り、`p` は状態・失敗・新しい順の記録の順に並ぶ。
    #[test]
    fn records_patch_matches_full_render() {
        use super::paragraphs;
        use fandhe_core::render_headless;
        use fandhe_core::screens::file_watch_show::{
            FileWatchShowState, RecordKind, StartInfo, apply_scan, current_screen, finish_start,
            start,
        };
        let mut before = FileWatchShowState::default();
        start(&mut before);
        let info = StartInfo {
            folder: "f".into(),
            count: 0,
            truncated: false,
        };
        finish_start(&mut before, 1, Ok(info));
        let full = |s: &FileWatchShowState| render_headless(&current_screen(s), s);
        let buttons = |lines: Vec<String>| -> Vec<String> {
            lines.into_iter().filter(|l| l.starts_with('(')).collect()
        };
        let mut after = before.clone();
        apply_scan(
            &mut after,
            1,
            vec![(RecordKind::Created, "a".into())],
            1,
            false,
        );
        let changes = vec![
            (RecordKind::Modified, "a".into()),
            (RecordKind::Created, "b".into()),
        ];
        apply_scan(&mut after, 1, changes, 2, false);
        assert_eq!(after.records.len(), 3);
        assert_eq!(buttons(full(&after)), buttons(full(&before)));
        let texts: Vec<String> = full(&after)
            .into_iter()
            .skip(1)
            .filter(|l| !l.starts_with('('))
            .collect();
        assert_eq!(paragraphs(&after), texts);
        assert!(texts[2].contains(" b"), "{texts:?}");
    }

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

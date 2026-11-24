//! Phase 11 の拡充ループ（親 #131、Issue #670）型サンプル「シリアルポート」の effect ドライバ。
//! `fandhe_core::screens::serial_port_show`（端末依存ゼロ）の要求を観測し、結果を
//! `CompletionSender` 経由で返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//! 契約の SSOT は `crate::contract`（固定設定・3 秒の期限・`round_trip`）。
//!
//! # 専用ワーカー 1 本
//!
//! ポートの一覧も往復も、1 本の専用スレッド（`mpsc` キュー）へ順に流す（`device-bridge-contracts.md`
//! 11 節）。経路ごとに別のロックを足さない。往復の期限は**要求の受付時刻**（[`drive`] が要求を観測した
//! 時点）を起点に単調時計（`Instant`）で測るため、キューで待った時間も 3 秒に含まれる。
//! 完了は、ポートを閉じ終えてから送る（結果を届ける前に資源を確定させる、同 2・9 節）。古い世代の
//! 完了は画面側の `finish_*` が照合して捨てる。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_serial_port`] の cfg 分岐が最終形で、各 OS は `implementation()` を持つモジュールだけを
//! 埋める（macOS: `macos`（#670）、Windows: `windows`（#671 が埋める。現状は
//! `Unsupported` のスタブ））。それ以外（iOS・Android・Linux）は `UnsupportedSerialPorts` 固定で、
//! ダミーの成功実装へは倒さない。Web はブラウザのダイアログで選ぶ別経路（本 crate の `web.rs`）のため、
//! ネイティブに `WebPick` が来ても OS を呼ばず `Unsupported` で完了する。
//!
//! # Web（wasm32）
//!
//! [`begin_serial_port`] / [`poll_serial_port`] / [`discard_serial_port`] と、DOM 出力の画面用の同名の wasm32 版
//! `serial_port_show_effect`（`fandhe_platform_web::Applier` を受け取る）が同じ `bridge`（wasm32 にだけ置く `RequestSlot`。
//! ホストのテストでも slot の扱いを確かめるため `test` でもコンパイルする）を使う（`contract` の「Web（wasm32）」）。
//! Web Serial の呼び出しは本 crate の `web.rs`（#1511 で `fandhe-web-dom` から移した）。`Instant::now()` に届く専用ワーカーと
//! `drive_with` は `cfg(not(target_arch = "wasm32"))` で外し、wasm32 の期限は `performance.now()` で測る。
//!
//! # 終了
//!
//! [`shutdown`] を終了処理の登録表（`fandhe_runtime::teardown`）から呼ぶ。停止フラグを立て、進行中の往復が手を離すのを
//! [`SHUTDOWN_WAIT`] だけ待つ（`POLL_STEP` の 3 回分。往復は `POLL_STEP` ごとに停止を見る）。
//! 待ち切れなくてもプロセス終了で OS が fd を閉じる（守らない範囲、`crate::contract`）。
//! main thread でロックを握ったまま待たない。
//!
//! ポート名・送受信の中身・OS のエラー値はログにも失敗文言にも出さない（security.md A09）。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::contract::UnsupportedSerialPorts;
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::round_trip;
use crate::contract::{ReceivedLine, SerialPortFailure, SerialPorts};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::serial_port_show::finish_list;
use fandhe_core::screens::serial_port_show::{
    PortFailure, RequestKind, SerialPortShowState, finish_round_trip, mark_running, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 終了時に進行中の往復が手を離すのを待つ上限。`POLL_STEP`（100 ms）の 3 回分。
#[cfg(not(target_arch = "wasm32"))]
const SHUTDOWN_WAIT: Duration = Duration::from_millis(300);

/// 現在のプラットフォームに応じた `SerialPorts` 実装を返す（プロセスで 1 個）。
pub fn platform_serial_port() -> Arc<dyn SerialPorts> {
    register_teardown();
    static INSTANCE: OnceLock<Arc<dyn SerialPorts>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                crate::macos::implementation()
            }
            #[cfg(target_os = "windows")]
            {
                crate::windows::implementation()
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                Arc::new(UnsupportedSerialPorts)
            }
        })
        .clone()
}

/// `SerialPortFailure` を画面の失敗種別へ写す。`Internal` は固定文言へ畳み、OS 固有の値を
/// 画面へ漏らさない（security.md A09）。
fn to_failure(f: SerialPortFailure) -> PortFailure {
    match f {
        SerialPortFailure::Timeout => PortFailure::Timeout,
        SerialPortFailure::Busy => PortFailure::Busy,
        SerialPortFailure::Gone => PortFailure::Gone,
        SerialPortFailure::PermissionDenied => PortFailure::PermissionDenied,
        SerialPortFailure::Unsupported => PortFailure::Unsupported,
        SerialPortFailure::LineTooLong => PortFailure::LineTooLong,
        SerialPortFailure::Cancelled => PortFailure::Cancelled,
        SerialPortFailure::Internal => PortFailure::Failed(FAILED_TEXT.to_string()),
    }
}

/// 失敗時の固定文言（ネイティブ・Web で共通。移す前の `fandhe-web-dom` と同じ）。
const FAILED_TEXT: &str = "シリアルポートの操作";
/// 公開入口・別の画面の往復が処理中のときの Web の画面の案内（`Busy` は他のアプリが使用中の意味のため使わない）。
#[cfg(any(target_arch = "wasm32", test))]
const WEB_BUSY_TEXT: &str = "他のシリアルポートの操作が処理中です。完了後にもう一度お試しください";

/// Web（`web.rs`）の確定・開始の失敗を画面の結果へ写す（画面の型を参照するのは `driver` だけ、
/// `consumer-app-structure.md` §8.1）。ネイティブと同じ [`to_failure`] を通す。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_screen_outcome(
    result: Result<ReceivedLine, SerialPortFailure>,
) -> Result<Option<String>, PortFailure> {
    result.map(|line| line.text).map_err(to_failure)
}

/// ブラウザの Promise との橋渡し（pull 型、`RequestSlot` の facade。Web だけに置く）。
///
/// 画面 effect（`SCREEN`）と公開入口（[`begin_serial_port`]、`PUBLIC`）が持ち主の印で分けて共有し、同時に 1 往復だけにする
/// （同じポートを 2 つのセッションで開き合わない。`consumer-app-structure.md` §8.2）。画面 effect は slot を進行中の印にだけ使い、
/// 後片付けまで済んだら空けてから画面へ書き戻す。ホストのテストでも slot の扱いを確かめるため、`test` でもコンパイルする。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::{ReceivedLine, SerialPortFailure};
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// ブラウザの結果（後片付けの後）。公開入口 `poll_serial_port` がそのまま返す。
    pub(crate) type Outcome = Result<ReceivedLine, SerialPortFailure>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// DOM 出力の画面の effect が登録した要求の印。
    pub(crate) static SCREEN: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求（後片付けの途中を含む）と公開側の未取得の結果は置き換えない（`None` は busy）。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。進行中の要求と自分の未取得の結果があれば `Err(Internal)`（busy）。登録できたら `start` でブラウザへ
    /// 依頼し、依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), SerialPortFailure>,
    ) -> Result<u64, SerialPortFailure> {
        let request_id = PUBLIC
            .begin(&SLOT, &SCREEN)
            .ok_or(SerialPortFailure::Internal)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 公開入口の要求が後片付けまで済んだときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済み（印が外れた）なら
    /// 結果を置かずに slot を空ける（受信した行を保持しない）。単一スレッドの wasm32 で poll・discard と交互に走らない。
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// ワーカーへ流す仕事。完了の送り先を持つ。
enum Job {
    List {
        generation: u64,
        sender: CompletionSender<SerialPortShowState>,
    },
    RoundTrip {
        generation: u64,
        port: String,
        /// 期限の起点（要求の受付時刻）。
        accepted_at: Instant,
        sender: CompletionSender<SerialPortShowState>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
/// 専用ワーカー 1 本の入口。`stop` と `busy` はワーカーごとに持つ（終了処理が見る）。
struct Worker {
    tx: Sender<Job>,
    stop: Arc<AtomicBool>,
    busy: Arc<AtomicUsize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    /// スレッドを起こす。起こせなければ `None`（呼び出し側が即座に失敗で完了させる）。
    fn spawn(ports: Arc<dyn SerialPorts>) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let stop = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicUsize::new(0));
        let (thread_stop, thread_busy) = (stop.clone(), busy.clone());
        std::thread::Builder::new()
            .name("serial-port".to_string())
            .spawn(move || {
                // 仕事は届いた順に 1 件ずつ処理する（一覧と往復を並行させない）。
                while let Ok(job) = rx.recv() {
                    run_job(ports.as_ref(), job, &thread_stop);
                    thread_busy.fetch_sub(1, Ordering::SeqCst);
                }
            })
            .ok()?;
        Some(Self { tx, stop, busy })
    }

    /// 仕事を積む。ワーカーが落ちていれば `false`（積めなかった仕事は返さず捨てる。
    /// 呼び出し側が別途失敗で完了させる）。
    fn submit(&self, job: Job) -> bool {
        self.busy.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(job).is_err() {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// 停止を要求し、進行中の仕事が手を離すのを `wait` まで待つ。
    fn stop_and_wait(&self, wait: Duration) {
        self.stop.store(true, Ordering::SeqCst);
        let started = Instant::now();
        while self.busy.load(Ordering::SeqCst) > 0 && started.elapsed() < wait {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// 仕事 1 件を処理して完了を送る。往復はポートを閉じ終えてから結果を送る。
fn run_job(ports: &dyn SerialPorts, job: Job, stop: &AtomicBool) {
    match job {
        Job::List { generation, sender } => {
            let result = ports
                .list()
                .map(|entries| entries.into_iter().map(|e| e.name).collect::<Vec<_>>())
                .map_err(to_failure);
            // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
            let _ = sender.send(Box::new(move |s: &mut SerialPortShowState| {
                finish_list(s, generation, result);
            }));
        }
        Job::RoundTrip {
            generation,
            port,
            accepted_at,
            sender,
        } => {
            let result = round_trip(ports, &port, &|| accepted_at.elapsed(), stop)
                .map(|line| line.text)
                .map_err(to_failure);
            let _ = sender.send(Box::new(move |s: &mut SerialPortShowState| {
                finish_round_trip(s, generation, result);
            }));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn failed_list(
    generation: u64,
    failure: PortFailure,
) -> Box<dyn FnOnce(&mut SerialPortShowState) + Send> {
    Box::new(move |s| finish_list(s, generation, Err(failure)))
}

#[cfg(not(target_arch = "wasm32"))]
fn failed_round_trip(
    generation: u64,
    failure: PortFailure,
) -> Box<dyn FnOnce(&mut SerialPortShowState) + Send> {
    Box::new(move |s| finish_round_trip(s, generation, Err(failure)))
}

#[cfg(not(target_arch = "wasm32"))]
/// 要求 1 件を処理して完了を送る（テストから任意のワーカーを差し込めるよう切り出す）。
/// `worker` が `None`（スレッドを起こせなかった）ときは要求を残さず失敗で完了する。
fn drive_with(
    state: &SerialPortShowState,
    sender: &CompletionSender<SerialPortShowState>,
    worker: Option<&Worker>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    // 期限の起点。キューで待つ時間も含めて数える。
    let accepted_at = Instant::now();
    let generation = request.generation;

    // 次の再描画から `take_request` が `None` を返すようにし、二重にワーカーへ渡さない。
    let _ = sender.send(Box::new(mark_running));

    let internal = || PortFailure::Failed(FAILED_TEXT.to_string());
    let job = match request.kind {
        RequestKind::List => Job::List {
            generation,
            sender: sender.clone(),
        },
        RequestKind::RoundTrip { port } => Job::RoundTrip {
            generation,
            port,
            accepted_at,
            sender: sender.clone(),
        },
        RequestKind::WebPick => {
            // Web のダイアログ選択はネイティブに無い。OS を呼ばず非対応で完了する。
            let _ = sender.send(failed_round_trip(generation, PortFailure::Unsupported));
            return;
        }
    };
    let is_list = matches!(job, Job::List { .. });
    if !worker.is_some_and(|w| w.submit(job)) {
        let done = if is_list {
            failed_list(generation, internal())
        } else {
            failed_round_trip(generation, internal())
        };
        let _ = sender.send(done);
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `serial_port_show` 画面用に配線される effect ドライバ。
pub fn serial_port_show_effect(
    state: &SerialPortShowState,
    sender: &CompletionSender<SerialPortShowState>,
) {
    register_teardown();
    if take_request(state).is_none() {
        return;
    }
    drive_with(state, sender, global_worker());
}

#[cfg(not(target_arch = "wasm32"))]
/// プロセスで 1 本のワーカー（初回の要求で遅延起動する）。
static WORKER: OnceLock<Option<Worker>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn global_worker() -> Option<&'static Worker> {
    WORKER
        .get_or_init(|| Worker::spawn(platform_serial_port()))
        .as_ref()
}

/// アプリ終了時に往復を止める（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。一度も使われていなければ
/// ワーカーを起こさず何もしない。
/// wasm32 にワーカーは無く、何もしない（Web の往復は `pagehide` でも取り消さない。`contract` の「Web（wasm32）」）。
pub fn shutdown() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(Some(worker)) = WORKER.get() {
        worker.stop_and_wait(SHUTDOWN_WAIT);
    }
}

/// Web の公開入口。選択ダイアログ（`navigator.serial.requestPort({ filters: [] })`）を出し、要求 id を返す（`contract` の
/// 「Web（wasm32）」）。押下から続く同期区間で呼んでから戻る。選択の確定後に固定設定で 1 往復し、後片付けまで済ませた結果を
/// [`poll_serial_port`] で 1 度だけ受け取る。画面 effect と同じ slot を共有し、どちらかが進行中（後片付けの途中を含む）・
/// 公開側の結果が未取得なら `Err(Internal)`（busy）。非対応・secure context の外は `Err(Unsupported)`、要求の組み立ては
/// `Err(Internal)`、同期例外は `requestPort` の表で写した `Err`（どれも結果は届かない）。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_serial_port`] と [`round_trip`](crate::round_trip) を使う）。
pub fn begin_serial_port() -> Result<u64, SerialPortFailure> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(crate::web::begin_public)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(SerialPortFailure::Unsupported)
    }
}

/// [`begin_serial_port`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// 成功は後片付けまで成功した 1 行（空行を含む）。キャンセル（ダイアログを閉じた）は `Err(Cancelled)`、それ以外の失敗は
/// 種別ごとの `Err`。wasm32 以外は常に `None`。
pub fn poll_serial_port(request_id: u64) -> Option<Result<ReceivedLine, SerialPortFailure>> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || {
            Err(SerialPortFailure::Internal)
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_serial_port`] の要求を捨てる。捨てたら `true`。選択の確定前はダイアログを閉じられないため記録を捨てるだけで、
/// 確定してもポートを開かずに終える。往復中なら保留中の読み書きを解いて（reader の `cancel`・writer の `abort`）後片付けを
/// 通す。どちらも済むまで次の [`begin_serial_port`] は busy で、結果は id で照合して捨てる（取り消しの結果は届かない）。
/// wasm32 以外は常に `false`。
pub fn discard_serial_port(request_id: u64) -> bool {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        let discarded = bridge::PUBLIC.discard(&bridge::SLOT, request_id);
        if discarded {
            crate::web::abort(request_id);
        }
        discarded
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// マウントごとの発送済み世代で二重に発送しない（effect はマイクロタスクへ退避された書き戻しの後にも同じ世代を観測する）。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない。先行があれば「処理中」の失敗を表示する）、後片付けまで済んだら
/// slot と印を空けてから画面へ書き戻す。マウント破棄は往復を取り消し（`web.rs` の `release_mount`）、破棄済みマウントへの
/// 書き戻しは `Applier::apply` が捨てる。`finish_round_trip` は世代で古い結果を捨てる。
#[cfg(target_arch = "wasm32")]
pub fn serial_port_show_effect(
    state: &SerialPortShowState,
    applier: &fandhe_platform_web::Applier<SerialPortShowState>,
) {
    register_teardown();
    crate::web::register_release();
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    let mount_id = applier.mount_id();
    if !crate::web::mark_dispatched(mount_id, generation) {
        return;
    }
    applier.apply(mark_running);
    // Web は browser_picker でしかマウントしないので、WebPick 以外は防御の分岐（移す前と同じ）。
    if request.kind != RequestKind::WebPick {
        let is_list = matches!(request.kind, RequestKind::List);
        applier.apply(move |s| {
            if is_list {
                fandhe_core::screens::serial_port_show::finish_list(
                    s,
                    generation,
                    Err(PortFailure::Unsupported),
                );
            } else {
                finish_round_trip(s, generation, Err(PortFailure::Unsupported));
            }
        });
        return;
    }
    let Some(request_id) = bridge::begin_screen() else {
        let busy = Err(PortFailure::Failed(WEB_BUSY_TEXT.to_string()));
        applier.apply(move |s| finish_round_trip(s, generation, busy));
        return;
    };
    crate::web::track_mount(mount_id, request_id);
    let finish_with = move |applier: &fandhe_platform_web::Applier<SerialPortShowState>,
                            result: bridge::Outcome| {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN.release(request_id);
        let outcome = web_screen_outcome(result);
        applier.apply(move |s| finish_round_trip(s, generation, outcome));
    };
    let done = applier.clone();
    if let Err(e) = crate::web::start(
        request_id,
        move || fandhe_platform_web::is_live(mount_id),
        move |r| finish_with(&done, r),
    ) {
        finish_with(applier, Err(e));
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("serial-port").on_exit(crate::shutdown);
    fandhe_runtime::teardown::register(t);
}

// ホストの専用ワーカー（`drive_with`）と Web の slot を確かめる。wasm32 では `drive_with` が無いため外す。
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use crate::contract::{SerialLink, SerialPortEntry, UnsupportedSerialPorts as Unsupported};
    use fandhe_core::screens::serial_port_show::{
        BUSY_ERROR, Phase, TIMEOUT_ERROR, UNSUPPORTED_ERROR, reload, select, start_round_trip,
        start_web_pick,
    };
    use std::sync::Mutex;

    fn sender_with_channel() -> (
        CompletionSender<SerialPortShowState>,
        mpsc::Receiver<fandhe_runtime::Completion<SerialPortShowState>>,
    ) {
        let (tx, rx) = mpsc::channel();
        (
            fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    /// 台本どおりに返す偽のポート群。
    struct Fake {
        list: Result<Vec<String>, SerialPortFailure>,
        reply: Mutex<Option<Result<Vec<u8>, SerialPortFailure>>>,
        opens: AtomicUsize,
        lists: AtomicUsize,
        closes: Arc<AtomicUsize>,
    }

    impl Fake {
        fn new(
            list: Result<Vec<String>, SerialPortFailure>,
            reply: Option<Result<Vec<u8>, SerialPortFailure>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                list,
                reply: Mutex::new(reply),
                opens: AtomicUsize::new(0),
                lists: AtomicUsize::new(0),
                closes: Arc::new(AtomicUsize::new(0)),
            })
        }
    }

    struct FakeLink {
        reply: Option<Result<Vec<u8>, SerialPortFailure>>,
        closes: Arc<AtomicUsize>,
    }

    impl SerialLink for FakeLink {
        fn write_some(&mut self, buf: &[u8], _: Duration) -> Result<usize, SerialPortFailure> {
            Ok(buf.len())
        }
        fn read_some(&mut self, buf: &mut [u8], w: Duration) -> Result<usize, SerialPortFailure> {
            match self.reply.take() {
                Some(Ok(data)) => {
                    buf[..data.len()].copy_from_slice(&data);
                    Ok(data.len())
                }
                Some(Err(e)) => Err(e),
                None => {
                    // 返事が無い機器。実時間を少し進めて期限へ近づける。
                    std::thread::sleep(w.min(Duration::from_millis(50)));
                    Ok(0)
                }
            }
        }
        fn close(self: Box<Self>) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl SerialPorts for Fake {
        fn list(&self) -> Result<Vec<SerialPortEntry>, SerialPortFailure> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            self.list
                .clone()
                .map(|v| v.into_iter().map(|name| SerialPortEntry { name }).collect())
        }
        fn open(&self, _name: &str) -> Result<Box<dyn SerialLink>, SerialPortFailure> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeLink {
                reply: self.reply.lock().unwrap().take(),
                closes: self.closes.clone(),
            }))
        }
    }

    fn recv(
        rx: &mpsc::Receiver<fandhe_runtime::Completion<SerialPortShowState>>,
        state: &mut SerialPortShowState,
    ) {
        rx.recv_timeout(Duration::from_secs(10))
            .expect("完了が届く")(state);
    }

    /// 一覧要求を処理し、mark_running と結果を適用した状態を返す。
    fn listed(fake: Arc<dyn SerialPorts>) -> SerialPortShowState {
        let (sender, rx) = sender_with_channel();
        let worker = Worker::spawn(fake).unwrap();
        let mut state = SerialPortShowState::default();
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state);
        recv(&rx, &mut state);
        state
    }

    /// 一覧済みの状態から 1 番目を選んで往復し、結果まで適用した状態を返す。
    fn round_tripped(fake: Arc<Fake>) -> SerialPortShowState {
        let (sender, rx) = sender_with_channel();
        let worker = Worker::spawn(fake).unwrap();
        let mut state = SerialPortShowState::default();
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state);
        recv(&rx, &mut state);
        select(&mut state, 0);
        start_round_trip(&mut state);
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state);
        recv(&rx, &mut state);
        state
    }

    fn ports() -> Result<Vec<String>, SerialPortFailure> {
        Ok(vec!["/dev/cu.a".to_string()])
    }

    #[test]
    fn drive_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        let fake = Fake::new(ports(), None);
        let worker = Worker::spawn(fake.clone()).unwrap();
        let state = SerialPortShowState {
            phase: Phase::Idle,
            ..Default::default()
        };
        drive_with(&state, &sender, Some(&worker));
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        assert_eq!(fake.lists.load(Ordering::SeqCst), 0);
        assert_eq!(fake.opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn list_success_and_empty_are_success() {
        let s = listed(Fake::new(ports(), None));
        assert_eq!(s.ports, Some(vec!["/dev/cu.a".to_string()]));
        assert_eq!(s.error, "");
        let s = listed(Fake::new(Ok(vec![]), None));
        assert_eq!(s.ports, Some(vec![]));
        assert_eq!(s.error, "");
    }

    #[test]
    fn list_failures_map_to_errors_not_empty_success() {
        let s = listed(Fake::new(Err(SerialPortFailure::Unsupported), None));
        assert_eq!(s.error, UNSUPPORTED_ERROR);
        assert_eq!(s.ports, None);
        let s = listed(Arc::new(Unsupported));
        assert_eq!(s.error, UNSUPPORTED_ERROR);
        let s = listed(Fake::new(Err(SerialPortFailure::Internal), None));
        assert!(s.error.starts_with("失敗しました: "), "{}", s.error);
    }

    #[test]
    fn round_trip_success_shows_line_and_closes() {
        let fake = Fake::new(ports(), Some(Ok(b"pong\n".to_vec())));
        let s = round_tripped(fake.clone());
        assert_eq!(s.received.as_deref(), Some("pong"));
        assert_eq!(s.error, "");
        assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn round_trip_failures_map_per_kind() {
        let fake = Fake::new(ports(), Some(Err(SerialPortFailure::Busy)));
        let s = round_tripped(fake.clone());
        assert_eq!(s.error, BUSY_ERROR);
        assert_eq!(s.received, None);
        assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn round_trip_without_reply_times_out() {
        let fake = Fake::new(ports(), None);
        let started = Instant::now();
        let s = round_tripped(fake.clone());
        assert_eq!(s.error, TIMEOUT_ERROR);
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn second_drive_while_running_does_not_queue_again() {
        let (sender, rx) = sender_with_channel();
        let fake = Fake::new(ports(), None);
        let worker = Worker::spawn(fake.clone()).unwrap();
        let mut state = SerialPortShowState::default();
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state); // mark_running
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state); // finish_list
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(fake.lists.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stale_completion_does_not_overwrite_newer_request() {
        let (sender, rx) = sender_with_channel();
        let worker = Worker::spawn(Fake::new(ports(), None)).unwrap();
        let mut state = SerialPortShowState::default();
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state); // mark_running
        // 完了が届く前に世代が進んだ状況を再現する。
        state.phase = Phase::Idle;
        reload(&mut state);
        recv(&rx, &mut state); // 古い世代の finish_list
        assert_eq!(state.generation, 2);
        assert_eq!(state.ports, None);
        assert_eq!(state.phase, Phase::Requested);
    }

    #[test]
    fn web_pick_on_native_is_unsupported_without_touching_os() {
        let (sender, rx) = sender_with_channel();
        let fake = Fake::new(ports(), None);
        let worker = Worker::spawn(fake.clone()).unwrap();
        let mut state = SerialPortShowState::browser_picker();
        start_web_pick(&mut state);
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state);
        recv(&rx, &mut state);
        assert_eq!(state.error, UNSUPPORTED_ERROR);
        assert_eq!(state.received, None);
        assert_eq!(fake.opens.load(Ordering::SeqCst), 0);
        assert_eq!(fake.lists.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn missing_worker_fails_instead_of_leaving_request() {
        let (sender, rx) = sender_with_channel();
        let mut state = SerialPortShowState::default();
        drive_with(&state, &sender, None);
        recv(&rx, &mut state);
        recv(&rx, &mut state);
        assert_eq!(state.phase, Phase::Idle);
        assert!(state.error.starts_with("失敗しました: "));
    }

    #[test]
    fn stop_makes_in_flight_round_trip_end_quickly() {
        let (sender, rx) = sender_with_channel();
        let fake = Fake::new(ports(), None);
        let worker = Worker::spawn(fake.clone()).unwrap();
        let mut state = SerialPortShowState::default();
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state);
        recv(&rx, &mut state);
        select(&mut state, 0);
        start_round_trip(&mut state);
        drive_with(&state, &sender, Some(&worker));
        recv(&rx, &mut state); // mark_running
        // ワーカーが往復を始める（open 済み）のを待ってから停止する。
        let waited = Instant::now();
        while fake.opens.load(Ordering::SeqCst) == 0 && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        worker.stop_and_wait(Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(worker.busy.load(Ordering::SeqCst), 0);
        recv(&rx, &mut state);
        assert!(!state.error.is_empty());
        assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failure_mapping_hides_internal_detail() {
        assert_eq!(
            to_failure(SerialPortFailure::Internal),
            PortFailure::Failed("シリアルポートの操作".to_string())
        );
        assert_eq!(
            to_failure(SerialPortFailure::Cancelled),
            PortFailure::Cancelled
        );
    }

    /// 本物の `bridge` の static を触るテストを直列化し、slot と画面・公開側の印を空へ戻す。
    fn fresh_bridge() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::SLOT.reset();
        bridge::SCREEN.release(bridge::SCREEN.current());
        bridge::PUBLIC
            .owner()
            .release(bridge::PUBLIC.owner().current());
        g
    }

    fn line(text: &str) -> ReceivedLine {
        ReceivedLine {
            text: Some(text.to_string()),
        }
    }

    #[test]
    fn web_screen_outcome_matches_before_move() {
        assert_eq!(
            web_screen_outcome(Ok(line("pong"))),
            Ok(Some("pong".into()))
        );
        assert_eq!(
            web_screen_outcome(Ok(ReceivedLine { text: None })),
            Ok(None)
        );
        assert_eq!(
            web_screen_outcome(Err(SerialPortFailure::Cancelled)),
            Err(PortFailure::Cancelled)
        );
        assert_eq!(
            web_screen_outcome(Err(SerialPortFailure::Internal)),
            Err(PortFailure::Failed(FAILED_TEXT.to_string()))
        );
        // 処理中の案内は失敗として出す（成功・キャンセル・使用中に見せない）。
        let mut state = SerialPortShowState::browser_picker();
        start_web_pick(&mut state);
        let generation = take_request(&state).expect("要求").generation;
        finish_round_trip(
            &mut state,
            generation,
            Err(PortFailure::Failed(WEB_BUSY_TEXT.to_string())),
        );
        assert!(state.error.ends_with(WEB_BUSY_TEXT), "{}", state.error);
        assert_ne!(state.error, BUSY_ERROR);
        assert_eq!(state.received, None);
    }

    #[test]
    fn web_public_and_screen_exclude_each_other() {
        let _g = fresh_bridge();
        let lost = || Err(SerialPortFailure::Internal);
        // 開始の失敗は slot と印を空けて返す（結果は届かない）。同期例外の写像はそのまま返る。
        assert_eq!(
            bridge::begin_public(|_| Err(SerialPortFailure::Cancelled)),
            Err(SerialPortFailure::Cancelled)
        );
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        assert_eq!(
            bridge::begin_public(|_| Ok(())),
            Err(SerialPortFailure::Internal)
        );
        assert_eq!(bridge::begin_screen(), None);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        bridge::settle_public(id, Err(SerialPortFailure::Timeout));
        // 未取得の結果がある間も busy。結果は 1 度だけ。
        assert_eq!(bridge::begin_screen(), None);
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, lost),
            Some(Err(SerialPortFailure::Timeout))
        );
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);

        // 画面の進行中（後片付けの途中を含む）は公開側が busy。
        let screen = bridge::begin_screen().unwrap();
        assert_eq!(
            bridge::begin_public(|_| Ok(())),
            Err(SerialPortFailure::Internal)
        );
        assert_eq!(bridge::begin_screen(), None);
        bridge::SLOT.clear(screen);
        bridge::SCREEN.release(screen);
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        bridge::settle_public(id, Ok(line("pong")));
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, lost),
            Some(Ok(line("pong")))
        );
    }

    #[test]
    fn web_discard_keeps_busy_until_settled() {
        let _g = fresh_bridge();
        let lost = || Err(SerialPortFailure::Internal);
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert!(!bridge::PUBLIC.discard(&bridge::SLOT, id));
        // 選択ダイアログ・後片付けが済むまでは次の開始を断る。
        assert_eq!(
            bridge::begin_public(|_| Ok(())),
            Err(SerialPortFailure::Internal)
        );
        assert_eq!(bridge::begin_screen(), None);
        // 捨てた要求の確定は結果を置かずに slot を空ける（受信した行を保持しない）。誰にも返らない。
        bridge::settle_public(id, Ok(line("pong")));
        assert_eq!(bridge::SLOT.snapshot(), None);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        let next = bridge::begin_public(|_| Ok(())).unwrap();
        assert_ne!(next, id);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, next, lost), None);
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, next));
    }

    #[test]
    fn public_entry_is_unsupported_off_web() {
        assert_eq!(begin_serial_port(), Err(SerialPortFailure::Unsupported));
        assert_eq!(poll_serial_port(1), None);
        assert!(!discard_serial_port(1));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn unsupported_os_dispatch_is_unsupported() {
        let p = platform_serial_port();
        assert_eq!(p.list().map(|_| ()), Err(SerialPortFailure::Unsupported));
        assert!(matches!(p.open("x"), Err(SerialPortFailure::Unsupported)));
    }
}

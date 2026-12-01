//! Phase 11 の拡充ループ（親 #887）型サンプル「位置情報」（Issue #888、Android は #890）の
//! effect ドライバ。`fandhe_core::screens::location_show`（端末依存ゼロ）へ、
//! `crate::contract::SharedLocation` から読んだ最新の測位結果を渡す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)`
//! として呼ばれる契約、`app::EffectFn` 参照）。
//!
//! # 実装スコープ（#888/#889/#890）
//!
//! Windows は [`shared_location`] が初回アクセス時に [`crate::contract::CommandLocation`]
//! を起動し、書き込み先として `SHARED` を渡す（`fandhe-cap-tilt-motion` の `driver.rs` の `DummyMotion` と異なり、
//! 本モジュールでは書き手も本ファイル側で確保する）。Android は [`shared_location`] が
//! 初回アクセス時に [`crate::android::request_location_updates`] を 1 度だけ
//! 呼び、以後の実測位は Java 側 `LocationListener` → `nativeOnLocationChanged`/
//! `nativeOnLocationFailure` が [`shared_location_sink`] へ直接 push する
//! （継続 push 型のため Windows のような「本ファイル側が子プロセスを起動して push する」
//! 形にはならない）。
//!
//! iOS / macOS（Apple、Issue #889）は [`location_effect`]・[`platform_location`]・[`begin_location`] が
//! 初回呼び出し時に `apple::start()` を呼ぶ（CoreLocation の `CLLocationManager` は
//! 生成したスレッドの run loop で delegate を呼ぶため、`.m` が main 以外からの呼び出しを
//! main queue へ載せ替えて main スレッドで生成する。呼ぶスレッドは問わないが、main の
//! run loop（egui のイベントループ）が回っている必要があり、Windows のようにドライバ自体を
//! 子プロセスで起動する構成は取れない。`shared_location()` からは起動しない: `cargo test`/clippy がテストの
//! 一部として `shared_location()` を呼ぶと `CLLocationManager` を生成し TCC
//! プロンプトを出す事故になるため）。「再試行」ボタン押下時は `reset_to_waiting()`
//! してから `start()` を再度呼ぶ（`.m` 側は冪等で現在の権限状態を再評価して
//! 再 push する。`.m` ファイル冒頭コメント参照）。
//!
//! Web（wasm32）は [`shared_location`] が初回アクセス時に `web.rs` の購読（`watchPosition`）をページに 1 本始め、
//! 結果は `web.rs` のコールバックが `SHARED` へ push する（#1506 で `fandhe-web-dom` から移した）。
//! wasm32 の画面 effect は DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、
//! `web.rs` の変化の通知を受けて画面へ反映する。
//!
//! それ以外（実質 Linux）は [`shared_location`] が
//! 初回アクセス時に `push_failure(LocationFailure::Unsupported)` を 1 回入れて
//! 「使えない」表示にする（`fandhe-cap-clipboard` の `shared_clipboard` の cfg
//! カスケードと同型。ここではダミー座標へフォールバックしない）。

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

// wasm32 の `std::time::Instant::now()` は panic するため、wasm32 で `performance.now()` を使う `web_time` にする。
use web_time::Instant;

#[cfg(not(any(target_os = "ios", target_os = "macos", target_arch = "wasm32")))]
use crate::contract::LocationFailure;
use crate::contract::{Fix, Location, SharedLocation};
use crate::error::LocationError;
use fandhe_core::screens::location_show::{FailureKind, apply_failure, apply_fix, apply_waiting};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `drive` が変化無しのときに再描画予約する間隔（`fandhe-cap-tilt-motion` の `driver.rs` の
/// `IOS_IDLE_POLL_INTERVAL` と同種の定期起床。測位は数秒間隔のため短すぎる
/// ポーリングは不要）。
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// [`begin_location`] の期限。Windows の測位 1 回の期限（`contract.rs` のスクリプトの `{TIMEOUT_SECS}`）もこの値にする。
pub const LOCATION_TIMEOUT: Duration = Duration::from_secs(30);

/// 1 回取得の受け口（1 件だけ）。継続配信には要求ごとの配送がないので `RequestSlot` は使わず、要求 id と開始時刻だけを持ち、
/// 結果は `SharedLocation` の見張り（[`SharedLocation::watch_first_fix`]）と時刻から決める（consumer-app-structure.md §8.2）。
struct OnceSlot {
    next_id: u64,
    current: Option<OnceRequest>,
}

#[derive(Clone, Copy)]
struct OnceRequest {
    id: u64,
    started: Instant,
}

/// 判定と状態更新は、このロックの内側で行う。ロックを持ったまま `shared_location()`・`restart_location`・
/// Apple の start を呼ばない（OS の起動経路が `SharedLocation` や別のロックを取るため）。ロックの順は ONCE → `SharedLocation`。
static ONCE: Mutex<OnceSlot> = Mutex::new(OnceSlot {
    next_id: 1,
    current: None,
});

/// プロセス内で共有する測位状態（読み手・書き手の橋渡し）。`apple.rs`
/// からも push 元として参照するため `pub(super)`（Issue #889）。
pub(crate) static SHARED: OnceLock<SharedLocation> = OnceLock::new();

/// Windows のみ生存する子プロセス駆動の書き手（`SHARED` への push 元）。
/// 他ターゲットでは常に `None` のまま。`OnceLock` ではなく `Mutex` で保持する
/// （denied/disabled 後・予期しない終了後の「再試行」でドライバごと差し替えるため。
/// codex-review 指摘: `OnceLock` 固定だと初回失敗後は二度と再起動できない）。
#[cfg(target_os = "windows")]
static WINDOWS_DRIVER: Mutex<Option<crate::contract::CommandLocation>> = Mutex::new(None);

/// `location_effect` が最後に処理した `state.retry_seq`（Windows/Android/Apple のみ）。
/// 「再試行」ボタン押下（[`fandhe_core::screens::location_show::retry`] による世代番号の
/// 加算）を検知する専用シグナルとして使う（`location_effect` の doc 参照。初期値は
/// `LocationShowState::default()` と同じ `0`）。表示状態（`view`）の遷移では判定しない:
/// OS 起点の回復通知（Android `onProviderEnabled`/`onResume` 経由の
/// `nativeOnLocationRetrying` 等）は `apply_waiting` を呼ぶだけで世代番号を進めないため、
/// 表示だけを見る旧方式（`is_retry_request`、削除済み）だと OS 起点の回復と利用者操作を
/// 区別できず、取得済みの fix を誤って破棄する経路があった
/// （codex-review P1 指摘、PR #894）。
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    test
))]
static LAST_PROCESSED_RETRY_SEQ: Mutex<u64> = Mutex::new(0);

/// Android 専用: [`crate::android::request_location_updates`] を初回のみ
/// 呼んだかどうか（Issue #890）。JNI 呼び出し自体の成否だけを扱う（実測位・失敗の
/// 通知は Java 側コールバックが [`shared_location_sink`] へ非同期に push する）。
#[cfg(target_os = "android")]
static ANDROID_STARTED: OnceLock<()> = OnceLock::new();

/// Android 専用: 精密位置（FINE）つきの開始要求を出したかどうか。位置情報画面が先に測位を
/// 始めていても、ジオフェンス画面の初回アクセスで FINE への昇格要求を 1 度だけ出す。
#[cfg(target_os = "android")]
static ANDROID_PRECISE_STARTED: OnceLock<()> = OnceLock::new();

/// 画面の分だけの片付け: [`LAST_PROCESSED_RETRY_SEQ`] を `0` へ戻す。登録表（`fandhe_runtime::teardown`）が画面
/// （`ProxyApp`）の破棄（`on_screen_drop`、#1741）と Android の再生成（`reset_retry_tracking` 経由）で呼ぶ。
///
/// `LocationShowState`（`retry_seq` を含む）は画面を作り直すたびに既定値（`retry_seq: 0`）へ戻るが、
/// [`LAST_PROCESSED_RETRY_SEQ`] はプロセス生存中残り続ける。新しい画面を作る前に基準値を `0` へ戻し、両者を揃える。
/// 公開入口の 1 回取得（[`ONCE`]）は画面と別の利用者の分なので触らない。
fn release_screen() {
    #[cfg(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        test
    ))]
    {
        *LAST_PROCESSED_RETRY_SEQ
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = 0;
    }
}

/// Android 専用: `Activity` 再生成のたびに登録表から呼ばれる。画面の分（[`release_screen`]）に加え、1 回取得の要求も
/// 空ける（`android.rs::set_android_app` doc と同じ「再生成のたびに古い値を残さない」考え方）。
#[cfg(target_os = "android")]
pub fn reset_retry_tracking() {
    release_screen();
    reset_once(&ONCE);
}

/// Apple（iOS/macOS）で `apple::start()` を初回呼び出し済みかどうか
/// （Issue #889。`location_effect` から呼ばれる）。
#[cfg(any(target_os = "ios", target_os = "macos"))]
static APPLE_STARTED: OnceLock<()> = OnceLock::new();

/// Windows・Android・Apple（iOS/macOS）・wasm32 以外で「使えない」を 1 度だけ push したかどうか。
#[cfg(not(any(
    target_os = "windows",
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_arch = "wasm32"
)))]
static UNSUPPORTED_PUSHED: OnceLock<()> = OnceLock::new();

/// 画面の状態型に依存しない入口。共有の測位状態を返し、初回呼び出しで測位を始める。
///
/// Windows は書き手（PowerShell の子プロセス）を起動する。Android は権限要求と測位開始を依頼する
/// （Activity が前面にないときは次の `onResume` で始まる）。iOS・macOS は `start_apple_location_once()` で
/// CoreLocation を起動する（どのスレッドからでもよいが、main の run loop が回っている必要がある）。
/// Linux は `Unsupported` を入れる。wasm32 は本 crate の `web.rs` が `navigator.geolocation.watchPosition` を
/// ページに 1 本だけ始める（非 secure context は `Unsupported`）。
/// 1 回だけ取るなら [`begin_location`] を使う。
pub fn platform_location() -> &'static SharedLocation {
    register_teardown();
    let shared = shared_location();
    // `SHARED` を作った後に始める（先に始めると、main で呼んだときの同期の push が `SHARED` 未初期化で落ちる）。
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    start_apple_location_once();
    shared
}

/// 現在地を 1 回だけ取る要求を始め、要求 id を返す。OS の分岐なしで使え、どのスレッドから呼んでもよい
/// （iOS・macOS は main の run loop、つまり egui のイベントループが回っていること）。契約は consumer-app-structure.md §8.2。
///
/// - 測位が止まっていれば始め、失敗中なら測位をやり直す（権限ダイアログが出ることがある）。測位中なら止めずに続ける
///   （Windows の測位 1 回の `Timeout` は、子プロセスが測位を続けているので測位中として扱う）
/// - 結果は [`poll_location`] で 1 度だけ受け取る。この呼び出しより後に届いた最初の位置だけで、前から持っていた位置は返さない
/// - 期限は呼び出しから [`LOCATION_TIMEOUT`]（単調時計）。権限ダイアログの応答待ちも含む。期限までに届かなければ
///   `Err(Timeout)` で、期限後に届いた位置は成功にしない。測位とダイアログはそのまま続き、押し直せば次の位置を取る
/// - 期限内で未回収（poll も discard もしていない）の要求があれば `Err(Busy)`。期限を過ぎた要求は捨てて始める
/// - Android の Activity 再生成で要求は捨てる（前の id の poll は `None`）
/// - Linux と、Windows で測位プロセス（powershell.exe）を起動できないときは `Err(Unsupported)`
/// - wasm32 も他の OS と同じ契約で動く。期限は
///   `performance.now()` の単調時計で測り、失敗中のやり直しは `watchPosition` を張り直す（許可のプロンプトが出ることがある）。
///   `geolocation` が無い・非 secure context は `Err(Unsupported)`
///
/// 守らない範囲: OS がキャッシュとして返す直近の位置（Apple の `CLLocationManager.location`）は、この呼び出しの後に
/// 届いた値として扱う。期限後も poll されないまま次の begin に捨てられた id は、`None` を返し続ける。
pub fn begin_location() -> Result<u64, LocationError> {
    register_teardown();
    #[cfg(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_arch = "wasm32"
    ))]
    {
        begin_with(
            &ONCE,
            SHARED.get_or_init(SharedLocation::new),
            Instant::now(),
            || {
                shared_location();
                // 起動済みなら権限を評価し直させ、止まっている Mac でも既知の最新位置を push し直させる。
                #[cfg(any(target_os = "ios", target_os = "macos"))]
                if !start_apple_location_once() {
                    crate::apple::start();
                }
            },
            |shared| restart_location(shared, false),
        )
    }
    // 配信の経路がない。
    #[cfg(not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_arch = "wasm32"
    )))]
    Err(LocationError::Unsupported)
}

/// [`begin_location`] の結果を取り出す。届いていれば 1 度だけ `Some`（期限切れは `Err(Timeout)`、権限拒否などの
/// 配信の失敗はそのまま `Err`）。未着・他人の id・取り出し済み・捨てた id は `None`。
pub fn poll_location(request_id: u64) -> Option<Result<Fix, LocationError>> {
    register_teardown();
    poll_with(&ONCE, SHARED.get()?, request_id, Instant::now)
}

/// [`begin_location`] の要求を捨てる。`request_id` が現在の要求のときだけ `true`。測位は画面と共有なので止めず、
/// 権限ダイアログもそのまま残る。
pub fn discard_location(request_id: u64) -> bool {
    register_teardown();
    discard_with(&ONCE, request_id)
}

/// 1 回取得の結果を決める純関数。`status` は [`SharedLocation::first_fix_or_failure`] の値。
fn decide(
    status: Result<Option<(Fix, Instant)>, LocationError>,
    started: Instant,
    now: Instant,
) -> Option<Result<Fix, LocationError>> {
    let deadline = started + LOCATION_TIMEOUT;
    match status {
        // 期限内に届いた値は、poll が期限の後でも成功。
        Ok(Some((fix, at))) if at >= started && at < deadline => Some(Ok(fix)),
        // 配信の失敗は期限の前後を問わずそのまま返す。ただし Windows の `Timeout` は測位 1 回ごとに数えていて
        // begin と起点がずれるので、自分の期限までは未着として扱う。
        Err(e) if e != LocationError::Timeout => Some(Err(e)),
        // 期限後に届いた値は成功にしない。
        _ if now >= deadline => Some(Err(LocationError::Timeout)),
        _ => None,
    }
}

/// [`begin_location`] の本体（テストが slot・共有状態・起動の関数を差し替える）。`start` は測位の開始（起動済みなら
/// 何もしない）、`restart` は失敗中のやり直し。どちらも slot のロックの外で呼ぶ。
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
fn begin_with(
    slot: &Mutex<OnceSlot>,
    shared: &SharedLocation,
    now: Instant,
    start: impl FnOnce(),
    restart: impl FnOnce(&SharedLocation),
) -> Result<u64, LocationError> {
    let id = {
        let mut slot = slot.lock().unwrap_or_else(|p| p.into_inner());
        if slot
            .current
            .is_some_and(|r| now < r.started + LOCATION_TIMEOUT)
        {
            return Err(LocationError::Busy);
        }
        let id = slot.next_id;
        slot.next_id += 1;
        slot.current = Some(OnceRequest { id, started: now });
        // 起動より先に見張る（起動の途中で届く位置も、この要求の結果にする）。
        shared.watch_first_fix();
        id
    };
    start();
    // 失敗中だけやり直す。取得中・測位中は始め直さない（2 重起動を防ぐ）。Windows の `Timeout` は測位 1 回の期限で、
    // 子プロセスは測位を続けるので終端の失敗ではない（やり直すと測位中の子を止めてしまう）。
    if matches!(shared.last_fix(), Err(e) if e != LocationError::Unsupported && e != LocationError::Timeout)
    {
        restart(shared);
    }
    // やり直しで起動できなかったとき（Windows で powershell.exe が無い等）も、初回と同じく `Unsupported` を返す。
    if shared.last_fix() == Err(LocationError::Unsupported) {
        discard_with(slot, id);
        return Err(LocationError::Unsupported);
    }
    Ok(id)
}

/// [`poll_location`] の本体。判定と slot の解放を同じロックの内側で行い、結果を 1 度だけ返す。
fn poll_with(
    slot: &Mutex<OnceSlot>,
    shared: &SharedLocation,
    request_id: u64,
    now: impl FnOnce() -> Instant,
) -> Option<Result<Fix, LocationError>> {
    let mut slot = slot.lock().unwrap_or_else(|p| p.into_inner());
    let request = slot.current.filter(|r| r.id == request_id)?;
    let result = decide(shared.first_fix_or_failure(), request.started, now())?;
    slot.current = None;
    Some(result)
}

/// id が一致したときだけ slot を空ける（[`discard_location`] と、begin の `Unsupported` の後始末が使う）。
fn discard_with(slot: &Mutex<OnceSlot>, request_id: u64) -> bool {
    let mut slot = slot.lock().unwrap_or_else(|p| p.into_inner());
    let mine = slot.current.is_some_and(|r| r.id == request_id);
    if mine {
        slot.current = None;
    }
    mine
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn reset_once(slot: &Mutex<OnceSlot>) {
    slot.lock().unwrap_or_else(|p| p.into_inner()).current = None;
}

/// 共有 `SharedLocation` への参照を返す（Windows・Android は初回呼び出しで測位を起動する。
/// Apple は起動せず、[`platform_location`]・`location_effect`・`start_apple_location_once` が起動する、モジュール doc 参照）。
/// `registry.rs` の `effect` 区画・終了処理の登録表（`fandhe_runtime::teardown`）から参照される公開入口。
pub fn shared_location() -> &'static SharedLocation {
    register_teardown();
    shared_location_for(false)
}

/// [`shared_location`] のジオフェンス用。Android で精密位置（FINE）の許可を求める
/// （位置情報画面は COARSE のみ、最小権限）。他 OS では [`shared_location`] と同じ。
pub fn shared_location_precise() -> &'static SharedLocation {
    register_teardown();
    shared_location_for(true)
}

fn shared_location_for(_precise: bool) -> &'static SharedLocation {
    let shared = SHARED.get_or_init(SharedLocation::new);

    #[cfg(target_os = "windows")]
    ensure_windows_driver(shared, false);
    #[cfg(target_os = "android")]
    {
        // JNI 呼び出し自体が失敗（メソッド未検出・例外送出等）した場合のみここで
        // 失敗を反映する。呼び出し成功後の実測位・失敗は Java 側コールバックが
        // 別途 `shared_location_sink()` へ push する（本関数はそれを待たない）。
        if _precise {
            ANDROID_PRECISE_STARTED.get_or_init(|| {
                let _ = ANDROID_STARTED.set(());
                if !crate::android::request_location_updates(true) {
                    shared.push_failure(LocationFailure::Failed);
                }
            });
        } else {
            ANDROID_STARTED.get_or_init(|| {
                if !crate::android::request_location_updates(false) {
                    shared.push_failure(LocationFailure::Failed);
                }
            });
        }
    }
    #[cfg(target_arch = "wasm32")]
    crate::web::start_once(shared);
    #[cfg(not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_arch = "wasm32"
    )))]
    {
        UNSUPPORTED_PUSHED.get_or_init(|| {
            shared.push_failure(LocationFailure::Unsupported);
        });
    }

    shared
}

/// Android の JNI コールバック（`crate::android` の `nativeOnLocationChanged`/
/// `nativeOnLocationFailure`）専用の入口。[`shared_location`] と異なりドライバ起動処理
/// （`ANDROID_STARTED` の初期化）を経ない（コールバックから `shared_location()` を呼ぶと
/// 初期化処理が再入してしまうため分離する）。`SHARED` 自体は `shared_location()` と
/// 共有する（`OnceLock::get_or_init` は初期化順に関わらず同じインスタンスを返す）。
#[cfg(target_os = "android")]
pub(crate) fn shared_location_sink() -> &'static SharedLocation {
    SHARED.get_or_init(SharedLocation::new)
}

/// Windows 専用: 測位ドライバを起動・必要なら再起動する。未起動（`None`）、または
/// `force` が真（「再試行」で `location_effect` から呼ばれる）なら
/// [`crate::contract::CommandLocation::start`] を呼び直す。既存ドライバは
/// `Drop`（内部で `stop()`）により子プロセス・読み取りスレッドを回収してから
/// 差し替える。`force` 時は新ドライバが初回結果を出す前に画面が旧結果へ
/// 一瞬戻らないよう、先に共有状態を「取得中」へ戻す。
#[cfg(target_os = "windows")]
fn ensure_windows_driver(shared: &SharedLocation, force: bool) {
    let mut slot = WINDOWS_DRIVER.lock().unwrap_or_else(|p| p.into_inner());
    if slot.is_some() && !force {
        return;
    }
    *slot = None;
    if force {
        shared.reset_to_waiting();
    }
    match crate::contract::CommandLocation::start(shared.clone()) {
        Ok(driver) => *slot = Some(driver),
        Err(_) => {
            // 起動不能（unpackaged PowerShell から Geolocator に到達できない等）は
            // 握り潰さず失敗として共有状態へ反映する（実装計画 §3.3 のリスク対応）。
            shared.push_failure(LocationFailure::Unsupported);
        }
    }
}

/// 測位を明示的に再起動する（location 画面の「再試行」と geofence 画面の再取得が共有する入口）。
/// 古い失敗・座標を保持したまま再起動すると、新しい結果が出る前に画面が旧結果へ一瞬戻るため、
/// 先に「取得中」へ倒してから各 OS の起動経路を呼ぶ。どのスレッドから呼んでもよい（Apple は `.m` が
/// main queue へ載せ替えるが、main の run loop が回っている必要がある）。wasm32 は購読を張り直す。Linux にはない。
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_arch = "wasm32"
))]
pub fn restart_location(shared: &SharedLocation, _precise: bool) {
    register_teardown();
    #[cfg(target_os = "windows")]
    ensure_windows_driver(shared, true);
    #[cfg(target_os = "android")]
    {
        shared.reset_to_waiting();
        if !crate::android::request_location_updates(_precise) {
            shared.push_failure(LocationFailure::Failed);
        }
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        shared.reset_to_waiting();
        crate::apple::start();
    }
    #[cfg(target_arch = "wasm32")]
    crate::web::restart(shared);
}

/// アプリ終了時に Windows の測位子プロセスを止める（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる契約。`static` は `Drop` が走らないため、
/// 明示停止が要る、`fandhe-cap-bluetooth-le` の `stop_shared_scan` と同じ理由）。
pub fn stop_shared_location() {
    #[cfg(target_os = "windows")]
    if let Some(driver) = WINDOWS_DRIVER
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
    {
        driver.stop();
    }
}

/// Apple 専用: `apple::start()` を初回だけ呼ぶ。初回なら真。location と geofence の
/// 両画面から呼ばれる。どのスレッドから呼んでもよい（`.m` が main queue へ載せ替えて
/// `CLLocationManager` を main スレッドで生成するため、main の run loop が回っている必要がある）。
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub fn start_apple_location_once() -> bool {
    register_teardown();
    let first = APPLE_STARTED.set(()).is_ok();
    if first {
        crate::apple::start();
    }
    first
}

/// `crate::error::LocationError` を画面の [`FailureKind`] へ写す（`fandhe-core` は
/// `fandhe-device` に依存しないため、両者の型を橋渡しするのは本クレート側の責務、
/// `fandhe-cap-local-storage-kv` の driver と同じ判断）。
pub fn to_failure_kind(e: &LocationError) -> FailureKind {
    register_teardown();
    match e {
        LocationError::PermissionDenied => FailureKind::PermissionDenied,
        LocationError::Disabled(_) => FailureKind::ServiceDisabled,
        LocationError::Unsupported => FailureKind::Unsupported,
        // タイムアウト・その他の内部要因は再試行の余地がある扱いにする
        // （`crate::contract` の `LocationFailure`: Timeout/Failed → 再試行可）。
        _ => FailureKind::Retryable,
    }
}

/// 現在の表示状態が失敗系（`Denied`/`Disabled`/`Unavailable`/`Retryable`）なら、
/// 対応する [`FailureKind`] を返す（`drive` の変化検知が `Err` 系を `Ok` 系と
/// 同列に「変化なしなら再ポーリングのみ」で扱うための逆写像）。
fn view_failure_kind(
    view: fandhe_core::screens::location_show::LocationView,
) -> Option<FailureKind> {
    use fandhe_core::screens::location_show::LocationView;
    match view {
        LocationView::Denied => Some(FailureKind::PermissionDenied),
        LocationView::Disabled => Some(FailureKind::ServiceDisabled),
        LocationView::Unavailable => Some(FailureKind::Unsupported),
        LocationView::Retryable => Some(FailureKind::Retryable),
        LocationView::Waiting | LocationView::Fixed { .. } => None,
    }
}

/// 直前・今回の `state.retry_seq` から「再試行ボタン押下」を判定する純関数（`cfg` 無しで
/// 全ターゲットからテストできる、`drive` と同じ切り出し方針）。表示状態（`view`）の
/// 遷移では判定しない。`view` は測位の実結果（OS 起点の回復通知を含む）でも非同期に
/// 変わるため、「表示が失敗から `Waiting` に戻った」だけでは利用者操作と OS 起点の
/// 回復を区別できない。例えばサービス無効の表示中に `onProviderEnabled` が
/// `nativeOnLocationRetrying` を呼んで共有状態が `Waiting` になり、`drive` がそれを
/// 読んで `apply_waiting` をキューへ送った直後に新しい fix が JNI から届くと、次フレームで
/// `apply_waiting` 適用後の `view` 遷移だけを見る判定は「再試行」と誤認し、
/// 取得済みの fix を [`SharedLocation::reset_to_waiting`] で破棄してしまう
/// （codex-review P1 指摘、PR #894）。[`fandhe_core::screens::location_show::retry`]
/// のみが加算する世代番号 [`fandhe_core::screens::location_show::LocationShowState::retry_seq`]
/// は利用者の明示操作でしか進まないため、この誤検知経路が構造的に存在しない。
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
fn is_new_retry(current_seq: u64, last_processed_seq: u64) -> bool {
    current_seq > last_processed_seq
}

/// 表示（`view`）が測位結果 `next` と実質的に同じか。同じなら画面へ送らない。
///
/// `Waiting`・`Fixed`（同一座標）・失敗状態（同一種別）のいずれも、変化が無い間は送らない。
/// 失敗状態をここに含めないと、測位に失敗している間フルフレームレートで再描画が張り付く（cursor[bot] 指摘、L111-132）。
fn is_unchanged(
    view: fandhe_core::screens::location_show::LocationView,
    next: &Result<Option<Fix>, LocationError>,
) -> bool {
    use fandhe_core::screens::location_show::LocationView;
    match next {
        Ok(None) => matches!(view, LocationView::Waiting),
        Ok(Some(fix)) => matches!(
            view,
            LocationView::Fixed { lat, lon, accuracy_m }
                if fix.latitude_deg == lat && fix.longitude_deg == lon && fix.accuracy_m == accuracy_m
        ),
        Err(e) => view_failure_kind(view) == Some(to_failure_kind(e)),
    }
}

/// 測位結果を画面の状態へ反映する（native の完了・wasm32 の `Applier` が共有する）。
fn apply_result(
    s: &mut fandhe_core::screens::location_show::LocationShowState,
    next: Result<Option<Fix>, LocationError>,
) {
    match next {
        Ok(Some(fix)) => apply_fix(s, fix.latitude_deg, fix.longitude_deg, fix.accuracy_m),
        Ok(None) => apply_waiting(s),
        Err(e) => apply_failure(s, to_failure_kind(&e)),
    }
}

/// `location` から最新の測位結果を読み、変化があれば完了を送る（テストから
/// プラットフォーム cfg 抜きで検証できるよう `location_effect` 本体から切り出す）。
/// 変化が無ければ `POLL_INTERVAL` 後に再確認だけ予約する（予約し忘れると初回 fix の後に読みに戻らない、同 L119-125）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &fandhe_core::screens::location_show::LocationShowState,
    sender: &CompletionSender<fandhe_core::screens::location_show::LocationShowState>,
    location: &dyn Location,
) {
    let next = location.last_fix();
    if is_unchanged(state.view, &next) {
        sender.request_repaint_after(POLL_INTERVAL);
        return;
    }
    let _ = sender.send(Box::new(move |s| apply_result(s, next)));
}

/// `registry.rs` の `effect` 区画から `location_show` 画面用に配線される effect ドライバ。
///
/// `retry`（`location_show::retry`）は画面状態を `Waiting` へ戻し `retry_seq` を進める
/// だけで、実際の測位再開は本関数が担う契約（`fandhe-core` は端末依存ゼロのため）。
/// 「再試行ボタン押下」の検知には `state.view` の遷移を使わず、直前呼び出しで処理済みの
/// `retry_seq`（[`LAST_PROCESSED_RETRY_SEQ`]）より今回の `state.retry_seq` が
/// 大きいことだけを条件にする（[`is_new_retry`] の doc 参照）。OS 起点の回復通知
/// （Android `onProviderEnabled`/`onResume` 等）は世代番号を進めないため、これだけで
/// 「利用者が明示的に retry を押した」ときにのみ再要求・共有状態のリセットが走る
/// （codex-review P1 指摘、PR #894）。wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn location_effect(
    state: &fandhe_core::screens::location_show::LocationShowState,
    sender: &CompletionSender<fandhe_core::screens::location_show::LocationShowState>,
) {
    register_teardown();
    let shared = shared_location();
    #[cfg(any(target_os = "windows", target_os = "android"))]
    {
        let previous_seq = {
            let mut last_seq = LAST_PROCESSED_RETRY_SEQ
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            std::mem::replace(&mut *last_seq, state.retry_seq)
        };
        if is_new_retry(state.retry_seq, previous_seq) {
            restart_location(shared, false);
        }
    }
    // Apple（iOS/macOS、Issue #889）: `CLLocationManager` は生成したスレッドの run loop
    // を要求するため、egui の update ループ（main スレッド）から呼ばれる本関数で起動する
    // （モジュール doc 参照。Windows のように `shared_location()` 側では起動しない）。
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        let previous_seq = {
            let mut last_seq = LAST_PROCESSED_RETRY_SEQ
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            std::mem::replace(&mut *last_seq, state.retry_seq)
        };
        // 初回起動のフレームでは再試行判定を行わない（従来の if / else if と同じ）。
        if !start_apple_location_once() && is_new_retry(state.retry_seq, previous_seq) {
            restart_location(shared, false);
        }
    }
    drive(state, sender, shared);
}

/// DOM 出力の画面の `p`（状態の 1 行）に出す文。測位の反映は全再構築せずこれだけを書き換える（#844）。
/// 画面は状態によらず「再試行」を出すため、ボタンは入れ替わらない。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::location_show::LocationShowState) -> Vec<String> {
    vec![fandhe_core::screens::location_show::status_text(s)]
}

#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_core::screens::location_show::{LocationShowState as State, LocationView};
    use fandhe_platform_web::{Applier, is_live, on_mount_release};

    use super::{
        apply_result, is_new_retry, is_unchanged, paragraphs, restart_location, shared_location,
    };
    use crate::contract::Location;

    struct Mount {
        applier: Applier<State>,
        /// 最後の effect で見た `retry_seq`（「再試行」の検知、[`is_new_retry`]）。
        retry_seq: u64,
        /// 最後の effect で見た表示。effect の外（`web.rs` の通知）で送るかどうかの比較に使う。
        view: LocationView,
    }

    thread_local! {
        static MOUNTS: RefCell<HashMap<u64, Mount>> = RefCell::new(HashMap::new());
    }

    fn release_mount(mount_id: u64) {
        MOUNTS.with(|m| m.borrow_mut().remove(&mount_id));
    }

    /// 共有の測位結果を、表示と違うときだけ画面へ反映する。
    fn sync(mount_id: u64) {
        let next = shared_location().last_fix();
        // MOUNTS の borrow は apply の前に落とす（apply → effect が再び借りるため）。
        let applier = MOUNTS.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.get_mut(&mount_id)?;
            if is_unchanged(e.view, &next) {
                return None;
            }
            // `view` は反映後の effect が書き直す（それまでに届いた通知は同じ値を重ねて送るだけ）。
            Some(e.applier.clone())
        });
        if let Some(applier) = applier {
            // 全再構築すると「再試行」の click が成立しないため、文だけを書き換える（#844）。
            // effect が呼ばれないので、送るかどうかの比較に使う表示の記録もここで進める。
            applier.apply_in_place(
                move |s| apply_result(s, next),
                move |root, s| {
                    MOUNTS.with(|m| {
                        if let Some(e) = m.borrow_mut().get_mut(&mount_id) {
                            e.view = s.view;
                        }
                    });
                    fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                },
            );
        }
    }

    /// `web.rs` が状態の変化ごとに呼ぶ。破棄済みのマウントは記録を消す。
    fn sync_all() {
        let ids: Vec<u64> = MOUNTS.with(|m| m.borrow().keys().copied().collect());
        for id in ids {
            if is_live(id) {
                sync(id);
            } else {
                release_mount(id);
            }
        }
    }

    pub(super) fn effect(state: &State, applier: &Applier<State>) {
        on_mount_release("location", release_mount);
        crate::web::set_on_change(sync_all);
        let mount_id = applier.mount_id();
        let shared = shared_location();
        let previous = MOUNTS.with(|m| {
            m.borrow_mut()
                .insert(
                    mount_id,
                    Mount {
                        applier: applier.clone(),
                        retry_seq: state.retry_seq,
                        view: state.view,
                    },
                )
                .map(|p| p.retry_seq)
        });
        if previous.is_some_and(|seq| is_new_retry(state.retry_seq, seq)) {
            restart_location(shared, false);
        }
        sync(mount_id);
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。
/// 初回に `web.rs` の購読を始め、`web.rs` の変化の通知で画面へ反映する。「再試行」（`retry_seq` の増加）で購読を張り直す。
#[cfg(target_arch = "wasm32")]
pub fn location_effect(
    state: &fandhe_core::screens::location_show::LocationShowState,
    applier: &fandhe_platform_web::Applier<fandhe_core::screens::location_show::LocationShowState>,
) {
    register_teardown();
    web_screen::effect(state, applier);
}

/// 終了処理・画面の破棄・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("location")
        .on_exit(crate::stop_shared_location)
        .on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_retry_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::{Fix, LocationFailure};
    use fandhe_core::screens::location_show::LocationShowState;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<LocationShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<LocationShowState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    /// wasm32 の初回アクセスと再試行が `web.rs` の購読へつながっていること（wasm32 の分岐は native の test から
    /// 呼べないため、ソースで固定する）。消すと Web が `Unsupported` のまま・再試行が効かなくなる。
    /// 測位の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    #[test]
    fn fix_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::location_show::current_screen;
        let before = LocationShowState::default();
        let fix = Fix {
            latitude_deg: 35.0,
            longitude_deg: 139.0,
            accuracy_m: 12.0,
        };
        for next in [
            Ok(Some(fix)),
            Ok(None),
            Err(LocationError::PermissionDenied),
        ] {
            let mut after = before;
            apply_result(&mut after, next);
            let texts = paragraphs(&after);
            let shown = render_headless(&current_screen(&before), &before);
            let mut patched = vec![shown[0].clone()];
            patched.extend(texts.iter().cloned());
            patched.extend(shown.into_iter().skip(1 + texts.len()));
            assert_eq!(render_headless(&current_screen(&after), &after), patched);
        }
    }

    #[test]
    fn wasm32_paths_reach_web_watch() {
        let src = include_str!("driver.rs");
        assert!(src.contains(concat!("crate::web::", "start_once(shared);")));
        assert!(src.contains(concat!("crate::web::", "restart(shared);")));
    }

    #[test]
    fn is_new_retry_true_only_when_seq_increases() {
        // 「再試行」ボタン押下（retry_seq の加算）でのみ真になる（codex-review P1
        // 指摘、PR #894）。
        assert!(is_new_retry(1, 0));
        assert!(is_new_retry(5, 4));
    }

    #[test]
    fn is_new_retry_false_when_seq_unchanged_or_smaller() {
        assert!(!is_new_retry(0, 0));
        assert!(!is_new_retry(3, 3));
        assert!(!is_new_retry(2, 3));
    }

    #[test]
    fn retry_signal_ignores_async_view_recovery_without_seq_increase() {
        // モジュール doc: OS 起点の回復通知（例: Android onProviderEnabled が
        // nativeOnLocationRetrying を呼ぶ）は表示を Waiting へ戻すだけで retry_seq を
        // 進めない。取得済みの fix が届いた直後に表示が Fixed→Waiting とすれ違っても、
        // seq 比較のみを見る判定は再要求を出さない（codex-review P1 指摘、PR #894）。
        let mut last_processed = 0u64;
        for _ in 0..3 {
            // 複数フレームにわたり seq は動かない（OS 起点の回復通知のみが挟まる想定）。
            let current_seq = 0u64;
            let previous = std::mem::replace(&mut last_processed, current_seq);
            assert!(!is_new_retry(current_seq, previous));
        }
    }

    #[test]
    fn retry_signal_fires_only_on_frames_where_button_advances_seq() {
        // ボタン押下（retry_seq 加算）のフレームだけ true、それ以外は false。
        let mut last_processed = 0u64;
        let frames = [0u64, 0, 1, 1, 1, 2];
        let expected = [false, false, true, false, false, true];
        for (current_seq, want) in frames.into_iter().zip(expected) {
            let previous = std::mem::replace(&mut last_processed, current_seq);
            assert_eq!(is_new_retry(current_seq, previous), want);
        }
    }

    #[test]
    fn retry_signal_does_not_fire_right_after_activity_recreation_reset() {
        // Activity 再生成直後は reset_retry_tracking が last_processed を 0 へ戻し、
        // 新しい画面状態の retry_seq も既定値 0 から再スタートする
        // （reset_retry_tracking の doc 参照）。両者が揃った直後の呼び出しで
        // 誤って再要求しない。
        // 再生成前に last_processed = 5（複数回「再試行」を押していた想定）まで進んで
        // いたとしても、`reset_retry_tracking` が呼ばれた直後は 0 から再スタートする。
        let mut last_processed = 0u64;
        let fresh_state_seq = 0u64; // LocationShowState::default() 相当
        let previous = std::mem::replace(&mut last_processed, fresh_state_seq);
        assert!(!is_new_retry(fresh_state_seq, previous));
    }

    #[test]
    fn drive_sends_fix_when_state_is_waiting() {
        let location = SharedLocation::new();
        location.push_fix(Fix {
            latitude_deg: 1.0,
            longitude_deg: 2.0,
            accuracy_m: 3.0,
        });
        let (sender, rx) = sender_with_channel();
        let state = LocationShowState::default();

        drive(&state, &sender, &location);

        let completion = rx.recv().expect("完了が送られる");
        let mut applied = state;
        completion(&mut applied);
        assert_eq!(
            applied.view,
            fandhe_core::screens::location_show::LocationView::Fixed {
                lat: 1.0,
                lon: 2.0,
                accuracy_m: 3.0
            }
        );
    }

    #[test]
    fn drive_skips_send_when_fix_unchanged() {
        let location = SharedLocation::new();
        location.push_fix(Fix {
            latitude_deg: 1.0,
            longitude_deg: 2.0,
            accuracy_m: 3.0,
        });
        let (sender, rx) = sender_with_channel();
        let state = LocationShowState {
            view: fandhe_core::screens::location_show::LocationView::Fixed {
                lat: 1.0,
                lon: 2.0,
                accuracy_m: 3.0,
            },
            ..LocationShowState::default()
        };

        drive(&state, &sender, &location);

        assert!(rx.try_recv().is_err(), "同じ値なら完了を送らない");
    }

    #[test]
    fn drive_skips_send_while_still_waiting() {
        let location = SharedLocation::new();
        let (sender, rx) = sender_with_channel();
        let state = LocationShowState::default();

        drive(&state, &sender, &location);

        assert!(rx.try_recv().is_err(), "未取得のままなら完了を送らない");
    }

    #[test]
    fn drive_maps_unsupported_to_unavailable() {
        let location = SharedLocation::new();
        location.push_failure(LocationFailure::Unsupported);
        let (sender, rx) = sender_with_channel();
        let state = LocationShowState::default();

        drive(&state, &sender, &location);

        let completion = rx.recv().expect("完了が送られる");
        let mut applied = state;
        completion(&mut applied);
        assert_eq!(
            applied.view,
            fandhe_core::screens::location_show::LocationView::Unavailable
        );
    }

    #[test]
    fn drive_maps_permission_denied_and_discards_previous_fix_display() {
        let location = SharedLocation::new();
        location.push_failure(LocationFailure::PermissionDenied);
        let (sender, rx) = sender_with_channel();
        let state = LocationShowState {
            view: fandhe_core::screens::location_show::LocationView::Fixed {
                lat: 1.0,
                lon: 2.0,
                accuracy_m: 3.0,
            },
            ..LocationShowState::default()
        };

        drive(&state, &sender, &location);

        let completion = rx.recv().expect("完了が送られる");
        let mut applied = state;
        completion(&mut applied);
        assert_eq!(
            applied.view,
            fandhe_core::screens::location_show::LocationView::Denied
        );
    }

    fn fix(lat: f64) -> Fix {
        Fix {
            latitude_deg: lat,
            longitude_deg: 0.0,
            accuracy_m: 1.0,
        }
    }

    fn empty_slot() -> Mutex<OnceSlot> {
        Mutex::new(OnceSlot {
            next_id: 1,
            current: None,
        })
    }

    #[test]
    fn decide_follows_the_once_contract() {
        let before = Instant::now();
        let t0 = before + Duration::from_secs(1);
        let deadline = t0 + LOCATION_TIMEOUT;
        let just_before = deadline - Duration::from_millis(1);
        let got = |at| Ok(Some((fix(1.0), at)));
        let timeout = Some(Err(LocationError::Timeout));
        for (status, now, want) in [
            // begin より前の位置は返さない（類型 1）。
            (got(before), t0, None),
            // 期限内に届いた位置は、poll が期限の後でも成功。
            (
                got(just_before),
                deadline + LOCATION_TIMEOUT,
                Some(Ok(fix(1.0))),
            ),
            (Ok(None), just_before, None),
            (Ok(None), deadline, timeout),
            // 期限後に届いた位置は成功にしない。
            (got(deadline), deadline, timeout),
            // 配信の失敗は成功へ畳まない。
            (
                Err(LocationError::PermissionDenied),
                t0,
                Some(Err(LocationError::PermissionDenied)),
            ),
            // 期限後に poll しても、権限拒否を Timeout に化けさせない。
            (
                Err(LocationError::PermissionDenied),
                deadline,
                Some(Err(LocationError::PermissionDenied)),
            ),
            // 配信側（Windows の測位 1 回）の Timeout は、自分の期限までは未着。
            (Err(LocationError::Timeout), just_before, None),
            (Err(LocationError::Timeout), deadline, timeout),
        ] {
            assert_eq!(decide(status, t0, now), want, "{now:?}");
        }
    }

    #[test]
    fn begin_restarts_only_when_failed() {
        // 取得中・測位中に始め直すと 2 重起動になる（Windows は子プロセスの再起動、Android は開始要求の出し直し）。
        let shared = SharedLocation::new();
        // 同じ時刻で begin し直すため、間で reset_once（Android の再生成で `reset_retry_tracking` が呼ぶ）で slot を空ける。
        // reset_once が空けないと 2 回目が Busy で落ちる。
        let mut restarts = 0;
        let now = Instant::now();
        let slot = empty_slot();
        begin_with(&slot, &shared, now, || {}, |_| restarts += 1).unwrap();
        shared.push_fix(fix(1.0));
        reset_once(&slot);
        begin_with(&slot, &shared, now, || {}, |_| restarts += 1).unwrap();
        assert_eq!(restarts, 0);
        shared.push_failure(LocationFailure::Failed);
        reset_once(&slot);
        begin_with(&slot, &shared, now, || {}, |_| restarts += 1).unwrap();
        assert_eq!(restarts, 1);
        // Windows の測位 1 回の Timeout では、測位を続けている子を止めない。
        shared.push_failure(LocationFailure::Timeout);
        reset_once(&slot);
        begin_with(&slot, &shared, now, || {}, |_| restarts += 1).unwrap();
        assert_eq!(restarts, 1);
    }

    #[test]
    fn begin_is_unsupported_when_restart_cannot_start() {
        // 失敗中のやり直しで起動できなかった（Windows で powershell.exe が無い等）ときも、初回と同じく Unsupported。
        let shared = SharedLocation::new();
        let slot = empty_slot();
        shared.push_failure(LocationFailure::Failed);
        let restart = |s: &SharedLocation| s.push_failure(LocationFailure::Unsupported);
        assert_eq!(
            begin_with(&slot, &shared, Instant::now(), || {}, restart),
            Err(LocationError::Unsupported)
        );
        assert!(slot.lock().unwrap().current.is_none());
    }

    #[test]
    fn begin_is_busy_within_deadline_and_replaces_expired_request() {
        let shared = SharedLocation::new();
        let slot = empty_slot();
        let t0 = Instant::now();
        let first = begin_with(&slot, &shared, t0, || {}, |_| {}).unwrap();
        let near = t0 + LOCATION_TIMEOUT - Duration::from_millis(1);
        assert_eq!(
            begin_with(&slot, &shared, near, || {}, |_| {}),
            Err(LocationError::Busy)
        );
        let after = t0 + LOCATION_TIMEOUT;
        let second = begin_with(&slot, &shared, after, || {}, |_| {}).unwrap();
        assert_ne!(first, second);
        // 捨てられた id は結果を返さない。
        assert_eq!(poll_with(&slot, &shared, first, || after), None);
    }

    #[test]
    fn begin_frees_slot_when_unsupported() {
        let shared = SharedLocation::new();
        let slot = empty_slot();
        let now = Instant::now();
        let start = || shared.push_failure(LocationFailure::Unsupported);
        assert_eq!(
            begin_with(&slot, &shared, now, start, |_| {}),
            Err(LocationError::Unsupported)
        );
        assert!(slot.lock().unwrap().current.is_none());
    }

    #[test]
    fn poll_delivers_once_and_discard_checks_id() {
        let shared = SharedLocation::new();
        let slot = empty_slot();
        let t0 = Instant::now();
        // begin より前の位置は返さない。
        shared.push_fix(fix(1.0));
        let id = begin_with(&slot, &shared, t0, || {}, |_| {}).unwrap();
        assert_eq!(poll_with(&slot, &shared, id, Instant::now), None);
        shared.push_fix(fix(2.0));
        assert_eq!(poll_with(&slot, &shared, id + 1, Instant::now), None);
        assert_eq!(
            poll_with(&slot, &shared, id, Instant::now),
            Some(Ok(fix(2.0)))
        );
        assert_eq!(poll_with(&slot, &shared, id, Instant::now), None);

        let id = begin_with(&slot, &shared, Instant::now(), || {}, |_| {}).unwrap();
        assert!(!discard_with(&slot, id + 1));
        assert!(discard_with(&slot, id));
        assert!(slot.lock().unwrap().current.is_none());
    }

    #[test]
    #[cfg(not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "macos"
    )))]
    fn begin_location_is_unsupported_without_delivery_path() {
        assert_eq!(begin_location(), Err(LocationError::Unsupported));
        assert!(!discard_location(1));
    }

    #[test]
    fn position_pushed_while_starting_is_the_result() {
        // 起動より先に見張る。Apple を main で始めると、起動の中で位置が同期で push される。
        let shared = SharedLocation::new();
        let slot = empty_slot();
        let start = || shared.push_fix(fix(3.0));
        let id = begin_with(&slot, &shared, Instant::now(), start, |_| {}).unwrap();
        assert_eq!(
            poll_with(&slot, &shared, id, Instant::now),
            Some(Ok(fix(3.0)))
        );
    }

    #[test]
    fn shared_location_is_unavailable_on_non_windows_non_apple_host() {
        // CI は Linux/macOS のみ（Windows/Android 実機は Issue #888/#890 の
        // スコープ外、実装計画 §3.3「Windows 実機では確認できない」参照）。macOS は
        // Apple 分岐（下記テスト）のため対象外にする（Issue #889）。
        #[cfg(not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "ios",
            target_os = "macos"
        )))]
        {
            let shared = shared_location();
            assert!(matches!(shared.last_fix(), Err(LocationError::Unsupported)));
        }
    }

    #[test]
    fn shared_location_is_waiting_on_apple_host_without_starting_core_location() {
        // Apple（iOS/macOS）は `shared_location()` 単独では `CLLocationManager` を
        // 起動しない（モジュール doc 参照。`cargo test`/clippy が本関数を呼んでも
        // TCC プロンプトを出さないことを保証する）。起動は `location_effect` 側の
        // 責務のため、ここでは呼ばない。
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        {
            let shared = shared_location();
            assert!(matches!(shared.last_fix(), Ok(None)));
        }
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が再試行の基準値を戻し、公開入口の 1 回取得の待ちは
    /// 残す（#1741）。[`LAST_PROCESSED_RETRY_SEQ`] と [`ONCE`] の要求を書くのはこの試験だけ（id は他の試験と重ねない）。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        *LAST_PROCESSED_RETRY_SEQ.lock().unwrap() = 5;
        ONCE.lock().unwrap().current = Some(OnceRequest {
            id: u64::MAX,
            started: Instant::now(),
        });
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(*LAST_PROCESSED_RETRY_SEQ.lock().unwrap(), 0);
        let public = ONCE.lock().unwrap().current.take();
        assert!(
            public.is_some_and(|r| r.id == u64::MAX),
            "公開入口の待ちは失わない"
        );
    }
}

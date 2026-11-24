//! Phase 11 の拡充ループ（親 #1059、Issue #1060）型サンプル「BLE スキャン」の effect
//! ドライバ。`fandhe_core::screens::ble_scan`（端末依存ゼロ）の要求を観測し、結果を
//! `CompletionSender` 経由で返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//! 契約の SSOT は `crate::contract`（10 秒・上限 50 件・`normalize_scan`）。
//!
//! # iOS / macOS / Windows / Android: pull 型 `bridge`
//!
//! 広告は OS のスレッドから非同期に届き、完了も非同期のため、`BluetoothLe` トレイトを
//! 通さずコアの状態機械へ直接書き戻す（`fandhe-cap-biometric-auth` の `driver.rs` /
//! `fandhe-cap-speech-recognition` の `driver.rs` と同型。[`bridge`] は `RequestSlot` の facade）。
//! OS 側は [`OBSERVED`]（観測バッファ）へ [`Observer::observe`] で広告を足し、終了時に
//! [`finish`] を 1 回呼ぶ。バッファの照合・取り出しは 1 つのロックの内側で行い
//! （`device-bridge-contracts.md` 2 節）、成功のときだけ `normalize_scan` を通して
//! 契約の形（同一 id 統合・RSSI 降順・上限）にする。失敗時は部分結果を捨てる
//! （同 6 節「嘘の成功」）。
//!
//! # 期限・終了
//!
//! 期限は `SCAN_DURATION_MS` だけ（OS 側へ渡して一致させる、同 3 節）。画面離脱は
//! プロセス終了と同義（`FANDHE_PROXY_APP` は 1 プロセス 1 画面）のため、
//! [`stop_shared_scan`] を終了処理の登録表（`fandhe_runtime::teardown`）から呼んでスキャンを止める。
//! 走査が始まる前の待ちには期限がないため、[`stop_shared_scan`] は同期入口の待ち手と、結果がまだ画面へ渡っていない
//! 画面の要求を `Cancelled` で戻し、まだ始まっていない走査を各 OS で取り消す（契約の「待ちを戻す」、#1451）。
//! 再要求は古いセッションを置き換え、古い request_id の結果は照合して捨てる。
//!
//! # Android（#1062）
//!
//! iOS / macOS / Windows と同じ pull 型 [`bridge`] / [`OBSERVED`] を使う。Java 側
//! （`BluetoothLeHelper.requestBleScan`）が `BluetoothLeScanner` を UI スレッド 1 本に集約して
//! 動かし、広告ごとに `nativeOnBleScanResult`、終了時に 1 回 `nativeOnBleScanFinished`
//! を呼ぶ（`crate::android`）。期限は `SCAN_DURATION_MS` を JNI 引数で渡し Java は
//! それをそのまま使う。走査の停止は Activity のライフサイクル（`onPause` / `onDestroy`）で行い、
//! [`stop_shared_scan`] は `BluetoothLeHelper.cancel` で進行中の走査・`onResume` 待ちの開始・要求の追跡を取り消す。
//!
//! # 上記 4 OS 以外
//!
//! `UnsupportedBluetoothLe` を同期で呼び、`Unsupported` を画面へ出す
//! （Web は今は別経路 `fandhe-web-dom`）。
//!
//! # Web（wasm32）
//!
//! 今は本ドライバを通らない（`fandhe-web-dom`）。本 crate の `web.rs` へ移した後（#1511）は、`begin_bluetooth_le` /
//! `poll_bluetooth_le` / `discard_bluetooth_le` と、DOM 出力の画面用の同名の wasm32 版 `ble_scan_effect`
//! （`fandhe_platform_web::Applier` を受け取る）が同じ `bridge` を使う（`contract` の「Web（wasm32）」）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 1 プロセス内の要求と完了の順序、失敗を成功と見せないこと、スキャンの停止。
//! 守らない: 複数プロセスが同時にスキャンした場合の結果差、OS が広告を間引く影響、
//! 許可ダイアログの回答待ち（期限なし。終了か別スレッドの [`stop_shared_scan`] で戻る）。
//! 周辺機器の名前・識別子はログへ出さない（security.md A09）。

use std::collections::HashMap;
use std::sync::Mutex;

use crate::contract::BluetoothLe;
use crate::contract::{BleDevice, normalize_scan};
use crate::error::BluetoothLeError;
use fandhe_core::screens::ble_scan::{BleRow, ScanError};
use fandhe_core::screens::ble_scan::{BleScanState, finish_scan, mark_scanning, take_request};

use fandhe_runtime::CompletionSender;

const FEATURE: &str = "bluetooth_le";

/// 契約の `Result<Vec<BleDevice>, BluetoothLeError>` を画面用へ写す（種別は 1 対 1、
/// その他は `Display` 文言のみ。内部構造は出さない、security.md A09）。
pub(crate) fn to_core(
    result: Result<Vec<BleDevice>, BluetoothLeError>,
) -> Result<Vec<BleRow>, ScanError> {
    match result {
        Ok(devices) => Ok(devices
            .into_iter()
            .map(|d| BleRow {
                id: d.id,
                name: d.name,
                rssi_dbm: d.rssi_dbm,
            })
            .collect()),
        Err(BluetoothLeError::Disabled(_)) => Err(ScanError::Disabled),
        Err(BluetoothLeError::PermissionDenied(_)) => Err(ScanError::PermissionDenied),
        Err(BluetoothLeError::Unsupported(_)) => Err(ScanError::Unsupported),
        Err(BluetoothLeError::Cancelled(_)) => Err(ScanError::Cancelled),
        Err(other) => Err(ScanError::Other(other.to_string())),
    }
}

/// `.m` 側の完了コード → 契約のエラー（SSOT。`.m` 側で二重に写像しない）。
/// 0（成功）は呼び出し側が分岐する。
///
/// | code | 意味 | 写像 |
/// |---|---|---|
/// | 1 | Bluetooth オフ | `Disabled` |
/// | 2 | 権限拒否 | `PermissionDenied` |
/// | 3 | 非対応 | `Unsupported` |
/// | それ以外 | 内部エラー・未知 | `Internal` |
#[cfg_attr(not(any(target_os = "ios", target_os = "macos")), allow(dead_code))]
pub(crate) fn error_from_apple_code(code: i32) -> BluetoothLeError {
    match code {
        1 => BluetoothLeError::Disabled(FEATURE),
        2 => BluetoothLeError::PermissionDenied(FEATURE),
        3 => BluetoothLeError::Unsupported(FEATURE),
        _ => BluetoothLeError::Internal("bluetooth_le outcome"),
    }
}

/// CoreBluetooth / Android `ScanResult.getRssi()` の RSSI → dBm（Android の
/// 「取得不能」番兵も同じ 127 で、Java は生値をそのまま渡す）。`.m` は取れないとき番兵 127 を渡す
/// （CoreBluetooth 自身も 127 を「取得不能」に使う）。実際の値域（負の dBm）と衝突
/// しないので `None` に写す（`device-bridge-contracts.md` 8 節）。`i16` に収まらない
/// 値も `None`。
#[cfg_attr(
    not(any(target_os = "ios", target_os = "macos", target_os = "android")),
    allow(dead_code)
)]
pub(crate) fn rssi_from_apple(raw: i32) -> Option<i16> {
    if raw == 127 {
        return None;
    }
    i16::try_from(raw).ok()
}

/// Android `MainActivity` の BLE 完了コード → 契約のエラー（SSOT。Java 側で二重に
/// 写像しない）。0（成功）は呼び出し側が分岐する。
///
/// | code | 意味 | 写像 |
/// |---|---|---|
/// | 1 | Bluetooth オフ | `Disabled` |
/// | 2 | 権限拒否 | `PermissionDenied` |
/// | 3 | 非搭載・LE 非対応 | `Unsupported` |
/// | 5 | 中断（`onPause` / `onDestroy` / 非前景での開始） | `Internal` |
/// | 6 | 位置情報サービスがオフ（API 30 以下、0 台成功への化けを防ぐ） | `Internal` |
/// | それ以外（4 含む） | 内部エラー・未知 | `Internal` |
///
/// 6 を `Disabled` にしないのは、画面が「Bluetooth がオフです」と原因を取り違えるため。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn error_from_android_code(code: i32) -> BluetoothLeError {
    match code {
        1 => BluetoothLeError::Disabled(FEATURE),
        2 => BluetoothLeError::PermissionDenied(FEATURE),
        3 => BluetoothLeError::Unsupported(FEATURE),
        5 => BluetoothLeError::Internal("bluetooth_le interrupted"),
        6 => BluetoothLeError::Internal("bluetooth_le location off"),
        _ => BluetoothLeError::Internal("bluetooth_le outcome"),
    }
}

/// Windows `BluetoothError` の生コード → 契約のエラー。
///
/// | code | 意味 | 写像 |
/// |---|---|---|
/// | 1 | `RadioNotAvailable` | `Disabled` |
/// | 5 | `DisabledByPolicy` | `PermissionDenied` |
/// | 7 | `DisabledByUser` | `PermissionDenied` |
/// | 8 | `ConsentRequired` | `PermissionDenied` |
/// | 6 | `NotSupported` | `Unsupported` |
/// | 9 | `TransportNotSupported` | `Unsupported` |
/// | それ以外 | `ResourceInUse` / `OtherError` / 未知 | `Internal` |
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn error_from_bluetooth_error(code: i32) -> BluetoothLeError {
    match code {
        1 => BluetoothLeError::Disabled(FEATURE),
        5 | 7 | 8 => BluetoothLeError::PermissionDenied(FEATURE),
        6 | 9 => BluetoothLeError::Unsupported(FEATURE),
        _ => BluetoothLeError::Internal("bluetooth_le outcome"),
    }
}

/// 観測バッファ。request_id ごとに作り直し、照合と取り出しを同じロックで行う。
/// HashMap にするのは、Windows が広告パケットごとに通知してくるため Vec だと
/// 際限なく伸びるから。
pub(crate) struct Observer {
    inner: Mutex<Option<(u64, HashMap<String, BleDevice>)>>,
}

impl Observer {
    pub(crate) const fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(u64, HashMap<String, BleDevice>)>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 新しい要求の観測を始める（前の要求のバッファは捨てる）。
    #[cfg_attr(
        not(any(
            target_os = "ios",
            target_os = "macos",
            target_os = "windows",
            target_os = "android"
        )),
        allow(dead_code)
    )]
    pub(crate) fn begin(&self, request_id: u64) {
        *self.lock() = Some((request_id, HashMap::new()));
    }

    /// 広告 1 件を足す。現在の要求のときだけ。同一 id の合流規則は
    /// `normalize_scan` を再利用する（規則を二重に書かない）。
    #[cfg_attr(
        not(any(
            target_os = "ios",
            target_os = "macos",
            target_os = "windows",
            target_os = "android"
        )),
        allow(dead_code)
    )]
    pub(crate) fn observe(&self, request_id: u64, device: BleDevice) {
        let mut guard = self.lock();
        let Some((id, map)) = guard.as_mut() else {
            return;
        };
        if *id != request_id {
            return;
        }
        let merged = match map.remove(&device.id) {
            Some(prev) => normalize_scan([prev, device]).remove(0),
            None => device,
        };
        map.insert(merged.id.clone(), merged);
    }

    /// 現在の要求の結果を確定して取り出す。要求が古い（置き換え・停止済み）なら
    /// `None`。成功は契約の形、失敗は部分結果を捨てて `Err`。
    pub(crate) fn finish(
        &self,
        request_id: u64,
        result: Result<(), BluetoothLeError>,
    ) -> Option<Result<Vec<BleDevice>, BluetoothLeError>> {
        let mut guard = self.lock();
        if guard.as_ref().is_none_or(|(id, _)| *id != request_id) {
            return None;
        }
        let (_, map) = guard.take()?;
        drop(guard);
        Some(result.map(|()| normalize_scan(map.into_values())))
    }

    /// バッファを空にする（終了時）。
    pub(crate) fn clear(&self) {
        *self.lock() = None;
    }
}

/// iOS / macOS / Windows / Android 共通の観測バッファ（OS 側コールバックが書く）。
pub(crate) static OBSERVED: Observer = Observer::new();

/// OS 側の完了通知。バッファを確定して [`bridge`] へ置く（古い要求は捨てる）。
#[cfg_attr(
    not(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    )),
    allow(dead_code)
)]
pub(crate) fn finish(request_id: u64, result: Result<(), BluetoothLeError>) {
    if let Some(r) = OBSERVED.finish(request_id, result) {
        // 画面を介さない同期入口（[`NativeBluetoothLe`]）の待ち手がいれば、生の結果をそちらへ渡す。
        if let Some(tx) = take_waiter(request_id) {
            let _ = tx.send(r);
            bridge::SLOT.clear(request_id);
        } else {
            bridge::deliver(request_id, r);
        }
    }
}

type WaiterTx = std::sync::mpsc::Sender<Result<Vec<BleDevice>, BluetoothLeError>>;

/// 同期入口の待ち手（要求は 1 本だけ。新しい要求は古い待ち手を捨てて置き換える）。
static WAITER: Mutex<Option<(u64, WaiterTx)>> = Mutex::new(None);

/// 待ち手を捨てる（`Sender` の drop で同期入口の `recv` が `Err` で戻り `Cancelled` になる）。
/// 画面側の新しい要求・Activity 再生成・終了で、古い要求の完了が届かなくなるときに呼ぶ。
fn drop_waiter() {
    drop(WAITER.lock().unwrap_or_else(|e| e.into_inner()).take());
}

fn take_waiter(request_id: u64) -> Option<WaiterTx> {
    let mut g = WAITER.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|(id, _)| *id == request_id) {
        g.take().map(|(_, tx)| tx)
    } else {
        None
    }
}

/// 画面側の要求の持ち主印。同期入口の要求が [`bridge::SLOT`] を置き換えたとき、画面を `Scanning` のまま止めず
/// キャンセルで完了させるため、自分の分の id だけを追う。
#[cfg(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
))]
static SCREEN_OWNER: fandhe_runtime::request_slot::SlotOwner =
    fandhe_runtime::request_slot::SlotOwner::new();

/// 要求登録から OS への開始依頼までの直列化ロック（[`start_native_scan`]）。停止・再生成の状態の無効化
/// （待ち手・観測・要求の追跡）も同じロックの内側で行い、停止と並行する新しい要求の登録を巻き込まない。
static START: Mutex<()> = Mutex::new(());

/// OS へスキャンの開始を依頼する（画面の effect と同期入口で共通）。依頼自体の失敗は [`finish`] へ流す。
#[cfg(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
))]
fn start_native_scan(waiter: Option<WaiterTx>) {
    use std::time::Duration;
    // 採番・待ち手の登録・OS への開始依頼を 1 本に直列化する（並行呼び出しで開始順が逆転し、
    // 古い開始依頼が新しい要求の観測を置き換えるのを防ぐ。OS コールバックはこのロックを取らない）。
    let _guard = START.lock().unwrap_or_else(|e| e.into_inner());
    let request_id = bridge::begin();
    match waiter {
        Some(tx) => *WAITER.lock().unwrap_or_else(|e| e.into_inner()) = Some((request_id, tx)),
        None => SCREEN_OWNER.adopt(request_id),
    }
    OBSERVED.begin(request_id);
    let duration = Duration::from_millis(crate::contract::SCAN_DURATION_MS);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    if !crate::apple::present(request_id, duration) {
        // 依頼自体が同期的に失敗した（コールバックは二度と来ない）。
        finish(
            request_id,
            Err(BluetoothLeError::Internal("bluetooth_le present")),
        );
    }
    #[cfg(target_os = "windows")]
    if let Err(e) = crate::windows::present(request_id, duration) {
        finish(request_id, Err(e));
    }
    #[cfg(target_os = "android")]
    if !crate::android::request_ble_scan(request_id, duration.as_millis() as i32) {
        finish(
            request_id,
            Err(BluetoothLeError::Internal("bluetooth_le present")),
        );
    }
}

/// 画面を介さない同期入口（iOS・macOS・Windows・Android）。`scan` は結果が届くまで呼び出しスレッドを塞ぐため、
/// UI スレッドから呼ばない。期限は実装側の [`SCAN_DURATION_MS`](crate::contract::SCAN_DURATION_MS) だけで、
/// 権限ダイアログの回答待ちを含め呼び出し側では別の期限を持たない。画面側の新しい要求・Activity 再生成・
/// [`stop_shared_scan`] で待ち手が捨てられたら `Cancelled` で戻る。走査が始まる前に戻れなくなった呼び出し側は、
/// 別スレッドから [`stop_shared_scan`] を呼んで戻す（契約の「待ちを戻す」）。
#[cfg(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
))]
pub struct NativeBluetoothLe;

#[cfg(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
))]
impl BluetoothLe for NativeBluetoothLe {
    fn scan(&self) -> Result<Vec<BleDevice>, BluetoothLeError> {
        register_teardown();
        let (tx, rx) = std::sync::mpsc::channel();
        start_native_scan(Some(tx));
        // 期限は掛けない（契約の「呼び出し側で別の期限を持たない」）。走査が始まった後は各 OS の
        // `SCAN_DURATION_MS` のタイマーが完了させるが、始まる前（権限ダイアログの回答待ち等）は OS の完了が来る保証がない。
        // 置き換え・再生成・`stop_shared_scan` で待ち手が捨てられたら `Sender` の drop で `Err` が返り、`Cancelled` で戻る。
        rx.recv()
            .unwrap_or(Err(BluetoothLeError::Cancelled("bluetooth_le")))
    }
}

/// OS からのコールバックとの橋渡し（pull 型、`RequestSlot` の facade）。
#[cfg_attr(
    not(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    )),
    allow(dead_code)
)]
pub(crate) mod bridge {
    use crate::contract::BleDevice;
    use crate::error::BluetoothLeError;
    use fandhe_core::screens::ble_scan::{BleRow, ScanError};

    use fandhe_runtime::request_slot::RequestSlot;

    pub(crate) type Outcome = Result<Vec<BleRow>, ScanError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    pub(crate) fn begin() -> u64 {
        super::drop_waiter();
        SLOT.begin()
    }

    /// `request_id` 不一致・既に結果ありは捨てて `false`。
    pub(crate) fn deliver(
        request_id: u64,
        result: Result<Vec<BleDevice>, BluetoothLeError>,
    ) -> bool {
        SLOT.deliver(request_id, crate::to_core(result))
    }
}

/// iOS / macOS / Windows / Android の effect ドライバ本体（`fandhe-cap-biometric-auth` の `driver.rs::drive_callback`
/// と同型）。
#[cfg(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
))]
fn drive_callback(state: &BleScanState, sender: &CompletionSender<BleScanState>) {
    use fandhe_core::screens::ble_scan::ScanPhase;

    if take_request(state).is_some() {
        let _ = sender.send(Box::new(mark_scanning));

        start_native_scan(None);
        return;
    }

    if state.phase != ScanPhase::Scanning {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &SCREEN_OWNER,
        sender,
        |_request_id| {},
        move |s: &mut BleScanState, outcome| {
            // 反映できる状態か確かめてから `finish_scan` し、反映できたときだけ
            // `true` を返す（`RequestSlot` 側がそれを見て `clear` する）。
            if s.phase != ScanPhase::Idle {
                finish_scan(s, generation, outcome);
                true
            } else {
                false
            }
        },
        // 同期入口・Activity 再生成で自分の要求が置き換わった／失われた。処理中のまま止めない。
        move |s: &mut BleScanState| {
            if s.phase != ScanPhase::Idle {
                finish_scan(
                    s,
                    generation,
                    Err(fandhe_core::screens::ble_scan::ScanError::Cancelled),
                );
            }
        },
    );
}

/// 上記 4 OS 以外向け: `BluetoothLe` トレイト経由の同期呼び出し。
#[cfg(not(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
)))]
fn drive(state: &BleScanState, sender: &CompletionSender<BleScanState>, ble: &dyn BluetoothLe) {
    let Some(request) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_scanning));
    let outcome = to_core(ble.scan());
    let generation = request.generation;
    let _ = sender.send(Box::new(move |s: &mut BleScanState| {
        finish_scan(s, generation, outcome);
    }));
}

/// 画面の状態型に依存しない入口。対応 4 OS は結果が届くまで塞ぐ同期実装（[`NativeBluetoothLe`]）、それ以外は
/// `Unsupported` 固定（Web は今は別経路 `fandhe-web-dom`。移した後も wasm32 は `Unsupported` で、begin / poll を使う）。
pub fn platform_bluetooth_le() -> Box<dyn BluetoothLe> {
    register_teardown();
    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    return Box::new(NativeBluetoothLe);
    #[cfg(not(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    )))]
    Box::new(crate::contract::UnsupportedBluetoothLe)
}

/// `registry.rs` の `effect` 区画から `ble_scan` 画面用に配線される effect ドライバ。
pub fn ble_scan_effect(state: &BleScanState, sender: &CompletionSender<BleScanState>) {
    register_teardown();
    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    drive_callback(state, sender);
    #[cfg(not(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    )))]
    drive(state, sender, &crate::contract::UnsupportedBluetoothLe);
}

/// Activity 再生成時に旧要求の保留を捨てる（登録表（`fandhe_runtime::teardown`）から呼ばれる。
/// Java 側の追跡は Activity インスタンスのフィールドで、再生成で一緒に消える）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    let _guard = START.lock().unwrap_or_else(|e| e.into_inner());
    drop_waiter();
    bridge::SLOT.reset();
    OBSERVED.clear();
}

/// 進行中のスキャンとまだ始まっていない走査を取り消し、同期入口（`NativeBluetoothLe::scan`）の待ちと、結果がまだ画面へ
/// 渡っていない画面の要求を `Cancelled` で戻す（OS の完了を待たない、契約の「待ちを戻す」、#1451）。画面が結果を
/// 受け取った後なら、画面には実際の結果が出る。アプリ終了時に終了処理の登録表（`fandhe_runtime::teardown`）から
/// 呼ばれるほか、走査が始まる前の待ちから戻れなくなった呼び出し側が別スレッドから呼ぶ。止めた要求の完了が後から届いても、
/// 観測バッファと受け口から消してあるため id の照合で捨てられる。Android は `BluetoothLeHelper.cancel` が走査・
/// `onResume` 待ちの開始・要求の追跡を取り消すので、権限ダイアログの後に許可されても古い要求の走査は始まらない。
///
/// OS 側コールバックが取るロック（観測バッファ・待ち手・受け口）は握ったまま OS の停止を呼ばない
/// （`device-bridge-contracts.md` 11 節）。無効化も OS 側の停止も [`START`] の内側で行う。iOS / macOS の停止は専用キューへの同期ディスパッチで
/// main を使わず、そのキューのコールバックも `START` を取らないためデッドロックしない。Windows の停止は
/// 送信のみ。Android の取り消しは UI スレッドへ積むだけで Rust へ同期でコールバックしない（後に来る開始依頼と同じ
/// キューに積むので、取り消しが次の要求を消さない）。いずれも利用者コードは走らない（待ち手の通知は別スレッドの `recv` が起こされるだけ）。
pub fn stop_shared_scan() {
    let _guard = START.lock().unwrap_or_else(|e| e.into_inner());
    drop_waiter();
    // 画面の要求も捨てる。結果がまだ画面へ渡っていなければ、画面の effect は自分の id を見失い
    // （`poll_and_finish_owned` の `on_lost`）、`Cancelled` で終わる。
    bridge::SLOT.reset();
    OBSERVED.clear();
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    crate::apple::stop();
    #[cfg(target_os = "android")]
    crate::android::cancel_ble_scan();
    // ponytail: Windows のワーカーがアダプタの取得（`.get()`）や `Stopped` の待ちで詰まっていると、停止の合図は `.get()` が
    // 戻るまで処理されない。新しいワーカーも同じ原因で詰まりうるが、そのつど `stop_shared_scan` で戻れる。
    // 詰まりの報告が出たら、WinRT の完了をコールバックで受ける形（`SetCompleted`）へ直す。
    #[cfg(target_os = "windows")]
    crate::windows::stop_shared();
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t =
        fandhe_runtime::teardown::Teardown::new("bluetooth-le").on_exit(crate::stop_shared_scan);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 共有の static（`START`・`WAITER`・`bridge::SLOT`）を触るテストを直列にする。
    static SHARED: Mutex<()> = Mutex::new(());

    /// 停止が [`START`] の外で無効化すると、停止の途中で登録された新しい要求の待ち手と観測を消す。
    /// `START` を保持した側が新しい要求を登録済みの状態で停止を並行させ、停止が解放を待つなら、
    /// 新しい要求の完了は待ち手へ届く。
    #[test]
    fn stop_does_not_invalidate_request_registered_before_it_acquires_start() {
        let _shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        let start = START.lock().unwrap_or_else(|e| e.into_inner());
        let id = bridge::begin();
        *WAITER.lock().unwrap() = Some((id, tx));
        OBSERVED.begin(id);
        let stopper = std::thread::spawn(stop_shared_scan);
        std::thread::sleep(std::time::Duration::from_millis(200));
        finish(id, Ok(()));
        assert!(
            matches!(rx.try_recv(), Ok(Ok(_))),
            "停止が START の外で新しい要求を無効化した"
        );
        drop(start);
        stopper.join().unwrap();
    }

    /// 走査が始まる前で OS の完了が来ない要求も、`stop_shared_scan` で同期入口の待ち手と画面の要求の両方が戻る。
    /// 受け口を空けないと、画面は自分の id を見失わず `Scanning` のまま残る（#1451）。
    #[test]
    fn stop_releases_waiter_and_screen_request_without_os_completion() {
        let _shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter_id = {
            let _start = START.lock().unwrap_or_else(|e| e.into_inner());
            let id = bridge::begin();
            *WAITER.lock().unwrap() = Some((id, tx));
            OBSERVED.begin(id);
            id
        };
        stop_shared_scan();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "停止で同期入口の待ち手が戻らない"
        );

        let screen_id = {
            let _start = START.lock().unwrap_or_else(|e| e.into_inner());
            let id = bridge::begin();
            OBSERVED.begin(id);
            id
        };
        assert_ne!(waiter_id, screen_id);
        stop_shared_scan();
        assert!(
            bridge::SLOT.snapshot_of(screen_id).is_none(),
            "停止の後も画面の要求が受け口に残っている"
        );
        // 止めた要求の完了が後から届いても受け口へ戻らない。
        finish(screen_id, Ok(()));
        assert!(bridge::SLOT.snapshot_of(screen_id).is_none());
    }

    /// 停止の直後に始めた新しい要求へ、止めた要求の広告・完了が混ざらない。
    #[test]
    fn stale_completion_after_stop_does_not_leak_into_next_request() {
        let _shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        let old_id = {
            let _start = START.lock().unwrap_or_else(|e| e.into_inner());
            let id = bridge::begin();
            OBSERVED.begin(id);
            id
        };
        stop_shared_scan();
        let new_id = {
            let _start = START.lock().unwrap_or_else(|e| e.into_inner());
            let id = bridge::begin();
            OBSERVED.begin(id);
            id
        };
        OBSERVED.observe(old_id, dev("old", None, Some(-10)));
        finish(old_id, Err(BluetoothLeError::Disabled("x")));
        assert_eq!(
            bridge::SLOT.snapshot_of(new_id),
            Some(None),
            "止めた要求の完了が新しい要求を確定させた"
        );
        OBSERVED.observe(new_id, dev("new", None, Some(-50)));
        finish(new_id, Ok(()));
        let rows = bridge::SLOT.snapshot_of(new_id).flatten();
        assert!(
            matches!(&rows, Some(Ok(r)) if r.len() == 1 && r[0].id == "new"),
            "止めた要求の広告が混ざった: {rows:?}"
        );
        bridge::SLOT.clear(new_id);
    }

    fn dev(id: &str, name: Option<&str>, rssi: Option<i16>) -> BleDevice {
        BleDevice {
            id: id.into(),
            name: name.map(Into::into),
            rssi_dbm: rssi,
        }
    }

    #[test]
    fn to_core_maps_each_error_kind_distinctly() {
        assert_eq!(
            to_core(Err(BluetoothLeError::Disabled("x"))),
            Err(ScanError::Disabled)
        );
        assert_eq!(
            to_core(Err(BluetoothLeError::PermissionDenied("x"))),
            Err(ScanError::PermissionDenied)
        );
        assert_eq!(
            to_core(Err(BluetoothLeError::Unsupported("x"))),
            Err(ScanError::Unsupported)
        );
        assert_eq!(
            to_core(Err(BluetoothLeError::Cancelled("x"))),
            Err(ScanError::Cancelled)
        );
        assert!(matches!(
            to_core(Err(BluetoothLeError::Internal("x"))),
            Err(ScanError::Other(_))
        ));
        assert_eq!(to_core(Ok(vec![])), Ok(vec![]));
    }

    #[test]
    fn apple_code_table() {
        assert!(matches!(
            error_from_apple_code(1),
            BluetoothLeError::Disabled(_)
        ));
        assert!(matches!(
            error_from_apple_code(2),
            BluetoothLeError::PermissionDenied(_)
        ));
        assert!(matches!(
            error_from_apple_code(3),
            BluetoothLeError::Unsupported(_)
        ));
        assert!(matches!(
            error_from_apple_code(4),
            BluetoothLeError::Internal(_)
        ));
        assert!(matches!(
            error_from_apple_code(99),
            BluetoothLeError::Internal(_)
        ));
    }

    #[test]
    fn android_code_table() {
        assert!(matches!(
            error_from_android_code(1),
            BluetoothLeError::Disabled(_)
        ));
        assert!(matches!(
            error_from_android_code(2),
            BluetoothLeError::PermissionDenied(_)
        ));
        assert!(matches!(
            error_from_android_code(3),
            BluetoothLeError::Unsupported(_)
        ));
        for c in [4, 5, 6, 99] {
            assert!(matches!(
                error_from_android_code(c),
                BluetoothLeError::Internal(_)
            ));
        }
    }

    #[test]
    fn rssi_sentinel_is_none() {
        assert_eq!(rssi_from_apple(127), None);
        assert_eq!(rssi_from_apple(-60), Some(-60));
        assert_eq!(rssi_from_apple(100_000), None);
    }

    #[test]
    fn bluetooth_error_table() {
        assert!(matches!(
            error_from_bluetooth_error(1),
            BluetoothLeError::Disabled(_)
        ));
        for c in [5, 7, 8] {
            assert!(matches!(
                error_from_bluetooth_error(c),
                BluetoothLeError::PermissionDenied(_)
            ));
        }
        for c in [6, 9] {
            assert!(matches!(
                error_from_bluetooth_error(c),
                BluetoothLeError::Unsupported(_)
            ));
        }
        for c in [2, 3, 4, 99] {
            assert!(matches!(
                error_from_bluetooth_error(c),
                BluetoothLeError::Internal(_)
            ));
        }
    }

    #[test]
    fn observer_merges_and_sorts_by_rssi() {
        let o = Observer::new();
        o.begin(1);
        o.observe(1, dev("a", Some("A"), Some(-80)));
        o.observe(1, dev("b", None, Some(-40)));
        o.observe(1, dev("a", None, Some(-60)));
        let out = o.finish(1, Ok(())).unwrap().unwrap();
        assert_eq!(
            out,
            vec![dev("b", None, Some(-40)), dev("a", Some("A"), Some(-60))]
        );
    }

    #[test]
    fn observer_failure_drops_partial_result() {
        let o = Observer::new();
        o.begin(1);
        o.observe(1, dev("a", None, Some(-50)));
        let r = o.finish(1, Err(BluetoothLeError::Disabled("x"))).unwrap();
        assert!(matches!(r, Err(BluetoothLeError::Disabled(_))));
    }

    #[test]
    fn observer_ignores_stale_request_ids() {
        let o = Observer::new();
        o.begin(2);
        o.observe(1, dev("old", None, Some(-10)));
        assert!(o.finish(1, Ok(())).is_none());
        let out = o.finish(2, Ok(())).unwrap().unwrap();
        assert!(out.is_empty());
        // 確定後の finish は 2 回目を返さない。
        assert!(o.finish(2, Ok(())).is_none());
    }

    #[cfg(not(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    )))]
    #[test]
    fn unsupported_os_shows_unsupported_not_empty() {
        use fandhe_core::screens::ble_scan::{ScanPhase, start_scan};

        /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
        struct NoopWaker;
        impl fandhe_runtime::RepaintWaker for NoopWaker {
            fn wake(&self) {}
            fn wake_after(&self, _delay: std::time::Duration) {}
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let sender = fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        let mut state = BleScanState::default();
        start_scan(&mut state);
        ble_scan_effect(&state, &sender);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state.phase, ScanPhase::Idle);
        assert_eq!(
            state.error,
            fandhe_core::screens::ble_scan::UNSUPPORTED_ERROR
        );
        assert!(state.rows.is_empty());
    }
}

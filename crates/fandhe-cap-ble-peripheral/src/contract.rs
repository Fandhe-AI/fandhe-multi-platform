//! BLE の周辺機器役（自分がアドバタイズし、読み取り専用の特性 1 つを持つ GATT サーバーになる）の抽象
//! （Phase 11 の拡充ループ、親 #164、Issue #778）。
//!
//! 範囲は固定のサービス UUID 1 つと読み取り専用の特性 1 つ（固定の短い文字列を返す）の登録、
//! ローカル名とサービス UUID のアドバタイズ、読み取り要求の通知だけ。書き込み・通知（購読）・
//! ペアリング・背景でのアドバタイズは扱わない。UUID・名前・値は各 OS 実装へ定数で渡し、
//! 利用者・ネットワークから受け取らない。本 crate の effect ドライバ（`driver.rs`）が本 trait を呼び、
//! 事象は [`OnEvent`] 経由で画面へ反映される。macOS は CoreBluetooth `CBPeripheralManager`
//! （Issue #778）。iOS は同じ `.m` を共用するが、背景遷移の扱いを含め b-ios（#779）で委譲する。
//! Windows は WinRT `GattServiceProvider`（Issue #1101）。次の違いだけが macOS・iOS と異なり、
//! 契約の 7 区分と守る範囲は同じ。(1) ローカル名を指定できず、`IsDiscoverable` により OS が端末名を
//! 載せる（画面には「OS が決める」と出す）。(2) 中断（[`EndReason::Interrupted`]）は出さない。
//! (3) OS の状態は `AdvertisementStatusChanged` の status と `BluetoothError` を
//! [`event_from_windows_advertisement_status`] / [`end_reason_from_windows_bluetooth_error`] で写す。
//!
//! Android は `BluetoothLeAdvertiser` と `BluetoothGattServer`（Issue #1122 で契約を置き、実装は #1123）。
//! 次の違いだけが macOS・iOS と異なり、契約の 7 区分と守る範囲は同じ。
//! (1) ローカル名を指定できない。アドバタイズ本体はサービス UUID だけを載せ、端末名は scan response の
//! `setIncludeDeviceName(true)` で載せる（128 bit UUID と flags と独自名では legacy の 31B を超えるため）。
//! 画面には Windows と同じく「OS が決める」と出す。
//! (2) 中断（[`EndReason::Interrupted`]）は `onStop` で資源を解放して出す。iOS の背景遷移と同じ区分で、
//! 自動では再開しない。
//! (3) 開始失敗は `AdvertiseCallback.onStartFailure` の errorCode を
//! [`end_reason_from_android_advertise_error`] で写す。Bluetooth の state（`ACTION_STATE_CHANGED` の
//! TURNING_OFF / OFF）は `BluetoothOff`、実行時許可の拒否は `PermissionDenied`、adapter が null・
//! `getBluetoothLeAdvertiser()` が null・`isMultipleAdvertisementSupported` が false のいずれかは
//! （Bluetooth オフでない場合に限り）`Unsupported` に写す。事象は同じ `CODE_*` で受け、
//! [`event_from_apple_code`] で写す。
//!
//! # 結果の種類（契約表 10）
//!
//! 画面に出す結果は次の 7 種。中断を失敗に、失敗を公開中に畳まない。
//!
//! | 区分 | 起点 |
//! |---|---|
//! | 公開中 | 開始のコールバックが成功を返した（[`PeripheralEvent::Advertising`]） |
//! | 停止（利用者） | [`BlePeripheral::stop_if`] / [`BlePeripheral::stop`] が [`StopOutcome::Stopped`] を返した |
//! | 中断（iOS の背景遷移・Android の `onStop`） | [`EndReason::Interrupted`] |
//! | Bluetooth オフ | [`EndReason::BluetoothOff`] |
//! | 権限拒否 | [`EndReason::PermissionDenied`] |
//! | 非対応 | [`EndReason::Unsupported`]、または非対応 OS の `Err(Unsupported("ble_peripheral"))` |
//! | 失敗 | [`EndReason::Failed`]（サービス登録・開始の失敗、開始後のリセット、未知のコード） |
//!
//! # OS を正にする
//!
//! 公開できるか・許可があるかを事前に問い合わせず、state の通知（`poweredOn` 待ち・
//! `unauthorized`・`poweredOff`・`unsupported`）とサービス登録・アドバタイズ開始のコールバックの
//! 結果を写す。アプリ側に「アドバタイズ中」の記憶を持たない。[`BlePeripheral::start`] の
//! 成功（番号）は依頼を受けたことだけを意味し、公開中とは別。公開後に state が
//! `poweredOn` を外れたら資源を解放して [`PeripheralEvent::Ended`] で確定し、自動で再開しない。
//! 数値コードの写像は本モジュールの純関数が SSOT。未知のコードは失敗に倒し、成功を作らない。
//!
//! # 期限・ポーリング
//!
//! 持たない。許可ダイアログの回答待ちに期限は無く、停止・アプリ終了で止まる（契約表 3・4）。
//!
//! # スレッド
//!
//! 各 OS 実装は受付を専用の直列キュー 1 本に集約する（Apple は dispatch の serial queue で
//! main queue は使わない。Windows は `mpsc` と専用スレッド。Android は `HandlerThread` 1 本で、
//! `AdvertiseCallback`・`BluetoothGattServerCallback`（binder スレッド）・state の broadcast はそのキューへ
//! post する）。そのキュー上で OS の完了を待たない。
//! 完了はコールバックからキューへ積む。`start` は非ブロッキング、`stop_if`・`stop` はキューへの短い同期呼び出しで、
//! 開始手順が途中でも待たず、保留中の OS 操作を取り消して戻る。そのキューの上（通知の中）から呼ばれたら、
//! 積むだけで待たずに [`StopOutcome::Requested`] を返す。呼び出し元は、通知の中でも取るロックを握ったまま
//! `stop_if`・`stop` を呼ばず、通知の中で別のスレッドの `stop_if`・`stop` が戻るのを待たない（契約表 11）。
//!
//! # 開始の番号と未解放の資源
//!
//! `docs/architecture/capability-crate-contract.md` 3.5 節に従う。番号は OS 実装が振り、番号の順にキューへ積む。
//! 解放に失敗した資源は番号が終わった後も覚え、次の `start`・`stop_if`・`stop`（番号は問わない）で回収し直す。
//! 回収できない間の `start` は、番号を返した後に [`EndReason::Failed`] で終わる。
//!
//! # 読み取りの数え方
//!
//! offset 0 の読み取りだけを [`PeripheralEvent::Read`] として 1 件と数える。長い値の続き読み
//! （offset が 0 でない要求）は応答するが数えない。Windows は公開の確定（`Started`）と読み取り要求が
//! OS の別スレッドから届くため、確定する前（[`PeripheralEvent::Advertising`] より前）に応答した読み取りを
//! 捨てず、確定したあとにまとめて数える。Apple は届いた順に数え、[`PeripheralEvent::Advertising`] より
//! 前に [`PeripheralEvent::Read`] が届くことがある。Android も届いた順に数え、offset 0 で
//! `sendResponse` が true を返したものだけを 1 件とする（同様に `Advertising` より前に届きうる）。
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 プロセス内の順序、嘘の成功の禁止（「公開中」は開始のコールバック成功時だけ）、
//! 全終了経路での解放、終わった番号の事象を今の通知先へ渡さないこと、中心役の識別子と読み取りの中身を
//! ログ・画面に出さないこと、開始手順の途中の停止が保留中の OS 操作を取り消して
//! [`StopOutcome::Stopped`] を返すこと、取り消しと競合して後から届いた生成結果を番号で照合して捨てること、
//! Windows で公開が確定する前に応答した読み取りを確定後にまとめて数えること、
//! Android で許可ダイアログ中の `stop`・`onStop` を確定させること、後から届いた許可結果を番号で
//! 照合して捨てること、失敗した段でも GATT server を close すること、解放の例外で `BluetoothOff` を
//! `Failed` に上書きしないこと。
//!
//! 守らない: 他アプリの同時アドバタイズ、OS によるアドバタイズの間隔・中身の変更、
//! 読み取らない接続の検出、複数プロセスでの同時公開、終了処理と重なった読み取りの数え漏れ、
//! `stopAdvertising` 後に OS 側で止まるまでの時間差、取り消しを無視して完了した OS 側の
//! 非同期操作が OS の中で片付くまでの時間差、読み取り要求の到着レート（ATT の往復で上限が決まり、
//! 件数の通知は 1 件ずつキューへ積む）、Apple で公開の確定より先に届いた読み取りの通知順、
//! Android で端末名が長く scan response が `DATA_TOO_LARGE` になる場合（`Failed` になる）、
//! 背景でのアドバタイズ、Android でホストの破棄をまたぐ公開の継続（プロセスごと終わり、資源は OS が解放する。
//! `docs/architecture/android-process-lifecycle.md`）。

use std::sync::Arc;

use crate::error::BlePeripheralError;

/// 固定のサービス UUID（本機能専用に採番した 128 bit）。
pub const SERVICE_UUID: &str = "DB43AF8A-2474-4E87-B6C8-742420170E01";
/// 固定の特性 UUID（読み取り専用）。
pub const CHARACTERISTIC_UUID: &str = "DB43AF8A-2474-4E87-B6C8-742420170E02";
/// アドバタイズするローカル名（短い ASCII）。
pub const LOCAL_NAME: &str = "FandheDemo";
/// 特性が返す固定の値（短い ASCII）。
pub const READ_VALUE: &str = "hello";

/// `.m`・Android の Java が渡す事象コード: 公開中（開始のコールバック成功）。
pub const CODE_ADVERTISING: i32 = 0;
/// `.m` の事象コード: 読み取り 1 件。
pub const CODE_READ: i32 = 1;
/// `.m` の事象コード: Bluetooth オフ。
pub const CODE_BLUETOOTH_OFF: i32 = 2;
/// `.m` の事象コード: 権限拒否。
pub const CODE_PERMISSION_DENIED: i32 = 3;
/// `.m` の事象コード: 非対応。
pub const CODE_UNSUPPORTED: i32 = 4;
/// `.m` の事象コード: 失敗。
pub const CODE_FAILED: i32 = 5;
/// `.m`・Android の Java が渡す事象コード: 中断（iOS の背景遷移・Android の `onStop`）。
pub const CODE_INTERRUPTED: i32 = 6;

/// 公開が終わった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// Bluetooth がオフ。
    BluetoothOff,
    /// 権限拒否。
    PermissionDenied,
    /// この端末・環境が周辺機器役に非対応。
    Unsupported,
    /// 失敗（登録・開始の失敗、開始後のリセット、未知のコード）。
    Failed,
    /// 中断（iOS の背景遷移・Android の `onStop`。失敗とは別の区分）。
    Interrupted,
}

/// OS から届く事象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeripheralEvent {
    /// アドバタイズ開始のコールバックが成功した（公開中）。
    Advertising,
    /// 読み取り要求を 1 件応答した。
    Read,
    /// 公開が終わった（資源は解放済み）。
    Ended(EndReason),
}

/// 事象の通知先。任意のスレッドから呼ばれうるため `Send + Sync`。
/// 停止・置き換えと行き違いになった事象は、後から届くことがある。受け手が捨てる。
pub type OnEvent = Arc<dyn Fn(PeripheralEvent) + Send + Sync>;

/// `stop_if`・`stop` の結果（`Err` 以外）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// 動いていた公開（開始手順の途中を含む）を止めて資源を解放した。
    Stopped,
    /// 動いていなかった、または番号が違った（後始末の経路で失敗にしない）。
    NotRunning,
    /// 停止を依頼した。通知の中から呼んだときだけ返る。解放は確かめていない。
    Requested,
}

const STOP_FAILED: BlePeripheralError = BlePeripheralError::Internal("ble_peripheral stop");

/// `.m` の事象コード → 事象。未知のコードは `Ended(Failed)` に倒し、成功を作らない。
pub fn event_from_apple_code(code: i32) -> PeripheralEvent {
    match code {
        CODE_ADVERTISING => PeripheralEvent::Advertising,
        CODE_READ => PeripheralEvent::Read,
        CODE_BLUETOOTH_OFF => PeripheralEvent::Ended(EndReason::BluetoothOff),
        CODE_PERMISSION_DENIED => PeripheralEvent::Ended(EndReason::PermissionDenied),
        CODE_UNSUPPORTED => PeripheralEvent::Ended(EndReason::Unsupported),
        CODE_INTERRUPTED => PeripheralEvent::Ended(EndReason::Interrupted),
        // CODE_FAILED と未知のコード。
        _ => PeripheralEvent::Ended(EndReason::Failed),
    }
}

/// Android `AdvertiseCallback.onStartFailure` の errorCode → 公開が終わった理由。値は AOSP の
/// `AdvertiseCallback` の定数（SUCCESS=0・DATA_TOO_LARGE=1・TOO_MANY_ADVERTISERS=2・ALREADY_STARTED=3・
/// INTERNAL_ERROR=4・FEATURE_UNSUPPORTED=5）。FEATURE_UNSUPPORTED だけ `Unsupported`。
/// ほかは未知の値を含め `Failed` に倒し、成功を作らない。
pub fn end_reason_from_android_advertise_error(code: i32) -> EndReason {
    match code {
        5 => EndReason::Unsupported,
        _ => EndReason::Failed,
    }
}

/// WinRT `BluetoothError` の値 → 公開が終わった理由（Windows）。数値の対応は
/// `bluetooth_le::error_from_bluetooth_error` と揃える。Success(0) と未知の値は `Failed` に倒し、
/// 成功を作らない。
pub fn end_reason_from_windows_bluetooth_error(code: i32) -> EndReason {
    match code {
        // RadioNotAvailable
        1 => EndReason::BluetoothOff,
        // DisabledByPolicy / DisabledByUser / ConsentRequired
        5 | 7 | 8 => EndReason::PermissionDenied,
        // NotSupported / TransportNotSupported
        6 | 9 => EndReason::Unsupported,
        _ => EndReason::Failed,
    }
}

/// WinRT `GattServiceProviderAdvertisementStatus`（`status`）と `BluetoothError`（`error`）→ 事象
/// （Windows）。`None` は「まだ何も言えない」（Created）。Started と
/// StartedWithoutAllAdvertisementData は公開中（後者は OS が載せる中身を削っただけで、
/// 公開は始まっている）。Stopped / Aborted は `error` で理由を区分し、Success でも成功にしない。
pub fn event_from_windows_advertisement_status(status: i32, error: i32) -> Option<PeripheralEvent> {
    match status {
        // Created
        0 => None,
        // Started / StartedWithoutAllAdvertisementData
        2 | 4 => Some(PeripheralEvent::Advertising),
        // Stopped / Aborted
        1 | 3 => Some(PeripheralEvent::Ended(
            end_reason_from_windows_bluetooth_error(error),
        )),
        _ => Some(PeripheralEvent::Ended(EndReason::Failed)),
    }
}

/// `.m`・Android の Java の停止の戻り値（0 が停止、1 が未起動、3 が依頼だけ）→ 結果。それ以外は失敗。
pub fn stop_outcome_from_apple(code: i32) -> Result<StopOutcome, BlePeripheralError> {
    match code {
        0 => Ok(StopOutcome::Stopped),
        1 => Ok(StopOutcome::NotRunning),
        3 => Ok(StopOutcome::Requested),
        _ => Err(STOP_FAILED),
    }
}

/// 周辺機器役の OS 実装が満たす契約。詳細はモジュール doc。
pub trait BlePeripheral: Send + Sync {
    /// 公開を依頼し、開始の番号を返す。事象は `on_event` へ流す。番号は増え続け、使い回さない。
    /// 進行中の公開があれば完了通知なしで置き換える。失敗したら前の公開には触れない。
    fn start(&self, on_event: OnEvent) -> Result<u64, BlePeripheralError>;

    /// `number` の公開が動いているときだけ止めて資源を解放する。完了の事象は流さない（戻り値が結果）。
    fn stop_if(&self, number: u64) -> Result<StopOutcome, BlePeripheralError>;

    /// 誰が始めた公開でも止めて資源を解放する。ほかは [`stop_if`](Self::stop_if) と同じ。
    fn stop(&self) -> Result<StopOutcome, BlePeripheralError>;
}

/// 非対応 OS 用。`start` は `Unsupported`、`stop_if`・`stop` は後始末のため `NotRunning`。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedBlePeripheral;

impl BlePeripheral for UnsupportedBlePeripheral {
    fn start(&self, _on_event: OnEvent) -> Result<u64, BlePeripheralError> {
        Err(BlePeripheralError::Unsupported)
    }

    fn stop_if(&self, _number: u64) -> Result<StopOutcome, BlePeripheralError> {
        Ok(StopOutcome::NotRunning)
    }

    fn stop(&self) -> Result<StopOutcome, BlePeripheralError> {
        Ok(StopOutcome::NotRunning)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_advertise_error_codes_map() {
        assert_eq!(
            end_reason_from_android_advertise_error(5),
            EndReason::Unsupported
        );
        for code in [0, 1, 2, 3, 4, 6, -1, i32::MIN, i32::MAX] {
            assert_eq!(
                end_reason_from_android_advertise_error(code),
                EndReason::Failed,
                "{code}"
            );
        }
    }

    #[test]
    fn known_codes_map() {
        assert_eq!(event_from_apple_code(0), PeripheralEvent::Advertising);
        assert_eq!(event_from_apple_code(1), PeripheralEvent::Read);
        assert_eq!(
            event_from_apple_code(2),
            PeripheralEvent::Ended(EndReason::BluetoothOff)
        );
        assert_eq!(
            event_from_apple_code(3),
            PeripheralEvent::Ended(EndReason::PermissionDenied)
        );
        assert_eq!(
            event_from_apple_code(4),
            PeripheralEvent::Ended(EndReason::Unsupported)
        );
        assert_eq!(
            event_from_apple_code(5),
            PeripheralEvent::Ended(EndReason::Failed)
        );
        assert_eq!(
            event_from_apple_code(6),
            PeripheralEvent::Ended(EndReason::Interrupted)
        );
    }

    #[test]
    fn unknown_codes_fail_and_never_succeed() {
        for code in [-1, 7, 99, i32::MIN, i32::MAX] {
            assert_eq!(
                event_from_apple_code(code),
                PeripheralEvent::Ended(EndReason::Failed)
            );
        }
    }

    #[test]
    fn stop_mapping() {
        assert!(matches!(
            stop_outcome_from_apple(0),
            Ok(StopOutcome::Stopped)
        ));
        assert!(matches!(
            stop_outcome_from_apple(1),
            Ok(StopOutcome::NotRunning)
        ));
        assert!(matches!(
            stop_outcome_from_apple(3),
            Ok(StopOutcome::Requested)
        ));
        for code in [-1, 2, 99, i32::MIN, i32::MAX] {
            assert!(matches!(
                stop_outcome_from_apple(code),
                Err(BlePeripheralError::Internal("ble_peripheral stop"))
            ));
        }
    }

    #[test]
    fn windows_error_codes_map() {
        use EndReason::*;
        assert_eq!(end_reason_from_windows_bluetooth_error(1), BluetoothOff);
        for c in [5, 7, 8] {
            assert_eq!(end_reason_from_windows_bluetooth_error(c), PermissionDenied);
        }
        for c in [6, 9] {
            assert_eq!(end_reason_from_windows_bluetooth_error(c), Unsupported);
        }
        for c in [0, 2, 3, 4, 10, -1, i32::MAX] {
            assert_eq!(end_reason_from_windows_bluetooth_error(c), Failed);
        }
    }

    #[test]
    fn windows_status_maps_and_never_fakes_success() {
        let ended = |r| Some(PeripheralEvent::Ended(r));
        assert_eq!(event_from_windows_advertisement_status(0, 0), None);
        assert_eq!(
            event_from_windows_advertisement_status(2, 0),
            Some(PeripheralEvent::Advertising)
        );
        assert_eq!(
            event_from_windows_advertisement_status(4, 0),
            Some(PeripheralEvent::Advertising)
        );
        // Success 付きの Aborted / Stopped は失敗。
        assert_eq!(
            event_from_windows_advertisement_status(3, 0),
            ended(EndReason::Failed)
        );
        assert_eq!(
            event_from_windows_advertisement_status(1, 0),
            ended(EndReason::Failed)
        );
        assert_eq!(
            event_from_windows_advertisement_status(3, 1),
            ended(EndReason::BluetoothOff)
        );
        assert_eq!(
            event_from_windows_advertisement_status(1, 5),
            ended(EndReason::PermissionDenied)
        );
        // 未知の status は公開中にならない。
        for st in [-1, 5, 99, i32::MAX] {
            assert_eq!(
                event_from_windows_advertisement_status(st, 0),
                ended(EndReason::Failed)
            );
        }
    }

    #[test]
    fn unsupported_never_succeeds_on_start() {
        let imp = UnsupportedBlePeripheral;
        assert!(matches!(
            imp.start(Arc::new(|_| {})),
            Err(BlePeripheralError::Unsupported)
        ));
        assert!(matches!(imp.stop_if(1), Ok(StopOutcome::NotRunning)));
        assert!(matches!(imp.stop(), Ok(StopOutcome::NotRunning)));
    }

    #[test]
    fn fixed_values_are_short_ascii() {
        for s in [LOCAL_NAME, READ_VALUE] {
            assert!(s.is_ascii() && s.len() <= 20);
        }
        assert_ne!(SERVICE_UUID, CHARACTERISTIC_UUID);
    }
}

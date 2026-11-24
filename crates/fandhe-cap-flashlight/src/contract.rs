//! ライト（トーチ）の点灯 / 消灯（Phase 11 の拡充ループ、親 #106、Issue #458、対応表
//! `docs/device/capabilities/flashlight.json`）。
//!
//! 扱う範囲は「ライトを点ける / 消す」と「OS から読み戻した点灯状態」だけ（明るさ調整・点滅は
//! 扱わない）。対象は iOS / Android / Windows / Web（macOS は `n-a`）。本 crate の
//! `driver`が [`Flashlight::set_on`] で要求し、[`Flashlight::is_on`] で読み戻した値を画面
//! （`fandhe_core::screens::flashlight_toggle`）へ返す。Web は今は `fandhe-web-dom` が直接配線する（移した後は下の「Web（wasm32）」）。
//!
//! # 契約
//!
//! - **「要求した」と「点いている」を分ける**: 画面は [`Flashlight::is_on`] が `Some(true)` の
//!   ときだけ「点灯中」と出す（`device-bridge-contracts.md`「6. 嘘の成功」）
//! - **冪等**: 点灯中の再点灯・消灯中の再消灯は `Ok`
//! - **`is_on` の失敗**: 失敗したら前回の値を返し続けず `Err`。`Ok(None)` は「まだ分からない」
//!   （Android で最初の `TorchCallback` が届く前）。ライトが無ければ `Err(Unsupported)`
//! - **エラー種別**: ライトが無い → `Unsupported`、Web の許可拒否 → `PermissionDenied`、
//!   使用中・過熱・例外 → `Internal`。利用者がキャンセルする経路は無いので `Cancelled` は
//!   返さず、返ってきても失敗として扱う。三値のうちキャンセルは該当なしで、成功 / 失敗の二値
//!   （同「10. キャンセル・正常終了・失敗」）
//! - **スレッド**: iOS・Android は UI スレッドから呼ぶ。Windows は同期待ちを含むためワーカーから呼ぶ
//! - **背景遷移・破棄で自分から消灯し、戻っても点け直さない**（iOS は `DidEnterBackground`、
//!   Android は `onStop`、Web は hidden / `pagehide`、Windows は最小化）。親 #106 の判断点 1 (A)
//! - **経路**: 画面 → effect →（Windows はワーカー）の 1 本。画面側の `Applying` / `Confirming`
//!   が直列を保証する（同「11. 並行経路の集約と守備範囲」）。権限ダイアログを待たない一発呼び出しで
//!   読み戻しは pull のため、`RequestSlot` / `RequestTracker` は使わない
//! - **時間**: 期限・間隔は `Instant`（単調時計）で測る
//!
//! # 守る範囲と守らない範囲
//!
//! 守る: 1 プロセス内の順序、嘘の成功の禁止、資源（ライト・Web のトラック）の解放。
//! 守らない（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）: 外部からの点け消しへの追従は
//! 1 秒 + 1 フレーム遅れる、Windows の `AvailabilityChanged` を購読しない、プロセス終了時の
//! 後片付けは OS に任せる、熱による減光、Web の複数タブ。いずれも表示が一時的に食い違うだけで、
//! データ消失・資源漏れ・嘘の成功には至らない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1512）の契約。移すまで wasm32 は `Unsupported`。
//! 点灯は `getUserMedia`（許可ダイアログを含む）→ `applyConstraints` の Promise の連なりで、許可の拒否は reject でしか分からない。
//! `set_on` で `PermissionDenied` を返せないため、同期の `platform_flashlight()` は wasm32 でも [`UnsupportedFlashlight`]。
//!
//! - 入口: 新しい `begin_flashlight(on)` が要求 id を返し、`poll_flashlight(id)` が `Option<Result<(), FlashlightError>>` を
//!   1 度だけ返す。使わない要求は `discard_flashlight(id)` で捨てる。いまの点灯状態は新しい `flashlight_is_on()`（同期）が
//!   [`Flashlight::is_on`] と同じ型で答える。wasm32 以外の 4 関数は `Unsupported` / `None` / `false` / `Err(Unsupported)`
//!   （同期の [`Flashlight`] を使う）
//! - begin は API を同期で呼んでから戻る。secure context でない・`navigator.mediaDevices.getUserMedia` が無い → `Err(Unsupported)`、
//!   同期例外 → `Err(Internal)`。結果は届かない
//! - 点灯（`on = true`）: 自分のトラックで点灯中なら API を呼ばず `Ok`（冪等）。背面カメラ（`facingMode: { ideal: "environment" }`）の
//!   トラックを取り、`getCapabilities().torch` が真のときだけ `applyConstraints({ advanced: [{ torch: true }] })` を呼ぶ。
//!   `getSettings().torch` の読み戻しが [`CONFIRM_TIMEOUT`] までに真になったら `Ok`。期限は単調時計 `performance.now()` で
//!   `applyConstraints` の呼び出し前から測る（`Instant::now()` は wasm32 で panic するため使わない）。期限後に点いても成功にしない
//! - 結果の写像（画面と同じ表）: `getUserMedia` の reject は `NotAllowedError`・`PermissionDeniedError` → `Err(PermissionDenied)`、
//!   `NotFoundError`・`OverconstrainedError`・`NotSupportedError`・`SecurityError` → `Err(Unsupported)`、それ以外 → `Err(Internal)`。
//!   映像トラックが無い・`torch` が真でない → `Err(Unsupported)`。`applyConstraints` の reject・期限切れ・読み戻しの不一致 → `Err(Internal)`。
//!   `getUserMedia` は許可ダイアログの応答待ちを含めて 30 秒で打ち切って `Err(Internal)`（遅れて届いたストリームは止める）。
//!   失敗で終わる経路はすべてトラックを止める
//! - 消灯（`on = false`）: 自分のトラックを止めて `Ok`（冪等）。非対応と分かっていれば `Err(Unsupported)`、点灯に成功したことが
//!   なく対応を確かめていなければ `Err(Internal)`（非対応を正常な消灯に見せない。画面と同じ）
//! - `flashlight_is_on()`: トラックが無い・`readyState` が `ended` → `Ok(Some(false))`（外から消されたトラックは捨てる）、
//!   `getSettings().torch` が真偽値で読めない → `Err(Internal)`（前回の値を返さない）、非対応と分かっている → `Err(Unsupported)`
//! - 背景遷移（`visibilitychange` で hidden・`pagehide`）で自分から消灯し、戻っても点け直さない（上の「契約」と同じ）。途中の点灯は
//!   `Err(Internal)` で終える。リスナーは初回の begin で登録し、ページの寿命まで持つ
//! - 公開入口は自分のトラックと要求の記録（公開入口だけの `RequestSlot`）を持ち、画面（DOM 出力の `flashlight_toggle`）と slot を
//!   共有しない（画面のマウント同士と同じ扱い）。公開入口の要求が途中の間の begin は `Err(Internal)`。同じカメラを画面と公開入口が
//!   同時に持ったときのライトの扱いはブラウザ次第で、表示の食い違いは守らない範囲（画面の複数マウントと同じ）
//! - discard は記録を捨て、途中の点灯を取り消す（届いたストリームは点けずに止め、ライトを残さない）。確定まで次の begin は busy で、
//!   結果は id で照合して捨てる。点灯が済んだ後の discard はライトを消さない（消灯は `begin(false)`）
//! - 例外は `name` だけで写し、`message`・デバイス ID・ラベルは保持・出力しない

use std::time::Duration;

use crate::error::FlashlightError;

/// 点灯状態を OS から読み直す間隔。
pub const READ_INTERVAL: Duration = Duration::from_secs(1);
/// 要求後、反映の確認で読み戻す間隔。
pub const CONFIRM_POLL: Duration = Duration::from_millis(100);
/// 要求後、反映を待つ上限。超えたら失敗にする。
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);

/// iOS / Android の set 結果コード: 成功。
pub const SET_OK: i32 = 0;
/// set 結果コード: ライト無し。
pub const SET_UNSUPPORTED: i32 = 1;
/// iOS / Android の read 結果コード: 消灯。
pub const READ_OFF: i32 = 0;
/// read 結果コード: 点灯。
pub const READ_ON: i32 = 1;
/// read 結果コード: ライト無し。
pub const READ_UNSUPPORTED: i32 = -1;
/// read 結果コード: まだ分からない（Android の初回コールバック前）。
pub const READ_UNKNOWN: i32 = -2;

/// ライトの契約（モジュール doc の「契約」節）。
pub trait Flashlight: Send + Sync {
    /// `true` で点灯、`false` で消灯。冪等。
    fn set_on(&self, on: bool) -> Result<(), FlashlightError>;

    /// OS から読み戻した点灯状態。`Ok(None)` は「まだ分からない」。
    fn is_on(&self) -> Result<Option<bool>, FlashlightError>;
}

/// 非対応 OS 向け。どちらも `Unsupported` を返し、ダミーの成功を返さない。
pub struct UnsupportedFlashlight;

impl Flashlight for UnsupportedFlashlight {
    fn set_on(&self, _on: bool) -> Result<(), FlashlightError> {
        Err(FlashlightError::Unsupported)
    }

    fn is_on(&self) -> Result<Option<bool>, FlashlightError> {
        Err(FlashlightError::Unsupported)
    }
}

/// set の結果コード（iOS / Android 共通の SSOT）を契約のエラー種別へ写す。未知の値は `Internal`。
pub fn decode_set(code: i32) -> Result<(), FlashlightError> {
    match code {
        SET_OK => Ok(()),
        SET_UNSUPPORTED => Err(FlashlightError::Unsupported),
        _ => Err(FlashlightError::Internal("flashlight")),
    }
}

/// read の結果コード（iOS / Android 共通の SSOT）を契約の値へ写す。未知の値は `Internal`。
pub fn decode_read(code: i32) -> Result<Option<bool>, FlashlightError> {
    match code {
        READ_ON => Ok(Some(true)),
        READ_OFF => Ok(Some(false)),
        READ_UNKNOWN => Ok(None),
        READ_UNSUPPORTED => Err(FlashlightError::Unsupported),
        _ => Err(FlashlightError::Internal("flashlight")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_set_maps_codes() {
        assert!(decode_set(0).is_ok());
        assert!(matches!(decode_set(1), Err(FlashlightError::Unsupported)));
        for c in [2, 99, -1] {
            assert!(matches!(decode_set(c), Err(FlashlightError::Internal(_))));
        }
    }

    #[test]
    fn decode_read_maps_codes() {
        assert_eq!(decode_read(1).unwrap(), Some(true));
        assert_eq!(decode_read(0).unwrap(), Some(false));
        assert_eq!(decode_read(-2).unwrap(), None);
        assert!(matches!(decode_read(-1), Err(FlashlightError::Unsupported)));
        for c in [2, 3, 99] {
            assert!(matches!(decode_read(c), Err(FlashlightError::Internal(_))));
        }
    }

    #[test]
    fn unsupported_is_never_success() {
        let u = UnsupportedFlashlight;
        assert!(matches!(u.set_on(true), Err(FlashlightError::Unsupported)));
        assert!(matches!(u.set_on(false), Err(FlashlightError::Unsupported)));
        assert!(matches!(u.is_on(), Err(FlashlightError::Unsupported)));
    }

    #[test]
    fn timing_constants() {
        assert_eq!(READ_INTERVAL, Duration::from_secs(1));
        assert_eq!(CONFIRM_POLL, Duration::from_millis(100));
        assert_eq!(CONFIRM_TIMEOUT, Duration::from_secs(1));
    }
}

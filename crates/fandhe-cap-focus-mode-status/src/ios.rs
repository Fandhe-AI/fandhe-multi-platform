//! iOS 向けの集中モードの状態。`ios/fandhe_ios_focus_mode_status.m`（`INFocusStatusCenter`）を
//! `unsafe extern "C"` で呼び、許可の要求をプロセス全体で一度だけ出す（`contract.rs` の「許可」）。
//!
//! - 前提: Communication Notifications の entitlement を宣言（`Cargo.toml`）から生成側が載せる
//! - 判断は [`read_with`] に閉じ、OS に触れない部分を host の試験で確かめる

use std::sync::atomic::{AtomicBool, Ordering};

use crate::contract::focus_from_code;
use crate::error::FocusModeStatusError;

/// `.m` の snapshot が返す「未決定で応答前」。ほかの値は [`focus_from_code`] で写す。
const NOT_DETERMINED: i32 = -5;

/// snapshot の値と要求済みの印から結果を決める。未決定なら最初の 1 回だけ `request` を呼ぶ。
///
/// - 戻り値: 未決定のあいだは `AwaitingPermission`。それ以外は [`focus_from_code`] の写し
/// - 前提: `requested` はプロセス全体で 1 つ（画面を離れて戻っても同じ印を見る）
fn read_with(
    snapshot: i32,
    requested: &AtomicBool,
    request: impl FnOnce(),
) -> Result<bool, FocusModeStatusError> {
    if snapshot != NOT_DETERMINED {
        return focus_from_code(snapshot);
    }
    if requested
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        request();
    }
    Err(FocusModeStatusError::AwaitingPermission)
}

#[cfg(target_os = "ios")]
pub(crate) use imp::IosFocusStatus;

#[cfg(target_os = "ios")]
mod imp {
    use std::sync::atomic::AtomicBool;

    use super::read_with;
    use crate::contract::FocusStatusSource;
    use crate::error::FocusModeStatusError;

    /// 許可を要求したか（プロセス全体で 1 つ）。
    static REQUESTED: AtomicBool = AtomicBool::new(false);

    // SAFETY: `ios/fandhe_ios_focus_mode_status.m`（`build.rs` が iOS 分岐でコンパイルする）が定義する C ABI。
    // どちらも引数を取らない。契約は `.m` のコメント。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_focus_mode_status_snapshot() -> i32;
        fn fandhe_ios_focus_mode_status_request();
    }

    /// iOS の `FocusStatusSource` 実装（`driver` の dispatch から使う）。
    pub(crate) struct IosFocusStatus;

    impl FocusStatusSource for IosFocusStatus {
        #[allow(unsafe_code)]
        fn read(&self) -> Result<bool, FocusModeStatusError> {
            // SAFETY: 引数なしの C 関数。`.m` はポインタを受け取らず、static の状態と OS の API だけを触る。
            let snapshot = unsafe { fandhe_ios_focus_mode_status_snapshot() };
            // SAFETY: 同上。要求は非同期で、待たずに戻る。
            read_with(snapshot, &REQUESTED, || unsafe {
                fandhe_ios_focus_mode_status_request()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn read(
        snapshot: i32,
        requested: &AtomicBool,
        calls: &Cell<u32>,
    ) -> Result<bool, FocusModeStatusError> {
        read_with(snapshot, requested, || calls.set(calls.get() + 1))
    }

    #[test]
    fn request_is_sent_once_while_awaiting() {
        let requested = AtomicBool::new(false);
        let calls = Cell::new(0);
        for _ in 0..3 {
            assert_eq!(
                read(NOT_DETERMINED, &requested, &calls),
                Err(FocusModeStatusError::AwaitingPermission)
            );
        }
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn answer_is_read_from_os_state() {
        let requested = AtomicBool::new(false);
        let calls = Cell::new(0);
        let _ = read(NOT_DETERMINED, &requested, &calls);
        assert_eq!(
            read(-3, &requested, &calls),
            Err(FocusModeStatusError::PermissionDenied)
        );
        // 応答後も未決定（`.m` が -1 を返す）は待ち続けず失敗にする。
        assert_eq!(
            read(-1, &requested, &calls),
            Err(FocusModeStatusError::Internal)
        );
        assert_eq!(read(1, &requested, &calls), Ok(true));
        assert_eq!(read(0, &requested, &calls), Ok(false));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn reentry_does_not_request_again() {
        // 画面を離れて戻っても、同じプロセスの印を見るので要求は出し直さない。
        let requested = AtomicBool::new(false);
        let first = Cell::new(0);
        let _ = read(NOT_DETERMINED, &requested, &first);
        let second = Cell::new(0);
        assert_eq!(
            read(NOT_DETERMINED, &requested, &second),
            Err(FocusModeStatusError::AwaitingPermission)
        );
        assert_eq!(
            read(-3, &requested, &second),
            Err(FocusModeStatusError::PermissionDenied)
        );
        assert_eq!((first.get(), second.get()), (1, 0));
    }

    #[test]
    fn decided_state_never_requests() {
        let requested = AtomicBool::new(false);
        let calls = Cell::new(0);
        for snapshot in [0, 1, -3, -1] {
            let _ = read(snapshot, &requested, &calls);
        }
        assert_eq!(calls.get(), 0);
        assert!(!requested.load(Ordering::Acquire));
    }
}

//! iOS 向けの集中モードの状態。`ios/fandhe_ios_focus_mode_status.m`（`INFocusStatusCenter`）を
//! `unsafe extern "C"` 1 関数で呼び、戻りコードは [`focus_from_code`] で写す（Android と共有）。
//!
//! - 許可が未決定なら最初の読み取りで許可ダイアログを 1 度だけ出し、応答までは `AwaitingPermission`
//! - 拒否・制限は `PermissionDenied`。許可済みで `isFocused` が nil（entitlement の欠け等）は `Internal`
//! - 前提: Communication Notifications の entitlement を宣言（`Cargo.toml`）から生成側が載せる

use crate::contract::{FocusStatusSource, focus_from_code};
use crate::error::FocusModeStatusError;

// SAFETY: `ios/fandhe_ios_focus_mode_status.m`（`build.rs` が iOS 分岐でコンパイルする）が定義する C ABI。
// 引数を取らず `int32_t` を返すだけ。契約は `.m` 冒頭コメント。
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_focus_mode_status_read() -> i32;
}

/// iOS の `FocusStatusSource` 実装（`driver` の dispatch から使う）。
pub(crate) struct IosFocusStatus;

impl FocusStatusSource for IosFocusStatus {
    #[allow(unsafe_code)]
    fn read(&self) -> Result<bool, FocusModeStatusError> {
        // SAFETY: 引数なしの C 関数。`.m` はポインタを受け取らず、static の状態だけを触る。
        focus_from_code(unsafe { fandhe_ios_focus_mode_status_read() })
    }
}

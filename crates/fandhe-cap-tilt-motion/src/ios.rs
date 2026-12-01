//! iOS 向け傾きセンサ実装（[`IosMotion`]、Issue #832）。`ios/fandhe_ios_motion.m`（CoreMotion の `CMMotionManager`）を
//! `unsafe extern "C"` 1 関数で呼び、本 crate の `driver` の effect ドライバから毎フレーム pull される。
//! 共有の `CMMotionManager`（`fandhe_ios_shared_motion_manager` など）は motion-raw-sensors の iOS 実装（`.m`）も使うため、
//! motion-raw-sensors の機能 crate が iOS の target 依存で本 crate に依存する（consumer-app-structure.md §8）。
//!
//! 守る範囲: main スレッド以外の呼び出しを FFI へ進めないこと、FFI 境界を越えた値の正規化、値の前に `(0, 0)` を成功にしないこと（#1678）。
//! 守らない範囲: センサの精度・周期、UI 向きの変化の即時反映。

use crate::contract::{Motion, ios_read_result};
use crate::error::TiltMotionError;
// main thread 判定は Apple 共通層（`fandhe-platform-apple`）が持つ。UIKit を触る呼び出し
// （`fandhe_ios_motion_read` 等）の前に、ワーカースレッドからの誤用をここで弾く（codex-review 指摘 P1、PR #844）。
use fandhe_platform_apple::is_main_thread;

// SAFETY: `ios/fandhe_ios_motion.m` が定義する C ABI（`build.rs` が iOS ターゲットの
// みでコンパイル・リンクする）。契約は下記 `tilt`
// 実装のコメントに集約する。
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_motion_read(out_x: *mut f32, out_y: *mut f32) -> i32;
}

/// iOS 実センサ実装（`CMMotionManager` の gravity、Issue #832）。
/// 本 crate の `driver` の effect ドライバから毎フレーム pull される
/// （push ではなく pull にする設計判断はモジュール doc・`driver.rs` 冒頭コメント参照）。
pub struct IosMotion;

impl Motion for IosMotion {
    #[allow(unsafe_code)]
    fn tilt(&self) -> Result<(f32, f32), TiltMotionError> {
        // `fandhe_ios_motion_read` は main スレッド専用（`is_main_thread` の
        // ドキュメンテーションコメント参照）。ワーカースレッドから呼ばれた場合は
        // FFI へ進まずエラーを返す。
        if !is_main_thread() {
            return Err(TiltMotionError::Internal("motion: called off main thread"));
        }

        let mut out_x: f32 = 0.0;
        let mut out_y: f32 = 0.0;

        // SAFETY: `fandhe_ios_motion_read` の契約（`.m` ファイル冒頭コメント）:
        // out 引数はこの関数呼び出し中のみ有効なスタック上の `f32` への
        // ポインタで、所有権移転・malloc は無い（malloc を伴う camera 経路と違い解放処理が
        // 不要）。戻り値が 0 以外のとき out 引数は書き換えられず、値も使わない。
        let code = unsafe { fandhe_ios_motion_read(&mut out_x, &mut out_y) };
        ios_read_result(code, out_x, out_y)
    }
}

//! Android 向け傾きセンサの受け口（Issue #831、Phase 10 型サンプル「傾けると玉が転がる」の実センサ経路）。
//! Java 側 `TiltMotionHelper.nativeOnMotionChanged`（UI スレッドの `SensorEventListener#onSensorChanged`）が受けた重力センサ値
//! `(x, y)` と画面回転 `rotation`（`Surface.ROTATION_*`）を、[`crate::gravity_to_tilt`] で画面座標の傾きへ写像して
//! 共有の `DummyMotion`（`crate::driver::motion_store`）へ push する。`tilt_ball_effect` が毎フレームここを読むだけで実機の傾きが反映される。
//! 公開入口 `platform_tilt_motion()` は [`AndroidMotion`] を返し、Java が知らせるセンサの有無と値の到着（[`PUSHED`]）を重ねて、
//! センサが無い端末・値が届く前に `(0, 0)` を成功として返さない（#1467）。
//!
//! Java から Rust への一方向（Rust から Java を呼ぶ入口は無い）。画面が傾きを使わないときの再描画の抑制は
//! [`set_screen_active`] のゲートで行う（codex-review 指摘 P2、Issue #831）。
//!
//! 守る範囲: 傾きの値を毎回保存すること、傾きを使わない画面で再描画を要求し続けないこと。
//! 守らない範囲: センサの精度・周期。

use std::sync::atomic::{AtomicBool, Ordering};

use crate::contract::{Motion, PushedState};
use crate::error::TiltMotionError;

/// センサの有無と値の到着（Java の `attach`・`paused`・`onSensorChanged` が書く）。
static PUSHED: PushedState = PushedState::new();

/// Android の公開入口 `platform_tilt_motion()` が返す傾き。値は共有の `DummyMotion`、成否は [`PUSHED`] で決める。
pub(crate) struct AndroidMotion;

impl Motion for AndroidMotion {
    fn tilt(&self) -> Result<(f32, f32), TiltMotionError> {
        PUSHED.read(crate::driver::motion_store())
    }
}

/// 現在表示中の画面が傾き（`tilt_ball`）を使うかどうか。Java 側の `motionListener` は画面に関わらず常にセンサを登録して
/// 通知するため、素直に毎回 `request_repaint` すると傾きを使わない画面でも `SENSOR_DELAY_GAME` の頻度で再描画要求が発生し
/// 不要な電力消費になる。起動画面（`FANDHE_PROXY_APP` で決まる画面は `Activity` 生存中は変わらない）の決定直後に
/// 最終成果物（`fandhe-gallery` の起動画面の選択、`select.rs`）が [`set_screen_active`] で設定する。
static SCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 画面が傾きを使うかを差し替える（`android_main` が起動画面を決定した直後に呼ぶ）。
pub fn set_screen_active(active: bool) {
    SCREEN_ACTIVE.store(active, Ordering::Relaxed);
}

/// `TiltMotionHelper.nativeOnMotionChanged`（Java 側）から呼ばれる JNI エクスポート関数（Issue #831）。
/// 値の保存自体は画面に関わらず毎回行うが、`request_repaint` は [`set_screen_active`] が真の場合に限る。傾き画面が有効な場合は、
/// 静止時にセンサが厳密な `(0, 0)` を送ってきた場合（水平置き等）や初回センサ通知前に `drive` が非送信で描画が止まっていても、
/// 以後の非ゼロ値到着で確実に再開する（`drive` 自体の自走に依存しない）。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない（`JNIEnv`/`jclass` は使わず、受け取った値を計算して static へ store するのみ）。
/// `#[no_mangle]` は JNI 命名規約上の固定シンボル名であり、本 crate は cdylib として 1 つの Android 実行単位にのみ
/// リンクされるため他シンボルと衝突しない。
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_TiltMotionHelper_nativeOnMotionChanged(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
    x: f32,
    y: f32,
    rotation: i32,
) {
    let (tilt_x, tilt_y) = crate::gravity_to_tilt(x, y, rotation);
    crate::driver::motion_store().set(tilt_x, tilt_y);
    PUSHED.mark_live();
    if SCREEN_ACTIVE.load(Ordering::Relaxed) {
        fandhe_runtime::request_repaint();
    }
}

/// `TiltMotionHelper.nativeResetReading`（Java 側、UI スレッド）から呼ばれる JNI エクスポート関数（#1467）。
/// `Activity` の生成時と `onPause`（センサの購読を止めた後）に呼ばれ、届いていた値を捨てたことにしてセンサの有無を記録する。
/// `sensor_present` は `jboolean`（0 が偽）。
///
/// # Safety
/// [`Java_com_fandhe_platform_TiltMotionHelper_nativeOnMotionChanged`] と同じ（`unsafe` 操作を含まず、値を static へ store するのみ）。
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_TiltMotionHelper_nativeResetReading(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
    sensor_present: u8,
) {
    PUSHED.reset(sensor_present != 0);
}

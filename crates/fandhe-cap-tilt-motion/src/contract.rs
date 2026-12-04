//! 端末の傾き（重力ベクトル）検知の抽象（Phase 10、Issue #829）。
//!
//! `Camera`/`Http` が単発の request/response なのに対し、傾きセンサは継続 push で
//! 値が更新され続けるため、本モジュールは「最新値だけを保持する共有状態」を持つ
//! （`DummyMotion` の `Arc<Mutex<(f32, f32)>>`）。実センサ実装（Android/iOS、#831/#832）は
//! push 側から `DummyMotion` 相当の `set` を呼ぶ想定で、本 crate の `driver` への配線・
//! スライダー UI は #830〜#832 のスコープであり本モジュールでは行わない。

use crate::error::TiltMotionError;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// 傾き検知の契約。戻り値は重力ベクトル `(x, y)` で各成分 `-1.0..=1.0` に正規化されている
/// 前提（`Storage`/`Camera` と同じくスレッド間で共有されうるため `Send + Sync`、#745 参照）。
/// 対応不可プラットフォームは `TiltMotionError::Unsupported("motion")` を返す契約とする。
///
/// # Web（wasm32）
///
/// wasm32 の [`crate::platform_tilt_motion`] は本 crate の `web.rs` の実装を返す（#1506 で `fandhe-web-dom` から移した）。
///
/// - 最初の `tilt` でページの `deviceorientation` を購読する（購読はページに 1 本で、DOM 出力の画面と共有する）。
///   止める入口は持たず、購読はページの寿命ぶん続く
/// - 最初の値が届くまでと、ページが非表示の間（`document.hidden`・`pagehide`）は `Err(TiltMotionError::NoReading)`。
///   非表示になると最後の値を捨て、表示に戻ると再び最初の値を待つ（古い値を返し続けない）
/// - API が無い・非 secure context・`beta` / `gamma` が null か非有限値（センサの無い環境で Chrome が出す）・
///   購読してから 3 秒（`performance.now()` で測る）値が届かないときは `Err(TiltMotionError::Unsupported("motion"))`
/// - 値が届いた後に途絶えても失敗にせず、最後の値を返す（Chrome は向きが変わったときだけイベントを出すため）
///
/// # Android
///
/// - 重力センサも加速度センサも無い端末と、前面へ戻ったときのセンサの登録に失敗したときは
///   `Err(TiltMotionError::Unsupported("motion"))`
/// - 最初の値が届くまでと、`Activity` が前面から外れてから次の値が届くまでは `Err(TiltMotionError::NoReading)`
///   （`onPause` でセンサの購読を止めるため、前の値を返し続けない）
/// - 購読を止めた後に届く値で値ありへ戻らない（登録・解除・値の配送はどれも UI スレッドで、
///   解除より前に積まれて残った値は `SensorManager` が捨てる）
/// - 状態はプロセスに 1 つ。`Activity` が複数あると、どれか 1 つの生成・`onPause` で次の値まで `NoReading` に戻る
///
/// # iOS
///
/// - device motion の無い端末（シミュレータ等）は `Err(TiltMotionError::Unsupported("motion"))`
/// - 最初の値が届くまでと、アプリが背景へ回ってから・前面へ戻ってから次の値が届くまでは `Err(TiltMotionError::NoReading)`
///   （値の時刻（`CMLogItem.timestamp`）を背景・前面の通知の時刻と比べ、suspend の前の値を返し続けない）
/// - 最初の `tilt` で device motion の購読を始め、止める入口は持たない（購読はプロセスの寿命ぶん続く）。
///   Android は `onPause` で購読を止めるが、iOS は止めないため、非アクティブ（コントロールセンター等）の間や
///   背景へ回った後で suspend までに届いた値は、届いた値として返す
/// - main スレッド以外から呼ぶと `Err(TiltMotionError::Internal(..))`
///
/// # Windows
///
/// 実装（#1675）が入るまでは、常に `Err(TiltMotionError::Unsupported("motion"))`。
///
/// - 最初の `tilt` で内蔵の加速度センサ（重力の読み取り。無ければ標準）を取り、読み取り間隔を設定して、プロセスに 1 個持ち続ける。
///   止める入口は持たず、間隔も戻さない（iOS と同じ）
/// - センサが取れない（`Accelerometer.GetDefault` が null）ときは `Err(TiltMotionError::Unsupported("motion"))`。
///   Connected Standby の間も null が返るため「今は無い」の意味で、結果を覚えず次の `tilt` でまた聞く
/// - 持っているセンサが値を返さない・値が非有限のときは `Err(TiltMotionError::NoReading)`（センサは持ち続ける）
/// - OS の呼び出しに失敗したときは `Err(TiltMotionError::Internal(..))`。センサを手放し、次の `tilt` で取り直す
/// - 値を合わせる画面の向きが読めないときも `Err(TiltMotionError::Internal(..))`。センサは手放さない
/// - 読み直しは呼ぶ側が続ける。玉の画面は、玉が止まっている間も、値あり・`NoReading` は 200 ms、
///   `Unsupported`・`Internal` は 2 秒おきに読み直し、どの結果でも止めない
/// - 守らない範囲: 復帰直後に古い値が 1 回返ること、外付けの画面での向き、複数プロセス、精度・周期
pub trait Motion: Send + Sync {
    /// 最新の傾き `(x, y)` を返す。
    fn tilt(&self) -> Result<(f32, f32), TiltMotionError>;
}

/// 外部から値を書き換えられるダミー実装（デスクトップの画面カタログのスライダー代替と Android の push が `set` を呼ぶ）。
/// デスクトップの [`crate::platform_tilt_motion`] はこれを返さない（#1467）。`Clone` した先で状態を共有する（複数箇所が同じ最新値を参照する想定の
/// 回帰確認はユニットテスト参照）。
#[derive(Clone)]
pub struct DummyMotion(Arc<Mutex<(f32, f32)>>);

impl DummyMotion {
    /// 初期値 `(0.0, 0.0)` で生成する。
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new((0.0, 0.0))))
    }

    /// 共有状態を書き換える。値は `-1.0..=1.0` へ丸めてから保存し、境界超過値が
    /// 下流の物理更新へそのまま伝播しないようにする（security.md A08）。
    /// `f32::clamp` は NaN を比較できずそのまま通すため、保存前に `0.0` へ
    /// 置換して `Motion::tilt` の値域契約（各成分 `-1.0..=1.0`）を守る。
    pub fn set(&self, x: f32, y: f32) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = (clamp_finite(x), clamp_finite(y));
    }
}

/// NaN を `0.0` へ置換してから `-1.0..=1.0` へ丸める（`f32::clamp` は NaN との
/// 比較が常に false になり NaN をそのまま通すため、`DummyMotion::set` 側で
/// 事前に有限値化する）。
pub(crate) fn clamp_finite(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-1.0, 1.0)
    }
}

impl Default for DummyMotion {
    fn default() -> Self {
        Self::new()
    }
}

impl Motion for DummyMotion {
    fn tilt(&self) -> Result<(f32, f32), TiltMotionError> {
        // 他所の panic に由来する poison を tilt() の呼び出し側へ伝播させない
        // （coding-rust.md: unwrap/expect を本実装コードで使わない方針。into_inner で復元する）。
        let state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(*state)
    }
}

/// 常に非対応を返す実装。センサの無い環境の代替として使う（[`DummyMotion`] の初期値 `(0, 0)` を成功として返さない）。
/// macOS・Windows・Linux の [`crate::platform_tilt_motion`] が返す（#1467）。
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedMotion;

impl Motion for UnsupportedMotion {
    fn tilt(&self) -> Result<(f32, f32), TiltMotionError> {
        Err(TiltMotionError::Unsupported("motion"))
    }
}

/// push 型のセンサ（Android）の状態。値そのものは [`DummyMotion`] が持ち、これはセンサの有無と値の到着だけを持つ。
/// 値が届く前・センサが無い端末で、[`DummyMotion`] の初期値 `(0, 0)` を傾きの成功として返さないために使う（#1467）。
/// 書き手は Java の UI スレッド（`src/android.rs` の JNI）、読み手は任意のスレッド。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) struct PushedState(AtomicU8);

/// センサがあるかまだ分からない、またはあって値を待っている（`Activity` の生成前・前面へ戻った直後を含む）。
const WAITING: u8 = 0;
/// センサ（重力・加速度のどちらも）が無い。
const ABSENT: u8 = 1;
/// 値が届いている。
const LIVE: u8 = 2;

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl PushedState {
    pub(crate) const fn new() -> Self {
        Self(AtomicU8::new(WAITING))
    }

    /// 届いた値を捨てたことにして、センサの有無を記録する（`Activity` の生成時と前面から外れたとき）。
    pub(crate) fn reset(&self, sensor_present: bool) {
        let next = if sensor_present { WAITING } else { ABSENT };
        self.0.store(next, Ordering::Release);
    }

    /// 値が届いた。値を [`DummyMotion::set`] で書いた後に呼ぶ（読み手は印を見てから値を読む）。
    pub(crate) fn mark_live(&self) {
        self.0.store(LIVE, Ordering::Release);
    }

    /// 状態に応じて `values` の値・`NoReading`・`Unsupported("motion")` を返す。
    pub(crate) fn read(&self, values: &DummyMotion) -> Result<(f32, f32), TiltMotionError> {
        match self.0.load(Ordering::Acquire) {
            LIVE => values.tilt(),
            ABSENT => Err(TiltMotionError::Unsupported("motion")),
            _ => Err(TiltMotionError::NoReading),
        }
    }
}

/// iOS の `fandhe_ios_motion_read`（`ios/fandhe_ios_motion.m`）の戻り値と out 引数を `tilt` の結果へ写す（#1678）。
/// 0 は値あり、2 は値なし（`NoReading`）、1（device motion 非対応）と未知のコードは `Unsupported("motion")`。
/// ホストの試験で確かめられるよう `src/ios.rs` から切り出している。
///
/// 値は `.m` が現在の UI 向きの画面右・画面上方向へ回転済み。ここでは画面上向き正の y を
/// `fandhe_core::screens::tilt_ball` の座標系（下向き正）へ反転するだけで、向きが変わっても常に
/// 「画面の上」基準のため全 UI 向きに対応できる。FFI 境界を越えた値は NaN・範囲外をここでも正規化する
/// （`DummyMotion::set` 側と二重、security.md A08）。
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn ios_read_result(code: i32, x: f32, y: f32) -> Result<(f32, f32), TiltMotionError> {
    match code {
        0 => Ok((clamp_finite(x), clamp_finite(-y))),
        2 => Err(TiltMotionError::NoReading),
        _ => Err(TiltMotionError::Unsupported("motion")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios_read_without_sample_is_no_reading() {
        assert_eq!(
            ios_read_result(2, 0.0, 0.0),
            Err(TiltMotionError::NoReading)
        );
    }

    #[test]
    fn ios_read_maps_value_and_failures() {
        assert_eq!(ios_read_result(0, 0.5, 0.25), Ok((0.5, -0.25)));
        assert_eq!(ios_read_result(0, f32::NAN, 2.0), Ok((0.0, -1.0)));
        for code in [1, 3, -1] {
            assert_eq!(
                ios_read_result(code, 0.5, 0.5),
                Err(TiltMotionError::Unsupported("motion"))
            );
        }
    }

    #[test]
    fn pushed_state_does_not_return_zero_before_first_value() {
        let values = DummyMotion::new();
        let state = PushedState::new();
        assert_eq!(state.read(&values), Err(TiltMotionError::NoReading));
        state.reset(true);
        assert_eq!(state.read(&values), Err(TiltMotionError::NoReading));
    }

    #[test]
    fn pushed_state_returns_unsupported_without_sensor() {
        let values = DummyMotion::new();
        let state = PushedState::new();
        state.reset(false);
        assert_eq!(
            state.read(&values),
            Err(TiltMotionError::Unsupported("motion"))
        );
    }

    #[test]
    fn pushed_state_returns_value_after_push_and_waits_again_after_reset() {
        let values = DummyMotion::new();
        let state = PushedState::new();
        state.reset(true);
        values.set(0.5, -0.25);
        state.mark_live();
        assert_eq!(state.read(&values), Ok((0.5, -0.25)));
        state.reset(true);
        assert_eq!(state.read(&values), Err(TiltMotionError::NoReading));
    }

    #[test]
    fn set_then_tilt_returns_latest_value() {
        let motion = DummyMotion::new();
        motion.set(0.5, -0.25);
        assert_eq!(motion.tilt().unwrap(), (0.5, -0.25));
    }

    #[test]
    fn clamp_finite_replaces_nan_with_zero() {
        assert_eq!(clamp_finite(f32::NAN), 0.0);
    }

    #[test]
    fn clamp_finite_clamps_out_of_range_values() {
        assert_eq!(clamp_finite(2.0), 1.0);
        assert_eq!(clamp_finite(-2.0), -1.0);
    }

    #[test]
    fn clamp_finite_passes_through_in_range_values() {
        assert_eq!(clamp_finite(0.25), 0.25);
    }

    #[test]
    fn set_clamps_out_of_range_values() {
        let motion = DummyMotion::new();
        motion.set(2.0, -2.0);
        assert_eq!(motion.tilt().unwrap(), (1.0, -1.0));
    }

    #[test]
    fn set_replaces_nan_with_finite_value() {
        let motion = DummyMotion::new();
        motion.set(f32::NAN, 0.5);
        let (x, y) = motion.tilt().unwrap();
        assert!(x.is_finite());
        assert_eq!((x, y), (0.0, 0.5));
    }

    #[test]
    fn clone_shares_state() {
        let motion = DummyMotion::new();
        let cloned = motion.clone();
        cloned.set(0.3, 0.4);
        assert_eq!(motion.tilt().unwrap(), (0.3, 0.4));
    }

    #[test]
    fn unsupported_platform_returns_unsupported_error() {
        let motion = UnsupportedMotion;
        assert!(matches!(
            motion.tilt(),
            Err(TiltMotionError::Unsupported(_))
        ));
    }
}

//! Android 向け AR 実装（Issue #1702、親 #1569）。設計は `docs/architecture/android-ar.md` 3〜7 節。
//! `driver::platform_ar` の Android 経路が返し、描画スレッドから同期に呼ばれる。Java の `ArHelper`（ARCore の
//! `Session` をワーカーで回す）の static 入口 `start` / `read` / `stop` を JNI で呼び、`read` が写した保持値を
//! [`sample_from`] で契約へ写す。結果コードの表は iOS と同じで、写像は `crate::codes` を共有する。
//!
//! # 原点
//!
//! ARCore の世界座標は原点と x/z の向きが開始の姿勢と一致する保証が無いため、Java が (再)開始ごとに進める `epoch` を
//! 見て、`crate::origin::to_start_frame` で最初の `TRACKING` の値から原点を取り直す。原点は [`AndroidAr`] の `Mutex`
//! だけに持ち、`stop` で捨てる。`TRACKING` 以外（`PAUSED`・`STOPPED`）は位置を出さない（Java は位置を書かない）。
//!
//! # 通知
//!
//! `nativeOnArChanged` は追跡状態・水平面の数・値の有無・失敗が変わったときだけ届き、再描画を要求する
//! （位置だけの変化は driver の 100 ms の pull で拾う）。`nativeOnArBackground` は driver の
//! `note_backgrounded` / `note_resumed` へ渡し、背景の間は値なしの期限を進めない。
//!
//! # カメラ映像（ar-camera-view、#1715。設計は `docs/architecture/android-ar-camera-view.md`）
//!
//! `Frame` はワーカーの `update` の間しか使えないため、Java がその直後に CPU 画像を `nativeOnArFrame` で渡し、
//! 受け口が [`frame_from_planes`] で縮めた写しを 1 枚だけ [`FRAMES`] に持つ。[`ArTracking::read_frame`] は直前の
//! `read` の `epoch` と照合して複製を返す。縮めるのは `read_frame` が直近 [`MAX_AGE_MS`] 以内に呼ばれているときだけ。
//! 停止・背景は写しを捨てて回数を進め、縮めている途中の写しを格納の前の照合で捨てる。
//!
//! [`ArTracking::read_frame`]: crate::contract::ArTracking::read_frame
//!
//! 守る範囲・守らない範囲は設計 11 節（導入・更新の誘導をしない、GMS の無い端末は `Unsupported` 等）。
//! 位置・例外のメッセージはログへ出さない。

#[cfg(target_os = "android")]
use std::sync::Arc;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use fandhe_device::camera_preview_stream::{ScaledFrame, downscale_yuv420};

use crate::codes::read_result;
use crate::contract::{ArFailure, ArSample};
use crate::origin::{Origin, to_start_frame};

/// 保持値の寿命（ms）。これより古い値は Java が値なし（0）で返す。iOS の保持値の寿命と同じ。
const MAX_AGE_MS: i64 = 1000;

/// `ArHelper.read` の `out` の長さ: `[tracking, planes, epoch, tx, ty, tz, fx, fz]`。
const OUT_LEN: usize = 8;

/// `out` の整数の欄を読む。整数でない・範囲外は -1（未知の追跡状態・負の平面数として値なしになる）。
fn int_field(v: f64) -> i32 {
    if v.fract() == 0.0 && v >= f64::from(i32::MIN) && v <= f64::from(i32::MAX) {
        v as i32
    } else {
        -1
    }
}

/// `ArHelper.read` の戻り値と `out` を契約へ写す。値ありで追跡が `Normal` のときだけ位置を原点の座標へ換算し、
/// 換算できなければ（原点を取れない向き・非有限）値なし。それ以外は位置なしで `read_result` に渡す。
fn sample_from(
    code: i32,
    out: &[f64; OUT_LEN],
    origin: &mut Option<Origin>,
) -> Result<ArSample, ArFailure> {
    let (tracking, planes) = (int_field(out[0]), int_field(out[1]));
    let pos = if code == 1 && tracking == 1 {
        match to_start_frame(origin, out[2], [out[3], out[4], out[5]], [out[6], out[7]]) {
            Some(p) => Some(p),
            None => return Ok(ArSample::Waiting),
        }
    } else {
        None
    };
    read_result(code, tracking, pos, planes)
}

/// `out` の epoch の欄（Java の `long`）。整数でない・非有限は `None`（控えない）。
fn epoch_field(v: f64) -> Option<i64> {
    (v.is_finite() && v.fract() == 0.0).then_some(v as i64)
}

/// JNI から届いた `YUV_420_888` の 3 面を縮めた写しにする（camera-preview-stream の `frame_from_planes` と同じ形）。
/// 負の寸法・stride、`downscale_yuv420` が拒んだ面は `None`（映像なし）。
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn frame_from_planes(
    width: i32,
    height: i32,
    y: &[u8],
    y_row_stride: i32,
    u: &[u8],
    v: &[u8],
    uv_row_stride: i32,
    uv_pixel_stride: i32,
) -> Option<ScaledFrame> {
    downscale_yuv420(
        u32::try_from(width).ok()?,
        u32::try_from(height).ok()?,
        y,
        usize::try_from(y_row_stride).ok()?,
        u,
        v,
        usize::try_from(uv_row_stride).ok()?,
        usize::try_from(uv_pixel_stride).ok()?,
    )
}

/// 写しの寿命と変換の頻度の窓。保持値の寿命と同じ。
fn max_age() -> Duration {
    Duration::from_millis(MAX_AGE_MS.unsigned_abs())
}

/// 映像の写しと照合の材料。受け口（static）から届くようプロセスで 1 つ（[`FRAMES`]）だけ持つ。
#[derive(Debug)]
struct FrameState {
    /// 停止・背景の回数。縮めている途中の写しを格納の前に照合する。
    clears: u64,
    /// 直前の `read` が値ありだったときの epoch。
    read_epoch: Option<i64>,
    /// `read_frame` が最後に呼ばれた時刻（変換の頻度）。
    last_wanted: Option<Instant>,
    /// (epoch, 受信時刻, 写し)。
    frame: Option<(i64, Instant, ScaledFrame)>,
}

static FRAMES: Mutex<FrameState> = Mutex::new(FrameState {
    clears: 0,
    read_epoch: None,
    last_wanted: None,
    frame: None,
});

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
impl FrameState {
    /// 縮めるなら、今の停止・背景の回数を返す（`read_frame` が `now` から窓の内に呼ばれていないときは `None`）。
    fn wants(&self, now: Instant) -> Option<u64> {
        let last = self.last_wanted?;
        (now.saturating_duration_since(last) <= max_age()).then_some(self.clears)
    }

    /// 縮め終えた写しを持つ。`wants` の後に停止・背景があれば捨てる。
    fn store(&mut self, clears: u64, epoch: i64, now: Instant, frame: ScaledFrame) {
        if clears == self.clears {
            self.frame = Some((epoch, now, frame));
        }
    }

    /// `read` の結果を控える。値ありでなければ控えを消す。
    fn note_read(&mut self, code: i32, epoch: f64) {
        self.read_epoch = if code == 1 { epoch_field(epoch) } else { None };
    }

    /// `read_frame` の本体。呼ばれた時刻を控え、控えた epoch と一致して窓の内の写しだけを複製で返す。
    fn read_frame(&mut self, now: Instant) -> Option<ScaledFrame> {
        self.last_wanted = Some(now);
        let (epoch, at, frame) = self.frame.as_ref()?;
        (Some(*epoch) == self.read_epoch && now.saturating_duration_since(*at) <= max_age())
            .then(|| frame.clone())
    }

    /// 停止・背景: 写し・控え・変換の頻度の記録を捨て、回数を進める。
    fn clear(&mut self) {
        self.clears = self.clears.wrapping_add(1);
        self.read_epoch = None;
        self.last_wanted = None;
        self.frame = None;
    }
}

fn frames() -> std::sync::MutexGuard<'static, FrameState> {
    FRAMES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `nativeOnArBackground` の受け口の本体。背景の間は driver の値なしの期限を止め、戻ったら起点を引き直させる。
/// 背景へ移るときは映像の写しを捨てる（背景の間メモリを持ち続けない）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn background_changed(background: bool) {
    if background {
        frames().clear();
        crate::driver::note_backgrounded();
    } else {
        crate::driver::note_resumed();
        fandhe_runtime::request_repaint();
    }
}

#[cfg(target_os = "android")]
struct AndroidAr {
    /// 今の (再)開始の原点。プロセス内でここだけに持つ。
    origin: Mutex<Option<Origin>>,
}

#[cfg(target_os = "android")]
impl crate::contract::ArTracking for AndroidAr {
    fn start(&self) -> Result<(), ArFailure> {
        match call(Call::Start) {
            Some(Ret::Code(code)) => crate::codes::start_result(code),
            _ => Err(ArFailure::Failed),
        }
    }

    fn read(&self) -> Result<ArSample, ArFailure> {
        let Some(Ret::Read(code, out)) = call(Call::Read) else {
            frames().note_read(-1, 0.0);
            return Err(ArFailure::Failed);
        };
        frames().note_read(code, out[2]);
        let mut origin = self.origin.lock().unwrap_or_else(PoisonError::into_inner);
        sample_from(code, &out, &mut origin)
    }

    fn read_frame(&self) -> Option<ScaledFrame> {
        frames().read_frame(Instant::now())
    }

    fn stop(&self) {
        frames().clear();
        *self.origin.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let _ = call(Call::Stop);
    }
}

/// Android の `ArTracking` 実装を返す（`driver.rs` の Android 経路から 1 度だけ呼ばれる）。
#[cfg(target_os = "android")]
pub(crate) fn implementation() -> Arc<dyn crate::contract::ArTracking> {
    Arc::new(AndroidAr {
        origin: Mutex::new(None),
    })
}

#[cfg(target_os = "android")]
enum Call {
    Start,
    Read,
    Stop,
}

#[cfg(target_os = "android")]
enum Ret {
    Code(i32),
    Read(i32, [f64; OUT_LEN]),
}

/// `ArHelper` の static 入口を JNI で呼ぶ。`None` は呼び出しの失敗。JavaVM と Activity の取得は
/// `fandhe_platform_android::with_activity_class` に任せ、ここは `unsafe` を持たない。
#[cfg(target_os = "android")]
fn call(call: Call) -> Option<Ret> {
    use fandhe_platform_android::{JniCallFailed, android_app, with_activity_class};
    use jni::objects::JValue;
    let app = android_app()?;
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.ArHelper"),
        |env, activity, class| -> Result<Ret, JniCallFailed> {
            match call {
                Call::Start => Ok(Ret::Code(
                    env.call_static_method(
                        class,
                        jni::jni_str!("start"),
                        jni::jni_sig!((android.app.Activity) -> int),
                        &[JValue::Object(activity)],
                    )?
                    .i()?,
                )),
                Call::Read => {
                    let arr = env.new_double_array(OUT_LEN)?;
                    let code = env
                        .call_static_method(
                            class,
                            jni::jni_str!("read"),
                            jni::jni_sig!((android.app.Activity, long, double[]) -> int),
                            &[
                                JValue::Object(activity),
                                JValue::Long(MAX_AGE_MS),
                                JValue::Object(&arr),
                            ],
                        )?
                        .i()?;
                    let mut out = [0.0; OUT_LEN];
                    arr.get_region(env, 0, &mut out)?;
                    Ok(Ret::Read(code, out))
                }
                Call::Stop => {
                    env.call_static_method(
                        class,
                        jni::jni_str!("stop"),
                        jni::jni_sig!((android.app.Activity) -> ()),
                        &[JValue::Object(activity)],
                    )?;
                    Ok(Ret::Code(0))
                }
            }
        },
    )
    .ok()
}

/// `ArHelper.nativeOnArChanged`（Java 側）から呼ばれる JNI エクスポート。再描画を要求するだけ。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`#[no_mangle]` は JNI 命名規約上の固定シンボル名で、本クレートは
/// cdylib として 1 つの Android 実行単位にのみリンクされるため他シンボルと衝突しない（既存の JNI エクスポートと同じ根拠）。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_ArHelper_nativeOnArChanged<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
) {
    fandhe_runtime::request_repaint();
}

/// `ArHelper.nativeOnArBackground`（Java 側）から呼ばれる JNI エクスポート。
///
/// # Safety
/// 上の `nativeOnArChanged` と同じ根拠。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_ArHelper_nativeOnArBackground<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    background: jni::sys::jboolean,
) {
    background_changed(background);
}

/// `ArHelper.nativeOnArFrame`（Java 側、ワーカーの `update` の中）から呼ばれる JNI エクスポート。変換の頻度の条件を
/// 満たすときだけ 3 面の direct `ByteBuffer` を縮め、停止・背景の回数が変わっていなければ写しを持つ。縮める処理は
/// ロックの外。各面は Java が `slice()` で切り出したもので capacity が実データ長、必要長の検査は `downscale_yuv420`。
///
/// # Safety
/// `unsafe` は direct buffer から slice を作る 1 箇所に限る（根拠は本文の SAFETY）。`#[no_mangle]` は上の
/// `nativeOnArChanged` と同じ根拠。
#[cfg(target_os = "android")]
#[allow(unsafe_code, clippy::too_many_arguments)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_ArHelper_nativeOnArFrame<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    epoch: jni::sys::jlong,
    width: jni::sys::jint,
    height: jni::sys::jint,
    y: jni::objects::JByteBuffer<'caller>,
    y_row_stride: jni::sys::jint,
    u: jni::objects::JByteBuffer<'caller>,
    v: jni::objects::JByteBuffer<'caller>,
    uv_row_stride: jni::sys::jint,
    uv_pixel_stride: jni::sys::jint,
) {
    let Some(clears) = frames().wants(Instant::now()) else {
        return;
    };
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        if y.is_null() || u.is_null() || v.is_null() {
            return Ok(());
        }
        // direct でないバッファはアドレスが取れず Err になり、映像なし。
        let (Ok(py), Ok(pu), Ok(pv)) = (
            env.get_direct_buffer_address(&y),
            env.get_direct_buffer_address(&u),
            env.get_direct_buffer_address(&v),
        ) else {
            return Ok(());
        };
        let (Ok(ly), Ok(lu), Ok(lv)) = (
            env.get_direct_buffer_capacity(&y),
            env.get_direct_buffer_capacity(&u),
            env.get_direct_buffer_capacity(&v),
        ) else {
            return Ok(());
        };
        if py.is_null() || pu.is_null() || pv.is_null() {
            return Ok(());
        }
        // SAFETY: アドレスと容量は direct な `ByteBuffer` のもので、Java の `Image` はこの native 呼び出しが戻るまで
        // close されず（`sendFrame` の finally）、`Session` の close も同じワーカーの別の処理なので、3 面とも本関数の
        // 間は有効。slice は `frame_from_planes` が縮めた `Vec` を作った後に捨て、関数の外へ持ち出さない。
        let frame = unsafe {
            frame_from_planes(
                width,
                height,
                std::slice::from_raw_parts(py, ly),
                y_row_stride,
                std::slice::from_raw_parts(pu, lu),
                std::slice::from_raw_parts(pv, lv),
                uv_row_stride,
                uv_pixel_stride,
            )
        };
        if let Some(frame) = frame {
            frames().store(clears, epoch, Instant::now(), frame);
        }
        Ok(())
    });
    let _ = outcome.into_outcome();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{LimitedReason, Tracking};

    /// `[tracking, planes, epoch, tx, ty, tz, fx, fz]`。
    fn out(tracking: f64, planes: f64, epoch: f64, t: [f64; 3], f: [f64; 2]) -> [f64; OUT_LEN] {
        [tracking, planes, epoch, t[0], t[1], t[2], f[0], f[1]]
    }

    #[test]
    fn status_codes_map_like_ios() {
        let o = out(1.0, 0.0, 1.0, [0.0; 3], [0.0, -1.0]);
        let mut origin = None;
        for (code, want) in [
            (0, Ok(ArSample::Waiting)),
            (4, Ok(ArSample::AwaitingPermission)),
            (2, Err(ArFailure::PermissionDenied)),
            (3, Err(ArFailure::Failed)),
            (5, Err(ArFailure::Unsupported)),
            (6, Err(ArFailure::Failed)),
            (-1, Err(ArFailure::Failed)),
        ] {
            assert_eq!(sample_from(code, &o, &mut origin), want, "{code}");
        }
        // 値ありでない読み取りは原点を取らない。
        assert_eq!(origin, None);
    }

    #[test]
    fn tracking_values_from_arcore() {
        let mut origin = None;
        for (t, want) in [
            (0.0, Tracking::NotAvailable),
            (10.0, Tracking::Limited(LimitedReason::Initializing)),
            (11.0, Tracking::Limited(LimitedReason::ExcessiveMotion)),
            (12.0, Tracking::Limited(LimitedReason::InsufficientFeatures)),
            (19.0, Tracking::Limited(LimitedReason::Other)),
        ] {
            // PAUSED・STOPPED は位置を読まない（未初期化の NaN でも値ありのまま）。
            let o = out(t, 2.0, 1.0, [f64::NAN; 3], [f64::NAN; 2]);
            let Ok(ArSample::Reading(r)) = sample_from(1, &o, &mut origin) else {
                panic!("{t}")
            };
            assert_eq!(
                (r.tracking, r.position, r.horizontal_planes),
                (want, None, Some(2))
            );
        }
        assert_eq!(origin, None);
    }

    #[test]
    fn tracking_reading_is_converted_to_start_frame() {
        let mut origin = None;
        let first = sample_from(
            1,
            &out(1.0, 1.0, 7.0, [5.0, 1.0, 5.0], [1.0, 0.0]),
            &mut origin,
        );
        let Ok(ArSample::Reading(r)) = first else {
            panic!("{first:?}")
        };
        assert_eq!((r.tracking, r.position), (Tracking::Normal, Some([0.0; 3])));
        let next = sample_from(
            1,
            &out(1.0, 1.0, 7.0, [7.0, 1.0, 5.0], [1.0, 0.0]),
            &mut origin,
        );
        let Ok(ArSample::Reading(r)) = next else {
            panic!("{next:?}")
        };
        assert_eq!(r.position, Some([0.0, 0.0, -2.0]));
        // 背景から戻った（epoch が進んだ）ら取り直す。
        let again = sample_from(
            1,
            &out(1.0, 1.0, 8.0, [9.0, 9.0, 9.0], [0.0, 1.0]),
            &mut origin,
        );
        let Ok(ArSample::Reading(r)) = again else {
            panic!("{again:?}")
        };
        assert_eq!(r.position, Some([0.0; 3]));
    }

    #[test]
    fn invalid_values_are_waiting_not_success() {
        let mut origin = None;
        // 真下を向いて原点を取れない・非有限の位置・範囲外の換算結果。
        assert_eq!(
            sample_from(1, &out(1.0, 0.0, 1.0, [0.0; 3], [0.0, 0.0]), &mut origin),
            Ok(ArSample::Waiting)
        );
        assert_eq!(
            sample_from(
                1,
                &out(1.0, 0.0, 1.0, [f64::NAN, 0.0, 0.0], [1.0, 0.0]),
                &mut origin
            ),
            Ok(ArSample::Waiting)
        );
        sample_from(1, &out(1.0, 0.0, 1.0, [0.0; 3], [1.0, 0.0]), &mut origin).unwrap();
        assert_eq!(
            sample_from(
                1,
                &out(1.0, 0.0, 1.0, [0.0, 1000.5, 0.0], [1.0, 0.0]),
                &mut origin
            ),
            Ok(ArSample::Waiting)
        );
        // 未知の追跡状態・整数でない欄・負の平面数。
        for o in [
            out(2.0, 0.0, 1.0, [0.0; 3], [1.0, 0.0]),
            out(f64::NAN, 0.0, 1.0, [0.0; 3], [1.0, 0.0]),
            out(0.5, 0.0, 1.0, [0.0; 3], [1.0, 0.0]),
            out(10.0, -1.0, 1.0, [0.0; 3], [1.0, 0.0]),
            out(10.0, 1e12, 1.0, [0.0; 3], [1.0, 0.0]),
        ] {
            assert_eq!(
                sample_from(1, &o, &mut origin),
                Ok(ArSample::Waiting),
                "{o:?}"
            );
        }
    }

    // ---- カメラ映像（設計 android-ar-camera-view.md 8 節） ----

    fn planes(w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let c = w.div_ceil(2) * h.div_ceil(2);
        (vec![128; w * h], vec![128; c], vec![128; c])
    }

    fn sf() -> ScaledFrame {
        ScaledFrame {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
        }
    }

    fn state() -> FrameState {
        FrameState {
            clears: 0,
            read_epoch: None,
            last_wanted: None,
            frame: None,
        }
    }

    #[test]
    fn frame_from_planes_downscales_to_preview_size() {
        let (y, u, v) = planes(640, 480);
        let f = frame_from_planes(640, 480, &y, 640, &u, &v, 320, 1).expect("valid");
        assert_eq!((f.width, f.height), (320, 240));
        assert_eq!(f.rgba.len(), 320 * 240 * 4);
    }

    #[test]
    fn frame_from_planes_rejects_negative_and_short_input() {
        let (y, u, v) = planes(4, 4);
        assert!(frame_from_planes(4, 4, &y, 4, &u, &v, 2, 1).is_some());
        for (w, h, yrs, uvrs, ps) in [
            (-1, 4, 4, 2, 1),
            (4, -4, 4, 2, 1),
            (4, 4, -4, 2, 1),
            (4, 4, 4, -2, 1),
            (4, 4, 4, 2, -1),
            (4, 4, 4, 2, 0),
            (0, 4, 4, 2, 1),
            (4, 4, 3, 2, 1),
        ] {
            assert!(frame_from_planes(w, h, &y, yrs, &u, &v, uvrs, ps).is_none());
        }
        assert!(frame_from_planes(4, 4, &y[..8], 4, &u, &v, 2, 1).is_none());
        assert!(frame_from_planes(4, 4, &y, 4, &u[..1], &v, 2, 1).is_none());
    }

    #[test]
    fn read_frame_returns_copy_only_for_matching_epoch_within_age() {
        let t0 = Instant::now();
        let mut st = state();
        st.store(0, 7, t0, sf());
        // 控えなし・値ありでない読み取りの後は出さない。
        assert_eq!(st.read_frame(t0), None);
        st.note_read(0, 7.0);
        assert_eq!(st.read_frame(t0), None);
        // 一致すれば複製を返し、写しは残る（次の pull でも同じ映像を出せる）。
        st.note_read(1, 7.0);
        assert_eq!(st.read_frame(t0 + Duration::from_millis(100)), Some(sf()));
        assert_eq!(st.read_frame(t0 + Duration::from_millis(1000)), Some(sf()));
        // 寿命を超えた写し。
        assert_eq!(st.read_frame(t0 + Duration::from_millis(1001)), None);
        // epoch が違う（(再)開始・背景から戻った後）・整数でない epoch。
        st.store(0, 7, t0 + Duration::from_millis(1001), sf());
        st.note_read(1, 8.0);
        assert_eq!(st.read_frame(t0 + Duration::from_millis(1001)), None);
        st.note_read(1, 7.5);
        assert_eq!(st.read_frame(t0 + Duration::from_millis(1001)), None);
        assert_eq!(epoch_field(f64::NAN), None);
    }

    #[test]
    fn frames_are_converted_only_while_read_frame_is_called() {
        let t0 = Instant::now();
        let mut st = state();
        // 一度も呼ばれていない（ar の数値だけの利用）。
        assert_eq!(st.wants(t0), None);
        let _ = st.read_frame(t0);
        assert_eq!(st.wants(t0 + Duration::from_millis(1000)), Some(0));
        assert_eq!(st.wants(t0 + Duration::from_millis(1001)), None);
    }

    #[test]
    fn stop_and_background_drop_frame_and_reject_late_frames() {
        let t0 = Instant::now();
        let mut st = state();
        st.note_read(1, 3.0);
        let _ = st.read_frame(t0);
        let clears = st.wants(t0).expect("wants");
        st.store(clears, 3, t0, sf());
        assert_eq!(st.read_frame(t0), Some(sf()));
        // 縮めている途中に停止・背景が入った写しは格納しない。
        let late = st.wants(t0).expect("wants");
        st.clear();
        st.store(late, 3, t0, sf());
        assert!(st.frame.is_none());
        assert_eq!((st.read_epoch, st.last_wanted), (None, None));
        assert_eq!(st.wants(t0), None);
        // 停止の後に控え直しても、前の写しは残っていない。
        st.note_read(1, 3.0);
        assert_eq!(st.read_frame(t0), None);
    }

    #[test]
    fn int_field_rejects_non_integers() {
        assert_eq!(int_field(12.0), 12);
        assert_eq!(int_field(-3.0), -3);
        for v in [f64::NAN, f64::INFINITY, 0.25, 3e10] {
            assert_eq!(int_field(v), -1, "{v}");
        }
    }

    // ---- ArHelper.java の本文の形（Java の単体試験の基盤が無いため、直した順序を本文で固める） ----

    fn helper_src() -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("android/java/com/fandhe/platform/ArHelper.java"),
        )
        .expect("ArHelper.java")
    }

    /// `sig` で始まるメソッドの本文（最初の `\n    }\n` まで）。
    fn method_body<'a>(src: &'a str, sig: &str) -> &'a str {
        let body = src
            .split(sig)
            .nth(1)
            .unwrap_or_else(|| panic!("無い: {sig}"));
        &body[..body.find("\n    }\n").expect("本文の終わり")]
    }

    /// `steps` が `body` に順に現れることを確かめ、最後の後ろを返す。
    fn in_order<'a>(body: &'a str, steps: &[&str]) -> &'a str {
        let mut at = 0;
        for step in steps {
            let found = body[at..]
                .find(step)
                .unwrap_or_else(|| panic!("順に無い: {step}\n{body}"));
            at += found + step.len();
        }
        &body[at..]
    }

    #[test]
    fn stop_posts_close_inside_lock_and_closes_only_up_to_its_generation() {
        let src = helper_src();
        // 停止の確定と投入を同じロックの中で、閉じる対象は stop の世代まで。
        let rest = in_order(
            method_body(&src, "private void stop() {"),
            &[
                "synchronized (lock) {",
                "final int gen = ++generation;",
                "state = S_STOPPED;",
                "WORKER.post(() -> closeSessionUpTo(gen));",
            ],
        );
        assert_eq!(rest.trim(), "}", "投入がロックの外にある");
        // 新しい世代の Session は閉じない。
        let close = method_body(&src, "private void closeSessionUpTo(int gen) {");
        in_order(
            close,
            &[
                "if (session != null && sessionGeneration > gen) {",
                "return;",
                "Session s = session;",
            ],
        );
        // 作った Session に世代を結び付ける。
        in_order(
            method_body(&src, "private void openSession(int gen) {"),
            &[
                "session = new Session(activity);",
                "sessionGeneration = gen;",
            ],
        );
        // 世代を持たない閉じる経路を残さない。
        assert!(!src.contains("closeSession()") && !src.contains("this::closeSession"));
    }

    #[test]
    fn background_is_recorded_while_stopped_and_start_waits_for_foreground() {
        let src = helper_src();
        let on_pause = method_body(&src, "private void onPause() {");
        assert!(
            !on_pause.contains("S_STOPPED"),
            "停止中の背景を捨てている\n{on_pause}"
        );
        in_order(
            on_pause,
            &[
                "synchronized (lock) {",
                "if (background) {",
                "background = true;",
            ],
        );
        // 開始は背景なら resume せず、onResume で再開する。
        in_order(
            method_body(&src, "private void openSession(int gen) {"),
            &[
                "inBackground = background;",
                "} else if (!inBackground) {",
                "resumeSession(gen);",
            ],
        );
    }

    #[test]
    fn egl_texture_failure_releases_context_and_surface() {
        let src = helper_src();
        let body = method_body(&src, "private static boolean ensureEgl() {");
        let rest = in_order(
            body,
            &[
                "GLES20.glGenTextures(1, tex, 0);",
                "if (tex[0] == 0) {",
                "EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, \
                 EGL14.EGL_NO_CONTEXT);",
                "EGL14.eglDestroySurface(display, surface);",
                "EGL14.eglDestroyContext(display, context);",
                "return false;",
            ],
        );
        assert!(rest.contains("textureId = tex[0];"));
    }

    #[test]
    fn permission_request_uses_own_resumed_flag() {
        let src = helper_src();
        // 通知は Activity の onResume の中から届き、AndroidX の Lifecycle はまだ STARTED。
        assert!(
            !src.contains("getLifecycle()"),
            "Lifecycle の状態で判定している"
        );
        in_order(
            method_body(&src, "private void requestPermission() {"),
            &[
                "if (!resumed || activity.isFinishing()",
                "permissionPending = true;",
            ],
        );
        // 保留を評価し直す前に resumed を立て、onPause では早期の return より前に倒す。
        in_order(
            method_body(&src, "private void onResume() {"),
            &[
                "resumed = true;",
                "if (permissionPending) {",
                "requestPermission();",
            ],
        );
        in_order(
            method_body(&src, "private void onPause() {"),
            &["resumed = false;", "if (permissionInFlight) {"],
        );
    }

    #[test]
    fn permission_result_is_discarded_unless_it_matches_the_request_generation() {
        let src = helper_src();
        // 要求を出すときにその世代を覚える。
        in_order(
            method_body(&src, "private void requestPermission() {"),
            &[
                "gen = generation;",
                "permissionInFlight = true;",
                "permissionGeneration = gen;",
                "permissionLauncher.launch(",
            ],
        );
        // 前の世代の結果は拒否として使わず、今の要求を許可の状態から評価し直す。
        in_order(
            method_body(&src, "private void onPermissionResult(boolean granted) {"),
            &[
                "gen = generation;",
                "if (gen != permissionGeneration) {",
                "!= PackageManager.PERMISSION_GRANTED) {",
                "requestPermission();",
                "return;",
                "granted = true;",
                "if (granted) {",
                "fail(gen, READ_DENIED)",
            ],
        );
    }

    #[test]
    fn release_closes_even_if_pause_fails_and_retries_close_only() {
        let src = helper_src();
        // pause の例外を受け止めてから close を試す。
        in_order(
            method_body(&src, "private void release(Session s, boolean paused) {"),
            &[
                "if (!paused) {",
                "s.pause();",
                "catch (RuntimeException e)",
                "if (!close(s)) {",
                "unreleased.add(s);",
            ],
        );
        let close = method_body(&src, "private static boolean close(Session s) {");
        assert!(close.contains("s.close();") && !close.contains("pause"));
        // 閉じ直しは close だけ。
        let retry = method_body(&src, "private boolean retryUnreleased() {");
        assert!(
            retry.contains("ArHelper::close")
                && !retry.contains("release(")
                && !retry.contains("pause"),
            "閉じ直しで pause を呼んでいる\n{retry}"
        );
        // pause を済ませた（背景の pause が失敗した後を含む）Session は close だけを呼ぶ。
        in_order(
            method_body(&src, "private void closeSessionUpTo(int gen) {"),
            &["boolean paused = !sessionResumed;", "release(s, paused);"],
        );
        in_order(
            method_body(&src, "private void pauseForBackground() {"),
            &[
                "sessionResumed = false;",
                "session.pause();",
                "fail(sessionGeneration, READ_FAILED);",
            ],
        );
    }

    #[test]
    fn camera_image_is_sent_after_values_are_written_and_always_closed() {
        let src = helper_src();
        // 照合を通って保持値を書いた後でだけ、同じロックで読んだ epoch を渡す（照合で戻る経路では取らない）。
        in_order(
            method_body(&src, "private void update() {"),
            &[
                "if (generation != gen || state != S_RUNNING || background) {",
                "return;",
                "ep = epoch;",
                "}",
                "sendFrame(f, ep);",
                "WORKER.postDelayed(tick, UPDATE_INTERVAL_MS);",
            ],
        );
        // native から戻った後に、全経路で閉じる。
        in_order(
            method_body(&src, "private static void sendFrame(Frame f, long ep) {"),
            &[
                "image = f.acquireCameraImage();",
                "ImageFormat.YUV_420_888",
                "nativeOnArFrame(ep,",
                "catch (NotYetAvailableException | RuntimeException e)",
                "finally {",
                "image.close();",
            ],
        );
    }

    #[test]
    fn unreleased_sessions_are_kept_and_retried_on_every_close() {
        let src = helper_src();
        // 上書きで前の Session を捨てない。
        assert!(
            src.matches("unreleased = ").count() == 1,
            "unreleased を上書きしている"
        );
        assert!(src.contains("private final ArrayList<Session> unreleased"));
        // 新しい世代の Session が残っていても、閉じ直しは毎回試す。
        in_order(
            method_body(&src, "private void closeSessionUpTo(int gen) {"),
            &[
                "retryUnreleased();",
                "if (session != null && sessionGeneration > gen) {",
            ],
        );
    }
}

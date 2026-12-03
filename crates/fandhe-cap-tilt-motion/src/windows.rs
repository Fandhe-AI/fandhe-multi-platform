//! Windows 向け傾き実装（Issue #1675）。WinRT `Windows.Devices.Sensors.Accelerometer` の最新値を `tilt` のたびに
//! 同期で読む（`ReadingChanged` は購読しない）。返す値の契約は [`crate::Motion`] の doc の「Windows」節。
//!
//! - センサは `Gravity`（動きの加速度を除いた重力）を使い、無ければ `Standard` を使う（Android と同じ考え方）
//! - 取れたセンサは保持し、`GetCurrentReading` の前提の `ReportInterval` を設定する。設定できなければ保持しない
//! - センサが無い結果は覚えない（Connected Standby の間も `GetDefault` が null を返すため）
//!
//! 守らない範囲: センサの精度・周期、複数プロセス、スリープからの復帰直後に OS が古い値を返す場合、
//! 画面の回転の補正（値は端末の既定の向きが基準）。
//!
//! 一次情報: <https://learn.microsoft.com/en-us/uwp/api/windows.devices.sensors.accelerometer>、
//! <https://learn.microsoft.com/en-us/windows/uwp/devices-sensors/sensor-orientation>

use crate::contract::clamp_finite;
use crate::error::TiltMotionError;

/// 失敗の HRESULT を写す。0（S_OK + null）は `on_null`、それ以外（権限拒否を含む）は `Internal`。
fn failure_from_hresult(code: i32, on_null: TiltMotionError) -> TiltMotionError {
    match code {
        0 => on_null,
        _ => TiltMotionError::Internal("motion"),
    }
}

/// 加速度（g 単位。端末の右・上が正で、静止時は重力と同じ向き）を画面の傾き（右・下が正）へ写す。
/// 非有限値は値なしにする（`0` で埋めない）。
fn tilt_from_acceleration(x: f64, y: f64) -> Result<(f32, f32), TiltMotionError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(TiltMotionError::NoReading);
    }
    Ok((clamp_finite(x as f32), clamp_finite(-y as f32)))
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::Mutex;

    use windows::Devices::Sensors::{Accelerometer, AccelerometerReadingType};
    use windows::core::Result as WinResult;

    use super::*;
    use crate::contract::Motion;

    /// 読み取り間隔の下限（ms、60 fps 相当）。
    const REPORT_INTERVAL_MS: u32 = 16;

    /// 保持しているセンサ（プロセスに 1 個）。
    static SENSOR: Mutex<Option<Accelerometer>> = Mutex::new(None);

    pub(crate) struct WindowsMotion;

    fn open() -> Result<Accelerometer, TiltMotionError> {
        let sensor = Accelerometer::GetDefaultWithAccelerometerReadingType(
            AccelerometerReadingType::Gravity,
        )
        .or_else(|_| Accelerometer::GetDefault())
        .map_err(|e| failure_from_hresult(e.code().0, TiltMotionError::Unsupported("motion")))?;
        sensor
            .MinimumReportInterval()
            .and_then(|min| sensor.SetReportInterval(min.max(REPORT_INTERVAL_MS)))
            .map_err(|_| TiltMotionError::Internal("motion"))?;
        Ok(sensor)
    }

    fn read(sensor: &Accelerometer) -> WinResult<(f64, f64)> {
        let reading = sensor.GetCurrentReading()?;
        Ok((reading.AccelerationX()?, reading.AccelerationY()?))
    }

    impl Motion for WindowsMotion {
        fn tilt(&self) -> Result<(f32, f32), TiltMotionError> {
            let mut held = SENSOR.lock().unwrap_or_else(|p| p.into_inner());
            let sensor = match held.take() {
                Some(sensor) => sensor,
                None => open()?,
            };
            let result = read(&sensor)
                .map_err(|e| failure_from_hresult(e.code().0, TiltMotionError::NoReading))
                .and_then(|(x, y)| tilt_from_acceleration(x, y));
            // 読み取りに失敗したセンサは手放し、次の `tilt` で取り直す。
            if !matches!(result, Err(TiltMotionError::Internal(_))) {
                *held = Some(sensor);
            }
            result
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::WindowsMotion;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilt_follows_gravity_direction() {
        // 端末を立てると重力は端末の下（y が負）を向き、玉は画面の下（正）へ落ちる。
        assert_eq!(tilt_from_acceleration(0.0, -1.0), Ok((0.0, 1.0)));
        // 右端を下げると重力は端末の右を向き、玉は右へ転がる。
        assert_eq!(tilt_from_acceleration(0.5, 0.0), Ok((0.5, 0.0)));
        // 揺れで 1 g を超えた値は範囲へ丸める。
        assert_eq!(tilt_from_acceleration(-2.0, -3.0), Ok((-1.0, 1.0)));
    }

    #[test]
    fn non_finite_acceleration_is_no_reading() {
        for (x, y) in [(f64::NAN, 0.0), (0.0, f64::INFINITY)] {
            assert_eq!(
                tilt_from_acceleration(x, y),
                Err(TiltMotionError::NoReading)
            );
        }
    }

    #[test]
    fn null_and_failure_are_told_apart() {
        let absent = TiltMotionError::Unsupported("motion");
        assert_eq!(failure_from_hresult(0, absent), absent);
        assert_eq!(
            failure_from_hresult(0x8007_0005_u32 as i32, absent),
            TiltMotionError::Internal("motion")
        );
    }
}

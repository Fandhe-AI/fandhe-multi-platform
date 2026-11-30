//! OS 実装（iOS の `ios/fandhe_ios_ar.m`、Android の `ArHelper.java`）が返す結果コードを契約へ写す（Issue #1702）。
//! 値の表は 2 つの OS で同じにし、写像を 1 か所に置く（`docs/architecture/android-ar.md` 4 節）。
//! 呼び出し元は `ios.rs`（と Android の実装）。OS に触れない純関数で、ホストで試験する。

use crate::contract::{ArFailure, ArReading, ArSample, LimitedReason, Tracking, checked_reading};

/// start の戻り値を契約へ写す（0 成功 / 1 非対応 / 2 権限拒否 / 他 失敗）。
pub(crate) fn start_result(code: i32) -> Result<(), ArFailure> {
    match code {
        0 => Ok(()),
        1 => Err(ArFailure::Unsupported),
        2 => Err(ArFailure::PermissionDenied),
        _ => Err(ArFailure::Failed),
    }
}

/// 追跡状態コードを契約へ写す。未知の値は None（成功値へ畳まない）。
pub(crate) fn tracking_from_code(code: i32) -> Option<Tracking> {
    Some(match code {
        0 => Tracking::NotAvailable,
        1 => Tracking::Normal,
        10 => Tracking::Limited(LimitedReason::Initializing),
        11 => Tracking::Limited(LimitedReason::ExcessiveMotion),
        12 => Tracking::Limited(LimitedReason::InsufficientFeatures),
        13 => Tracking::Limited(LimitedReason::Relocalizing),
        19 => Tracking::Limited(LimitedReason::Other),
        _ => return None,
    })
}

/// read の戻り値を契約へ写す（0 値なし / 1 値あり / 2 権限拒否 / 4 許可待ち / 5 非対応 / 他 失敗）。
/// 未知の追跡状態・負の平面数は値なし。位置が `Some` なら [`checked_reading`] に通し、NaN・範囲外は標本ごと値なし。
/// `None` は位置を出さない値（Android の `PAUSED` など。追跡状態と平面数はそのまま）で、検査しない。
pub(crate) fn read_result(
    code: i32,
    tracking: i32,
    pos: Option<[f64; 3]>,
    planes: i32,
) -> Result<ArSample, ArFailure> {
    match code {
        0 => Ok(ArSample::Waiting),
        4 => Ok(ArSample::AwaitingPermission),
        2 => Err(ArFailure::PermissionDenied),
        5 => Err(ArFailure::Unsupported),
        1 => {
            let (Some(t), Ok(planes)) = (tracking_from_code(tracking), u32::try_from(planes))
            else {
                return Ok(ArSample::Waiting);
            };
            let reading = match pos {
                Some(pos) => checked_reading(t, pos, Some(planes)),
                None => Some(ArReading {
                    tracking: t,
                    position: None,
                    horizontal_planes: Some(planes),
                }),
            };
            Ok(reading.map_or(ArSample::Waiting, ArSample::Reading))
        }
        _ => Err(ArFailure::Failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_position_keeps_tracking_and_planes_without_check() {
        let r = read_result(1, 10, None, 3);
        let Ok(ArSample::Reading(r)) = r else {
            panic!("{r:?}")
        };
        assert_eq!(r.tracking, Tracking::Limited(LimitedReason::Initializing));
        assert_eq!(r.position, None);
        assert_eq!(r.horizontal_planes, Some(3));
        // 位置なしでも未知の追跡状態・負の平面数は値なし。
        assert_eq!(read_result(1, 99, None, 0), Ok(ArSample::Waiting));
        assert_eq!(read_result(1, 1, None, -1), Ok(ArSample::Waiting));
        // 値ありでない code は位置の有無で変わらない。
        assert_eq!(read_result(5, 1, None, 0), Err(ArFailure::Unsupported));
        assert_eq!(read_result(7, 1, None, 0), Err(ArFailure::Failed));
    }
}

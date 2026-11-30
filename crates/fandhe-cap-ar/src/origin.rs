//! Android の位置を契約の座標（開始地点が原点・y 上・右手系・-z が前方）へ写す（Issue #1702、
//! `docs/architecture/android-ar.md` 5 節）。ARCore の世界座標は y 上だが、原点と x/z の向きが開始の姿勢と一致する
//! 保証が無いため、(再)開始ごとに最初の `TRACKING` の値から平行移動と鉛直軸まわりの向きを取り直す。
//! 呼び出し元は Android の実装（`android.rs`）で、原点はそこの 1 か所（`Mutex`）だけに持つ。OS に触れない純関数。

/// 前方の水平成分がこれより短い（真上・真下を向いている）値では原点を取らない。
const MIN_HEADING_LEN: f64 = 1e-3;

/// 1 回の (再)開始の原点。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Origin {
    /// Java が (再)開始ごとに進める番号。変わったら原点を取り直す。
    epoch: f64,
    /// 原点のカメラの位置（ARCore の世界座標）。
    t0: [f64; 3],
    /// 原点の前方の水平成分 `(fx, fz)` を長さ 1 にしたもの。
    heading: [f64; 2],
}

/// 世界座標のカメラの位置 `t` と前方の水平成分 `f`（`(fx, fz)`）を、`epoch` の原点から見た位置へ写す。
/// `origin` が無いか `epoch` が違えば、この値から原点を取り直す（取り直した値の位置は 0）。
/// 換算できない（`epoch`・`t`・`f` が有限でない、原点を取る値の `f` が短すぎる）ときは `None` で、
/// 原点は取らずに次の値で取り直す。範囲の検査は呼び出し側の `checked_reading` が行う。
pub(crate) fn to_start_frame(
    origin: &mut Option<Origin>,
    epoch: f64,
    t: [f64; 3],
    f: [f64; 2],
) -> Option<[f64; 3]> {
    if !epoch.is_finite() || !t.iter().all(|v| v.is_finite()) {
        return None;
    }
    let o = match origin {
        Some(o) if o.epoch == epoch => *o,
        _ => {
            *origin = None;
            let len = f[0].hypot(f[1]);
            // NaN・無限大も弾く（無限大を通すと `heading` が NaN になり、その `epoch` の間戻らない。#1708）。
            if !len.is_finite() || len < MIN_HEADING_LEN {
                return None;
            }
            let o = Origin {
                epoch,
                t0: t,
                heading: [f[0] / len, f[1] / len],
            };
            *origin = Some(o);
            o
        }
    };
    let [dx, dy, dz] = [t[0] - o.t0[0], t[1] - o.t0[1], t[2] - o.t0[2]];
    let [fx, fz] = o.heading;
    // 右 = 前方 × 上 = (-fz, 0, fx)。x は右への成分、z は前方への成分の符号を反転したもの。
    Some([fx * dz - fz * dx, dy, -(fx * dx + fz * dz)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }

    #[test]
    fn first_value_is_origin_and_forward_is_minus_z() {
        let mut o = None;
        // 世界の +x を向いて (5, 1, 5) から始める。
        assert_eq!(
            to_start_frame(&mut o, 1.0, [5.0, 1.0, 5.0], [1.0, 0.0]),
            Some([0.0; 3])
        );
        // 前へ 2 m・上へ 0.5 m・右（世界の +z）へ 1 m。
        let p = to_start_frame(&mut o, 1.0, [7.0, 1.5, 6.0], [0.0, 1.0]).unwrap();
        assert!(close(p, [1.0, 0.5, -2.0]), "{p:?}");
    }

    #[test]
    fn heading_is_normalized_and_kept_within_epoch() {
        let mut o = None;
        to_start_frame(&mut o, 0.0, [0.0; 3], [0.0, -0.5]).unwrap();
        // 原点の前方は世界の -z（長さ 0.5 を 1 にする）。後の値の向きは原点に効かない。
        let p = to_start_frame(&mut o, 0.0, [0.0, 0.0, -3.0], [1.0, 0.0]).unwrap();
        assert!(close(p, [0.0, 0.0, -3.0]), "{p:?}");
    }

    #[test]
    fn epoch_change_retakes_origin() {
        let mut o = None;
        to_start_frame(&mut o, 1.0, [0.0; 3], [1.0, 0.0]).unwrap();
        assert_eq!(
            to_start_frame(&mut o, 2.0, [3.0, 3.0, 3.0], [0.0, 1.0]),
            Some([0.0; 3])
        );
        let p = to_start_frame(&mut o, 2.0, [3.0, 3.0, 4.0], [1.0, 0.0]).unwrap();
        assert!(close(p, [0.0, 0.0, -1.0]), "{p:?}");
    }

    #[test]
    fn vertical_heading_waits_and_retakes_on_next_value() {
        let mut o = None;
        for f in [
            [0.0, 0.0],
            [1e-4, 0.0],
            [f64::NAN, 1.0],
            [f64::INFINITY, 0.0],
        ] {
            assert_eq!(to_start_frame(&mut o, 1.0, [0.0; 3], f), None);
            assert_eq!(o, None);
        }
        // 次の値で取り直す。
        assert_eq!(
            to_start_frame(&mut o, 1.0, [2.0, 0.0, 0.0], [0.0, -1.0]),
            Some([0.0; 3])
        );
    }

    #[test]
    fn new_epoch_with_vertical_heading_drops_old_origin() {
        let mut o = None;
        to_start_frame(&mut o, 1.0, [0.0; 3], [1.0, 0.0]).unwrap();
        assert_eq!(to_start_frame(&mut o, 2.0, [1.0; 3], [0.0, 0.0]), None);
        assert_eq!(o, None);
    }

    #[test]
    fn non_finite_values_are_rejected_without_touching_origin() {
        let mut o = None;
        to_start_frame(&mut o, 1.0, [0.0; 3], [1.0, 0.0]).unwrap();
        let kept = o;
        assert_eq!(
            to_start_frame(&mut o, 1.0, [f64::NAN, 0.0, 0.0], [1.0, 0.0]),
            None
        );
        assert_eq!(
            to_start_frame(&mut o, f64::INFINITY, [0.0; 3], [1.0, 0.0]),
            None
        );
        assert_eq!(o, kept);
        // 有限の大きな値は換算して返す（範囲の検査は checked_reading）。
        let p = to_start_frame(&mut o, 1.0, [0.0, 2000.0, 0.0], [1.0, 0.0]).unwrap();
        assert!(close(p, [0.0, 2000.0, 0.0]));
    }
}

//! iOS 向け年齢区分の確認（DeclaredAgeRange）。`driver` のワーカースレッドから呼ばれ、
//! `ios/fandhe_ios_age_range.swift` の `@_cdecl` の C ABI 1 関数を呼ぶ。
//! 戻りコードの写像の SSOT は [`decode`]（Swift 冒頭コメントはその写し）。
//! 呼び出しは利用者が共有確認に答えるまでブロックし、期限を掛けない。

use crate::contract::{AgeRangeOutcome, Declaration};
use crate::error::AgeRangeError;

/// 境界の値（`-1` は OS が返さなかった）を写す。範囲外も「無し」にせず失敗にする。
fn bound(v: i32) -> Result<Option<u8>, AgeRangeError> {
    match v {
        -1 => Ok(None),
        _ => u8::try_from(v)
            .map(Some)
            .map_err(|_| AgeRangeError::Internal("age_range bound")),
    }
}

/// Swift の戻りコードと出力を契約へ写す。出力はコード 0 のときだけ読む。
pub(crate) fn decode(
    code: i32,
    lower: i32,
    upper: i32,
    decl: i32,
) -> Result<AgeRangeOutcome, AgeRangeError> {
    match code {
        0 => Ok(AgeRangeOutcome::Shared {
            lower: bound(lower)?,
            upper: bound(upper)?,
            declaration: match decl {
                1 => Declaration::SelfDeclared,
                2 => Declaration::GuardianDeclared,
                3 => Declaration::Confirmed,
                _ => Declaration::Unknown,
            },
        }),
        1 => Err(AgeRangeError::Unsupported),
        2 => Ok(AgeRangeOutcome::NotShared("declinedSharing")),
        3 => Ok(AgeRangeOutcome::NotShared("notAvailable")),
        4 => Ok(AgeRangeOutcome::NotShared("declinedOnboarding")),
        5 => Err(AgeRangeError::Internal("invalidRequest")),
        6 => Err(AgeRangeError::Internal("invalidAccount")),
        7 => Err(AgeRangeError::Internal("network")),
        8 => Err(AgeRangeError::Internal("no_view_controller")),
        _ => Err(AgeRangeError::Internal("age_range")),
    }
}

#[cfg(target_os = "ios")]
mod imp {
    use super::decode;
    use crate::contract::{AGE_GATES, AgeRange, AgeRangeOutcome};
    use crate::error::AgeRangeError;

    // SAFETY: `ios/fandhe_ios_age_range.swift` が `@_cdecl` で定義する C ABI（`build.rs` が iOS のみコンパイル・リンクする）。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_age_range_request(
            gate1: i32,
            gate2: i32,
            gate3: i32,
            out_lower: *mut i32,
            out_upper: *mut i32,
            out_decl: *mut i32,
        ) -> i32;
    }

    /// DeclaredAgeRange による実装。
    pub(super) struct IosAgeRange;

    impl AgeRange for IosAgeRange {
        #[allow(unsafe_code)]
        fn request(&self) -> Result<AgeRangeOutcome, AgeRangeError> {
            let (mut lower, mut upper, mut decl) = (-1i32, -1i32, 0i32);
            let [g1, g2, g3] = AGE_GATES.map(i32::from);
            // SAFETY: 出力の 3 つは呼び出しの間生存する書き込み先で、Swift は戻る前にだけ書き、保持しない。
            let code = unsafe {
                fandhe_ios_age_range_request(g1, g2, g3, &mut lower, &mut upper, &mut decl)
            };
            decode(code, lower, upper, decl)
        }
    }
}

/// iOS の実装を返す。ホスト（テスト）では `UnsupportedAgeRange`。
pub(crate) fn implementation() -> Box<dyn crate::contract::AgeRange> {
    #[cfg(target_os = "ios")]
    {
        Box::new(imp::IosAgeRange)
    }
    #[cfg(not(target_os = "ios"))]
    {
        Box::new(crate::contract::UnsupportedAgeRange)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_keeps_missing_bounds_as_none() {
        assert_eq!(
            decode(0, 18, -1, 1),
            Ok(AgeRangeOutcome::Shared {
                lower: Some(18),
                upper: None,
                declaration: Declaration::SelfDeclared,
            })
        );
        assert_eq!(
            decode(0, -1, 12, 9),
            Ok(AgeRangeOutcome::Shared {
                lower: None,
                upper: Some(12),
                declaration: Declaration::Unknown,
            })
        );
    }

    #[test]
    fn out_of_range_bound_is_failure() {
        for v in [-2, 256, i32::MAX] {
            assert_eq!(
                decode(0, v, -1, 1),
                Err(AgeRangeError::Internal("age_range bound"))
            );
        }
    }

    #[test]
    fn cancels_failures_and_unsupported_stay_distinct() {
        assert_eq!(decode(1, 0, 0, 0), Err(AgeRangeError::Unsupported));
        for (c, n) in [
            (2, "declinedSharing"),
            (3, "notAvailable"),
            (4, "declinedOnboarding"),
        ] {
            assert_eq!(decode(c, 18, -1, 1), Ok(AgeRangeOutcome::NotShared(n)));
        }
        for (c, n) in [
            (5, "invalidRequest"),
            (6, "invalidAccount"),
            (7, "network"),
            (8, "no_view_controller"),
            (9, "age_range"),
            (-1, "age_range"),
        ] {
            assert_eq!(decode(c, 18, -1, 1), Err(AgeRangeError::Internal(n)));
        }
    }
}

//! iOS 向け端末・アプリの真正性証明（DeviceCheck の `DCAppAttestService`）。
//! `driver` の iOS 経路から、ドライバのワーカースレッド（`app-attest`）で呼ばれ、
//! `ios/fandhe_ios_app_attest.m` を C ABI で呼ぶ。契約の SSOT は `crate::contract`、コード表は `.m` の冒頭。
//!
//! 証明データは attestation object（CBOR）1 件で、[`Attestation`] の 1 要素として返す（中身は解釈しない）。
//! 長さは [`MAX_TOTAL_BYTES`] を上限に Rust が確保した領域へ `.m` が写す。
//!
//! 守る範囲: 失敗・非対応を成功に畳まないこと、期限後の結果を成功にしないこと、FFI に渡す長さの上限。
//! 守らない範囲: 鍵の削除（App Attest に消す API が無い）、`serverUnavailable` の再試行。
//! 鍵は 1 インストールで 1 つを使い回す（決めごとは `crate::contract` の「資源の解放」）。
//! シミュレータは `isSupported` が NO のため `Unsupported`。

#[cfg(any(target_os = "ios", test))]
use crate::contract::{Attestation, KEYSTORE, SERVER_UNAVAILABLE, TIMEOUT, TOO_LARGE};
#[cfg(any(target_os = "ios", test))]
use crate::error::AppAttestError;

/// その他の失敗の識別子（文言はドライバの `to_failure` が固定文言にする）。
#[cfg(any(target_os = "ios", test))]
const FAILED: &str = "app_attest";

/// `.m` の戻りコードを契約へ写す。`len` は `bytes` の有効長で、0 以外のコードでは見ない。
#[cfg(any(target_os = "ios", test))]
fn decode_code(code: i32, bytes: &[u8], len: usize) -> Result<Attestation, AppAttestError> {
    match code {
        0 => bytes
            .get(..len)
            .map(|b| Attestation {
                certs: vec![b.to_vec()],
            })
            .ok_or(AppAttestError::Internal(FAILED)),
        1 => Err(AppAttestError::Unsupported),
        2 => Err(AppAttestError::InvalidInput),
        3 => Err(AppAttestError::Internal(KEYSTORE)),
        4 => Err(AppAttestError::Internal(SERVER_UNAVAILABLE)),
        5 => Err(AppAttestError::Internal(TIMEOUT)),
        6 => Err(AppAttestError::Internal(TOO_LARGE)),
        _ => Err(AppAttestError::Internal(FAILED)),
    }
}

#[cfg(target_os = "ios")]
mod imp {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{FAILED, decode_code};
    use crate::contract::{AppAttest, Attestation, Challenge, MAX_TOTAL_BYTES};
    use crate::error::AppAttestError;

    // SAFETY: `ios/fandhe_ios_app_attest.m` が定義する C ABI（`build.rs` が iOS ターゲットのみコンパイル・リンクする）。
    // 契約は同 .m 冒頭コメント。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_app_attest_random(buf: *mut u8, len: usize) -> i32;
        fn fandhe_ios_app_attest_attest(
            challenge: *const u8,
            challenge_len: usize,
            timeout_ms: u64,
            out: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
        ) -> i32;
    }

    /// `DCAppAttestService` による `AppAttest` 実装。
    struct IosAppAttest;

    impl AppAttest for IosAppAttest {
        #[allow(unsafe_code)]
        fn fill_random(&self, buf: &mut [u8]) -> Result<(), AppAttestError> {
            // SAFETY: `buf` は呼び出しの間だけ有効な `len` バイトの書き込み領域。`.m` は戻る前にだけ書く。
            match unsafe { fandhe_ios_app_attest_random(buf.as_mut_ptr(), buf.len()) } {
                0 => Ok(()),
                _ => Err(AppAttestError::Internal(FAILED)),
            }
        }

        #[allow(unsafe_code)]
        fn attest(
            &self,
            challenge: &Challenge,
            remaining: Duration,
        ) -> Result<Attestation, AppAttestError> {
            let c = challenge.as_bytes();
            let timeout_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
            let mut out = vec![0u8; MAX_TOTAL_BYTES];
            let mut len = 0usize;
            // SAFETY: `c`・`out`・`len` は呼び出しの間だけ有効。`.m` は semaphore を受けた後、戻る前に
            // `out_cap` 以内だけを書き、遅れて来る OS の completion は自身の `__block` 変数にしか触れない。
            let code = unsafe {
                fandhe_ios_app_attest_attest(
                    c.as_ptr(),
                    c.len(),
                    timeout_ms,
                    out.as_mut_ptr(),
                    out.len(),
                    &mut len,
                )
            };
            decode_code(code, &out, len)
        }
    }

    /// iOS の実装を返す。
    pub(crate) fn implementation() -> Arc<dyn AppAttest> {
        Arc::new(IosAppAttest)
    }
}

#[cfg(target_os = "ios")]
pub(crate) use imp::implementation;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_is_one_object_of_reported_length() {
        let a = decode_code(0, &[7, 8, 9, 0], 3).unwrap();
        assert_eq!(a.certs, vec![vec![7, 8, 9]]);
    }

    #[test]
    fn length_beyond_buffer_is_failure() {
        assert_eq!(
            decode_code(0, &[1, 2], 3),
            Err(AppAttestError::Internal(FAILED))
        );
    }

    #[test]
    fn codes_map_to_errors_and_never_succeed() {
        let cases = [
            (1, AppAttestError::Unsupported),
            (2, AppAttestError::InvalidInput),
            (3, AppAttestError::Internal(KEYSTORE)),
            (4, AppAttestError::Internal(SERVER_UNAVAILABLE)),
            (5, AppAttestError::Internal(TIMEOUT)),
            (6, AppAttestError::Internal(TOO_LARGE)),
            (7, AppAttestError::Internal(FAILED)),
            (-1, AppAttestError::Internal(FAILED)),
            (99, AppAttestError::Internal(FAILED)),
        ];
        for (code, expect) in cases {
            assert_eq!(decode_code(code, &[1, 2, 3], 3), Err(expect), "{code}");
        }
    }

    #[test]
    fn zero_byte_object_is_empty_failure() {
        let a = decode_code(0, &[], 0).unwrap();
        assert_eq!(
            crate::contract::check_result(a),
            Err(AppAttestError::Internal(crate::contract::EMPTY))
        );
    }

    /// `.m` の写し: 長さ 0 は `src` が NULL でも `out` に触れず長さ 0 を返し、上限超過は 6 で書かない。
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    #[test]
    #[allow(unsafe_code)]
    fn copy_handles_zero_length_and_cap() {
        // SAFETY: `ios/fandhe_ios_app_attest.m` が定義する C ABI。契約は同 .m 冒頭コメント。
        unsafe extern "C" {
            fn fandhe_ios_app_attest_copy(
                src: *const u8,
                len: usize,
                out: *mut u8,
                out_cap: usize,
                out_len: *mut usize,
            ) -> i32;
        }
        let copy = |src: *const u8, len: usize, out: &mut [u8; 4], out_len: &mut usize| {
            // SAFETY: `src` は NULL（`len` 0）か `len` バイト以上の読める領域、`out` は 4 バイト。
            unsafe { fandhe_ios_app_attest_copy(src, len, out.as_mut_ptr(), out.len(), out_len) }
        };
        let (mut out, mut len) = ([9u8; 4], 7usize);
        assert_eq!(copy(std::ptr::null(), 0, &mut out, &mut len), 0);
        assert_eq!((out, len), ([9; 4], 0));
        let src = [1u8, 2, 3, 4, 5];
        assert_eq!(copy(src.as_ptr(), 5, &mut out, &mut len), 6);
        assert_eq!((out, len), ([9; 4], 0));
        assert_eq!(copy(src.as_ptr(), 3, &mut out, &mut len), 0);
        assert_eq!((out, len), ([1, 2, 3, 9], 3));
    }

    /// シミュレータで実の `DCAppAttestService` を呼ぶ（`xcrun simctl spawn` でテストバイナリを回す）。
    /// `isSupported` が NO なので非対応になり、乱数は OS から取れる。
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    #[test]
    fn simulator_is_unsupported_and_random_works() {
        use crate::contract::{ATTEST_DEADLINE, validate_challenge};
        let imp = implementation();
        let mut buf = [0u8; 32];
        imp.fill_random(&mut buf).unwrap();
        assert_ne!(buf, [0u8; 32]);
        let c = validate_challenge(&buf).unwrap();
        assert_eq!(
            imp.attest(&c, ATTEST_DEADLINE),
            Err(AppAttestError::Unsupported)
        );
    }
}

//! iOS の App Attest の実装。`ios/fandhe_ios_app_attest.m`（`build.rs` が iOS でだけコンパイルする）を
//! C ABI で呼んで [`Backend`] を作り、鍵の状態機械 [`KeyMachine`] をプロセスに 1 つ持つ。
//! 戻りコードの写像と保存の形式はホストでも試験するため、モジュールは `cfg(any(ios, test))`。
//!
//! - 前提: App ID に App Attest の capability を付けたプロファイルで署名する（宣言は `Cargo.toml`）
//! - `.m` の OS の操作は完了まで返らない。呼ぶのは状態機械の専用スレッドだけ（main を塞がない）
//! - keyId・challenge・証明データはログ・画面・`Debug` に出さない

use crate::ios_key::{KeyId, LoadError, OsError, Stored};

/// keyId（base64 の 44 文字）を受け取る上限。超える値は OS の仕様外として失敗にする。
const KEY_CAP: usize = 1024;
/// 保存の中身（印 1 バイト + keyId）の上限。
const STORE_CAP: usize = 1 + KEY_CAP;

/// `.m` の 0 以外の戻りコードを写す。未知のコードは `Other` に倒し、成功を作らない。
pub(crate) fn os_error(code: i32) -> OsError {
    match code {
        1 => OsError::FeatureUnsupported,
        2 => OsError::InvalidInput,
        3 => OsError::InvalidKey,
        4 => OsError::ServerUnavailable,
        6 => OsError::Unusable,
        _ => OsError::Other,
    }
}

/// `.m` の出力（戻りコード・`cap` 長の受け口・結果の全長）を結果にする。全長が受け口を超えたら `TooLarge`。
pub(crate) fn output(code: i32, mut buf: Vec<u8>, len: usize) -> Result<Vec<u8>, OsError> {
    if code != 0 {
        return Err(os_error(code));
    }
    if len > buf.len() {
        return Err(OsError::TooLarge);
    }
    buf.truncate(len);
    Ok(buf)
}

/// OS が返した keyId の検査。空・UTF-8 でない・上限超過は `Unusable`（保存して使い回すため切り詰めない）。
pub(crate) fn key_id(out: Result<Vec<u8>, OsError>) -> Result<KeyId, OsError> {
    match out {
        Ok(b) if b.is_empty() => Err(OsError::Unusable),
        Ok(b) => String::from_utf8(b)
            .map(KeyId)
            .map_err(|_| OsError::Unusable),
        Err(OsError::TooLarge) => Err(OsError::Unusable),
        Err(e) => Err(e),
    }
}

/// 保存の形式: 印 1 バイト（`G` 生成済み・`A` attest 済み）と keyId の UTF-8。
pub(crate) fn encode(s: &Stored) -> Vec<u8> {
    let (tag, KeyId(k)) = match s {
        Stored::Generated(k) => (b'G', k),
        Stored::Attested(k) => (b'A', k),
    };
    let mut v = Vec::with_capacity(1 + k.len());
    v.push(tag);
    v.extend_from_slice(k.as_bytes());
    v
}

/// [`encode`] の逆。形式に合わないものは `Corrupt`（状態機械が保存を消して「なし」にする）。
pub(crate) fn decode(b: &[u8]) -> Result<Stored, LoadError> {
    let (tag, rest) = b.split_first().ok_or(LoadError::Corrupt)?;
    let k = std::str::from_utf8(rest)
        .ok()
        .filter(|k| !k.is_empty())
        .map(|k| KeyId(k.to_owned()))
        .ok_or(LoadError::Corrupt)?;
    match tag {
        b'G' => Ok(Stored::Generated(k)),
        b'A' => Ok(Stored::Attested(k)),
        _ => Err(LoadError::Corrupt),
    }
}

/// `.m` の読み込みの戻りコード（0 読めた・1 無い・それ以外は読めない）と出力を結果にする。
pub(crate) fn loaded(code: i32, buf: Vec<u8>, len: usize) -> Result<Option<Stored>, LoadError> {
    match code {
        0 => match output(0, buf, len) {
            Ok(b) => decode(&b).map(Some),
            Err(_) => Err(LoadError::Corrupt),
        },
        1 => Ok(None),
        _ => Err(LoadError::Unreadable),
    }
}

#[cfg(target_os = "ios")]
mod ffi {
    // SAFETY: `ios/fandhe_ios_app_attest.m`（`build.rs` が iOS でだけコンパイルする）が定義する C ABI。
    // 契約は `.m` 冒頭（ポインタは呼び出しの間だけ使い保持しない・出力は `cap` 以下のときだけ書く）。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_app_attest_supported() -> bool;
        fn fandhe_ios_app_attest_generate_key(out: *mut u8, cap: usize, out_len: *mut usize)
        -> i32;
        fn fandhe_ios_app_attest_prove(
            assertion: bool,
            key: *const u8,
            key_len: usize,
            challenge: *const u8,
            challenge_len: usize,
            out: *mut u8,
            cap: usize,
            out_len: *mut usize,
        ) -> i32;
        fn fandhe_ios_app_attest_load(out: *mut u8, cap: usize, out_len: *mut usize) -> i32;
        fn fandhe_ios_app_attest_store(data: *const u8, len: usize) -> i32;
        fn fandhe_ios_app_attest_random(buf: *mut u8, len: usize);
    }

    /// `cap` 長の受け口を作って `f` に渡し、戻りコード・受け口・全長を返す。
    fn with_out(
        cap: usize,
        f: impl FnOnce(*mut u8, usize, *mut usize) -> i32,
    ) -> (i32, Vec<u8>, usize) {
        let mut buf = vec![0u8; cap];
        let mut len = 0usize;
        let code = f(buf.as_mut_ptr(), buf.len(), &mut len);
        (code, buf, len)
    }

    #[allow(unsafe_code)]
    pub(super) fn supported() -> bool {
        // SAFETY: 引数なし・値の戻り値だけ。
        unsafe { fandhe_ios_app_attest_supported() }
    }

    #[allow(unsafe_code)]
    pub(super) fn generate_key(cap: usize) -> (i32, Vec<u8>, usize) {
        // SAFETY: `out` は `cap` バイトの書き込み先、`out_len` は有効な `usize`。どちらも `with_out` の中で生き、
        // `.m` は完了を待って書いてから戻る。
        with_out(cap, |out, cap, len| unsafe {
            fandhe_ios_app_attest_generate_key(out, cap, len)
        })
    }

    #[allow(unsafe_code)]
    pub(super) fn prove(
        assertion: bool,
        key: &[u8],
        challenge: &[u8],
        cap: usize,
    ) -> (i32, Vec<u8>, usize) {
        // SAFETY: `key`・`challenge` は有効なスライス、`out` は `cap` バイトの書き込み先、`out_len` は有効な
        // `usize`。`.m` は完了を待って書いてから戻り、どのポインタも保持しない。
        with_out(cap, |out, cap, len| unsafe {
            fandhe_ios_app_attest_prove(
                assertion,
                key.as_ptr(),
                key.len(),
                challenge.as_ptr(),
                challenge.len(),
                out,
                cap,
                len,
            )
        })
    }

    #[allow(unsafe_code)]
    pub(super) fn load(cap: usize) -> (i32, Vec<u8>, usize) {
        // SAFETY: `out` は `cap` バイトの書き込み先、`out_len` は有効な `usize`。呼び出しの間だけ使う。
        with_out(cap, |out, cap, len| unsafe {
            fandhe_ios_app_attest_load(out, cap, len)
        })
    }

    #[allow(unsafe_code)]
    pub(super) fn store(data: &[u8]) -> i32 {
        // SAFETY: `data` は有効なスライスで、`.m` は呼び出しの間だけ読む。空なら読まずに保存を消す。
        unsafe { fandhe_ios_app_attest_store(data.as_ptr(), data.len()) }
    }

    #[allow(unsafe_code)]
    pub(super) fn random(buf: &mut [u8]) {
        // SAFETY: `buf` は有効な可変スライスで、`.m` は `len` バイトだけ書く（`arc4random_buf`）。
        unsafe { fandhe_ios_app_attest_random(buf.as_mut_ptr(), buf.len()) }
    }
}

#[cfg(target_os = "ios")]
pub(crate) use imp::implementation;

#[cfg(target_os = "ios")]
mod imp {
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use super::*;
    use crate::contract::{AppAttest, Attested, Challenge, KeyNumber, MAX_TOTAL_BYTES};
    use crate::error::AppAttestError;
    use crate::ios_key::{Backend, KeyMachine, MIN_ATTEST_LEFT};

    struct IosBackend;

    impl IosBackend {
        fn prove(&self, assertion: bool, key: &KeyId, c: &Challenge) -> Result<Vec<u8>, OsError> {
            // 上限を 1 バイト超える受け口で、上限超過を `TooLarge` として見分ける。
            let (code, buf, len) = ffi::prove(
                assertion,
                key.0.as_bytes(),
                c.as_bytes(),
                MAX_TOTAL_BYTES + 1,
            );
            output(code, buf, len)
        }
    }

    impl Backend for IosBackend {
        fn is_supported(&self) -> bool {
            ffi::supported()
        }
        fn generate_key(&self) -> Result<KeyId, OsError> {
            let (code, buf, len) = ffi::generate_key(KEY_CAP);
            key_id(output(code, buf, len))
        }
        fn attest_key(&self, key: &KeyId, c: &Challenge) -> Result<Vec<u8>, OsError> {
            self.prove(false, key, c)
        }
        fn generate_assertion(&self, key: &KeyId, c: &Challenge) -> Result<Vec<u8>, OsError> {
            self.prove(true, key, c)
        }
        fn load(&self) -> Result<Option<Stored>, LoadError> {
            let (code, buf, len) = ffi::load(STORE_CAP);
            loaded(code, buf, len)
        }
        fn store(&self, s: Option<&Stored>) {
            // 失敗は状態機械がメモリの状態を正として扱う（設計書 3 節）。
            let _ = ffi::store(&s.map(encode).unwrap_or_default());
        }
    }

    /// プロセスに 1 つの状態機械。画面の破棄・Activity の作り直しでは捨てない。
    fn machine() -> &'static KeyMachine {
        static MACHINE: OnceLock<KeyMachine> = OnceLock::new();
        MACHINE.get_or_init(|| KeyMachine::new(IosBackend, MIN_ATTEST_LEFT))
    }

    struct IosAppAttest;

    impl AppAttest for IosAppAttest {
        fn fill_random(&self, buf: &mut [u8]) -> Result<(), AppAttestError> {
            ffi::random(buf);
            Ok(())
        }
        fn attest(&self, c: &Challenge, remaining: Duration) -> Result<Attested, AppAttestError> {
            machine().attest(c, remaining)
        }
        fn discard_key(&self, key: KeyNumber) {
            machine().discard_key(key);
        }
        fn discard_current_key(&self) {
            machine().discard_current_key();
        }
    }

    /// iOS の実装を返す（`driver` の dispatch から呼ばれる）。
    pub(crate) fn implementation() -> Arc<dyn AppAttest> {
        Arc::new(IosAppAttest)
    }

    /// シミュレータは App Attest に対応しない。非対応を返し、OS の鍵の操作を呼ばないこと。
    #[cfg(test)]
    #[test]
    fn simulator_reports_unsupported_without_touching_keys() {
        if !cfg!(target_abi = "sim") {
            return;
        }
        assert!(!ffi::supported());
        let c = crate::contract::validate_challenge(&[7; 32]).unwrap();
        assert_eq!(
            implementation()
                .attest(&c, Duration::from_secs(30))
                .unwrap_err(),
            AppAttestError::Unsupported
        );
    }

    /// 実際の置き場へ書いて読み、消す（シミュレータの使い捨ての端末で回す）。
    #[cfg(test)]
    #[test]
    fn store_round_trip_on_simulator() {
        if !cfg!(target_abi = "sim") {
            return;
        }
        let b = IosBackend;
        for s in [
            Stored::Generated(KeyId("k1".into())),
            Stored::Attested(KeyId("k1".into())),
        ] {
            assert_eq!(ffi::store(&encode(&s)), 0);
            assert_eq!(b.load(), Ok(Some(s)));
        }
        assert_eq!(ffi::store(&[]), 0);
        assert_eq!(b.load(), Ok(None));
        assert_eq!(ffi::store(&[]), 0, "無い保存を消しても成功");
        assert_eq!(ffi::store(b"X?"), 0);
        assert_eq!(b.load(), Err(LoadError::Corrupt));
        assert_eq!(ffi::store(&[]), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_table() {
        for (code, want) in [
            (1, OsError::FeatureUnsupported),
            (2, OsError::InvalidInput),
            (3, OsError::InvalidKey),
            (4, OsError::ServerUnavailable),
            (5, OsError::Other),
            (6, OsError::Unusable),
            (-1, OsError::Other),
            (i32::MAX, OsError::Other),
        ] {
            assert_eq!(os_error(code), want);
            assert_eq!(
                output(code, vec![1; 4], 4),
                Err(want),
                "失敗コードで出力を使わない"
            );
        }
    }

    #[test]
    fn output_is_cut_to_its_length_and_overflow_is_too_large() {
        assert_eq!(output(0, vec![1, 2, 3, 0], 3), Ok(vec![1, 2, 3]));
        assert_eq!(output(0, vec![0; 4], 0), Ok(vec![]));
        assert_eq!(output(0, vec![0; 4], 5), Err(OsError::TooLarge));
    }

    #[test]
    fn key_ids_are_never_truncated_or_empty() {
        assert_eq!(key_id(Ok(b"k1".to_vec())), Ok(KeyId("k1".into())));
        assert_eq!(key_id(Ok(vec![])), Err(OsError::Unusable));
        assert_eq!(key_id(Ok(vec![0xFF])), Err(OsError::Unusable));
        assert_eq!(key_id(output(0, vec![0; 2], 3)), Err(OsError::Unusable));
        assert_eq!(key_id(Err(OsError::InvalidKey)), Err(OsError::InvalidKey));
    }

    #[test]
    fn stored_round_trips_and_bad_bytes_are_corrupt() {
        for s in [
            Stored::Generated(KeyId("k1".into())),
            Stored::Attested(KeyId("k2".into())),
        ] {
            assert_eq!(decode(&encode(&s)), Ok(s));
        }
        for bad in [&b""[..], b"G", b"A", b"Xk1", b"G\xFF"] {
            assert_eq!(decode(bad), Err(LoadError::Corrupt), "{bad:?}");
        }
    }

    #[test]
    fn load_codes() {
        assert_eq!(
            loaded(0, b"Ak1".to_vec(), 3),
            Ok(Some(Stored::Attested(KeyId("k1".into()))))
        );
        assert_eq!(
            loaded(0, vec![0; 3], 4),
            Err(LoadError::Corrupt),
            "上限超過は壊れた扱い"
        );
        assert_eq!(loaded(1, vec![], 0), Ok(None));
        for code in [2, -1, 9] {
            assert_eq!(loaded(code, vec![], 0), Err(LoadError::Unreadable));
        }
    }
}

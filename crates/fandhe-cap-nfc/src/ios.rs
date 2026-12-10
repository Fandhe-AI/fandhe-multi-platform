//! iOS 向け NFC タグ読み取り実装。`driver::platform_nfc` の iOS 経路から [`implementation`] が呼ばれ、
//! `ios/fandhe_ios_nfc.m`（CoreNFC `NFCNDEFReaderSession`）を C ABI で呼ぶ。
//! 待ち合わせ・期限・結果コードの写像は Android と共通の `crate::bridge`。OS の理由とコードの対応は `.m` に置く。
//! `unsafe` はこの FFI 宣言と受け口に閉じる。タグの中身・UID・OS のエラー文はログに出さない。

use std::sync::Arc;
use std::time::Duration;

use crate::bridge::{CODE_TOO_LARGE, Outcome, SLOT, read_with};
use crate::contract::{MAX_NDEF_BYTES, NfcReader};

// SAFETY: `ios/fandhe_ios_nfc.m` が定義する C ABI。引数は値渡しだけで、どちらも main queue へ積んで 0 を返す。
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_nfc_start(request_id: u64, max_bytes: u32) -> i32;
    fn fandhe_ios_nfc_cancel(request_id: u64) -> i32;
}

struct IosNfcReader;

impl NfcReader for IosNfcReader {
    #[allow(unsafe_code)]
    fn read_one(&self, remaining: Duration) -> Outcome {
        let max_bytes = MAX_NDEF_BYTES.min(u32::MAX as usize) as u32;
        read_with(
            &SLOT,
            remaining,
            // SAFETY: 値渡しの整数だけでポインタを渡さない。
            |id| unsafe { fandhe_ios_nfc_start(id, max_bytes) } == 0,
            // SAFETY: 同上。
            |id| unsafe { fandhe_ios_nfc_cancel(id) } == 0,
        )
    }
}

/// iOS の実装を返す。`driver::platform_nfc` は iOS の cfg 内でだけ呼ぶ。
pub(crate) fn implementation() -> Arc<dyn NfcReader> {
    Arc::new(IosNfcReader)
}

/// `.m` が要求ごとに 1 回だけ結果を渡す受け口。上限を超える領域はコピーせず `TOO_LARGE` にする。
///
/// # Safety 前提（`.m` の保証）
///
/// `bytes` は NULL か、`len` バイトが読める領域で、この呼び出しの間だけ有効。戻る前にコピーする。
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_nfc_complete(request_id: u64, code: i32, bytes: *const u8, len: usize) {
    let reply = if bytes.is_null() {
        (code, None)
    } else if len > MAX_NDEF_BYTES {
        (CODE_TOO_LARGE, None)
    } else {
        // SAFETY: `.m` は `bytes` が `len` バイト読める NSData の領域であることを呼び出しの間保証する。直後にコピーする。
        (
            code,
            Some(unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec()),
        )
    };
    SLOT.deliver(request_id, reply);
}

//! iOS の実装。`ios/fandhe_ios_cloud_kv_sync.m`（`NSUbiquitousKeyValueStore`）を C ABI で呼ぶ。契約は `.m` の冒頭。
//!
//! 外部変更は `.m` の observer が [`fandhe_rust_cloud_kv_sync_changed`] を呼び、ここで溜めて再描画を起こす。
//! observer はプロセスの終わりまで外さない（画面を閉じた後の通知は溜まるだけで、上限を超えた古いものは捨てる）。

use std::sync::Mutex;

use crate::contract::{ChangeReason, CloudKvSync, ExternalChange};
use crate::error::CloudKvSyncError;

// ponytail: 取り出されない間の上限。画面が開いている間は毎フレーム取り出すため、通常は届かない。
const MAX_PENDING: usize = 64;

static PENDING: Mutex<Vec<ExternalChange>> = Mutex::new(Vec::new());

// SAFETY: `ios/fandhe_ios_cloud_kv_sync.m`（`build.rs` が iOS でコンパイルする）が定義する C ABI。契約は `.m` の冒頭。
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_cloud_kv_sync_start();
    fn fandhe_ios_cloud_kv_sync_set(
        key: *const u8,
        key_len: usize,
        val: *const u8,
        val_len: usize,
    ) -> i32;
    fn fandhe_ios_cloud_kv_sync_get(
        key: *const u8,
        key_len: usize,
        out: *mut *mut u8,
        out_len: *mut usize,
    ) -> i32;
    fn fandhe_ios_cloud_kv_sync_free(p: *mut u8);
}

/// `.m` の observer から呼ばれる受け口。`keys` は変わったキーを `\n` で区切った UTF-8（呼び出しの間だけ有効）。
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_cloud_kv_sync_changed(reason: i32, keys: *const u8, len: usize) {
    let keys = if keys.is_null() || len == 0 {
        Vec::new()
    } else {
        // SAFETY: `.m` は呼び出しの間有効な `len` バイトの領域を渡す。
        let bytes = unsafe { std::slice::from_raw_parts(keys, len) };
        String::from_utf8_lossy(bytes)
            .split('\n')
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut q = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= MAX_PENDING {
        q.remove(0);
    }
    q.push(ExternalChange {
        reason: ChangeReason::from_raw(reason),
        keys,
    });
    drop(q);
    fandhe_runtime::request_repaint();
}

struct IosCloudKvSync;

impl CloudKvSync for IosCloudKvSync {
    #[allow(unsafe_code)]
    fn set_string(&self, key: &str, value: &str) -> Result<(), CloudKvSyncError> {
        // SAFETY: 両方とも呼び出しの間有効な UTF-8 のスライス。`.m` は保持しない。
        let rc = unsafe {
            fandhe_ios_cloud_kv_sync_set(key.as_ptr(), key.len(), value.as_ptr(), value.len())
        };
        match rc {
            0 => Ok(()),
            1 => Err(CloudKvSyncError::SyncFailed),
            _ => Err(CloudKvSyncError::Internal),
        }
    }

    #[allow(unsafe_code)]
    fn string(&self, key: &str) -> Result<Option<String>, CloudKvSyncError> {
        let mut out: *mut u8 = std::ptr::null_mut();
        let mut len = 0usize;
        // SAFETY: `key` は呼び出しの間有効。`out` / `len` はローカル変数への排他ポインタ。
        let rc =
            unsafe { fandhe_ios_cloud_kv_sync_get(key.as_ptr(), key.len(), &mut out, &mut len) };
        match rc {
            0 if !out.is_null() => {
                // SAFETY: rc = 0 のとき `out` は `.m` が確保した `len` バイトで、下の free まで有効。
                let bytes = unsafe { std::slice::from_raw_parts(out, len) }.to_vec();
                // SAFETY: `.m` が確保した領域を 1 回だけ返す。
                unsafe { fandhe_ios_cloud_kv_sync_free(out) };
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|_| CloudKvSyncError::Internal)
            }
            1 => Ok(None),
            2 => Err(CloudKvSyncError::NotText),
            _ => Err(CloudKvSyncError::Internal),
        }
    }

    fn take_external_changes(&self) -> Vec<ExternalChange> {
        std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// iOS の実装を返す。最初の呼び出しで外部変更の受信を始める（`.m` 側で 1 回だけ）。
#[allow(unsafe_code)]
pub(crate) fn implementation() -> Box<dyn CloudKvSync> {
    // SAFETY: 引数なし。`.m` は dispatch_once で 1 回だけ observer を付ける。
    unsafe { fandhe_ios_cloud_kv_sync_start() };
    Box::new(IosCloudKvSync)
}

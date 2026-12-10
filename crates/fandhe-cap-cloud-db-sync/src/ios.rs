//! iOS 向け実装（CloudKit のプライベートデータベース）。`ios/fandhe_ios_cloud_db_sync.m` を C ABI 経由で呼ぶ。
//! 戻りコードの意味は `.m` 冒頭の契約、写像は [`decode`]。契約の正は `contract.rs`。
//!
//! 前提: iCloud（CloudKit）の entitlement とコンテナ ID は宣言（`Cargo.toml`）から gen が `.app` に載せる。
//! App ID に同じ capability とコンテナが無ければ、署名・インストールか CloudKit の呼び出しで失敗する。
//! 再描画: OS の completion は semaphore で同じワーカーへ戻るだけで、画面へ結果を入れるのは
//! `driver` の `CompletionSender`（そこで再描画が起きる）。

use std::sync::Arc;
#[cfg(target_os = "ios")]
use std::time::Duration;

#[cfg(not(target_os = "ios"))]
use crate::contract::UnsupportedCloudDb;
use crate::contract::{AccountIssue, CloudDb, CloudDbError, MAX_TEXT_BYTES, validate_text};

// SAFETY: `ios/fandhe_ios_cloud_db_sync.m` が定義する C ABI（`build.rs` が iOS ターゲットだけでコンパイル・
// リンクする）。契約は同 .m 冒頭コメント。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_cloud_db_save(timeout_ms: u64, text: *const u8, len: usize) -> i32;
    fn fandhe_ios_cloud_db_fetch(
        timeout_ms: u64,
        buf: *mut u8,
        cap: usize,
        out_len: *mut usize,
    ) -> i32;
}

/// `.m` の戻りコードを契約へ写す。`Ok(true)` は成功、`Ok(false)` はレコードが無い（取得だけ）。
/// 知らないコードは [`CloudDbError::Failed`]（成功へ倒さない）。
fn decode(code: i32) -> Result<bool, CloudDbError> {
    match code {
        0 => Ok(true),
        1 => Ok(false),
        2 => Err(CloudDbError::Account(AccountIssue::NoAccount)),
        3 => Err(CloudDbError::Account(AccountIssue::Restricted)),
        4 => Err(CloudDbError::Account(AccountIssue::CouldNotDetermine)),
        5 => Err(CloudDbError::Account(AccountIssue::TemporarilyUnavailable)),
        6 => Err(CloudDbError::Conflict),
        7 => Err(CloudDbError::Timeout),
        _ => Err(CloudDbError::Failed),
    }
}

/// 保存の手順。入力を検査してから `call`（OS 呼び出し、引数は検査済みの UTF-8）を呼ぶ。
fn save_with(text: &str, call: impl FnOnce(&[u8]) -> i32) -> Result<(), CloudDbError> {
    let text = validate_text(text)?;
    match decode(call(text.as_bytes()))? {
        true => Ok(()),
        // 保存は 1 を返さない。返ったら契約外として失敗に倒す。
        false => Err(CloudDbError::Failed),
    }
}

/// 取得の手順。`call` は [`MAX_TEXT_BYTES`] の領域へ書き、書いた長さを第 2 引数へ入れる。
fn fetch_with(
    call: impl FnOnce(&mut [u8], &mut usize) -> i32,
) -> Result<Option<String>, CloudDbError> {
    let mut buf = vec![0u8; MAX_TEXT_BYTES];
    let mut len = 0usize;
    if !decode(call(&mut buf, &mut len))? {
        return Ok(None);
    }
    buf.truncate(len.min(MAX_TEXT_BYTES));
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| CloudDbError::Failed)
}

#[cfg(target_os = "ios")]
fn millis(timeout: Duration) -> u64 {
    u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)
}

/// CloudKit による `CloudDb` 実装。
#[cfg(target_os = "ios")]
struct IosCloudDb;

#[cfg(target_os = "ios")]
impl CloudDb for IosCloudDb {
    #[allow(unsafe_code)]
    fn save_text(&self, text: &str, timeout: Duration) -> Result<(), CloudDbError> {
        save_with(text, |bytes| {
            // SAFETY: `bytes` は呼び出しの間だけ有効な UTF-8。`.m` は戻る前にだけ読み、保持しない。
            unsafe { fandhe_ios_cloud_db_save(millis(timeout), bytes.as_ptr(), bytes.len()) }
        })
    }

    #[allow(unsafe_code)]
    fn fetch_text(&self, timeout: Duration) -> Result<Option<String>, CloudDbError> {
        fetch_with(|buf, len| {
            // SAFETY: `buf` は `cap` バイトの書き込み可能な領域、`len` は呼び出し元の変数。どちらも呼び出しの
            // 間だけ有効で、`.m` は戻る前の呼び出しスレッドでだけ書く（遅れて来る completion は触れない）。
            unsafe { fandhe_ios_cloud_db_fetch(millis(timeout), buf.as_mut_ptr(), buf.len(), len) }
        })
    }
}

/// iOS は CloudKit、ホストの test ビルドは非対応を返す。
pub(crate) fn implementation() -> Arc<dyn CloudDb> {
    #[cfg(target_os = "ios")]
    {
        Arc::new(IosCloudDb)
    }
    #[cfg(not(target_os = "ios"))]
    {
        Arc::new(UnsupportedCloudDb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_maps_every_code_and_fails_closed() {
        assert_eq!(decode(0), Ok(true));
        assert_eq!(decode(1), Ok(false));
        assert_eq!(
            decode(2),
            Err(CloudDbError::Account(AccountIssue::NoAccount))
        );
        assert_eq!(
            decode(3),
            Err(CloudDbError::Account(AccountIssue::Restricted))
        );
        assert_eq!(
            decode(4),
            Err(CloudDbError::Account(AccountIssue::CouldNotDetermine))
        );
        assert_eq!(
            decode(5),
            Err(CloudDbError::Account(AccountIssue::TemporarilyUnavailable))
        );
        assert_eq!(decode(6), Err(CloudDbError::Conflict));
        assert_eq!(decode(7), Err(CloudDbError::Timeout));
        for c in [8, 9, -1, i32::MAX] {
            assert_eq!(decode(c), Err(CloudDbError::Failed), "{c}");
        }
    }

    #[test]
    fn save_rejects_blank_and_oversized_before_calling_os() {
        let over = "a".repeat(MAX_TEXT_BYTES + 1);
        for bad in ["", "  ", over.as_str()] {
            let r = save_with(bad, |_| panic!("OS を呼んではいけない"));
            assert_eq!(r, Err(CloudDbError::InvalidInput), "{}", bad.len());
        }
        let mut sent = Vec::new();
        assert_eq!(
            save_with(" a ", |b| {
                sent = b.to_vec();
                0
            }),
            Ok(())
        );
        assert_eq!(sent, b"a");
    }

    #[test]
    fn fetch_reads_empty_string_as_some_empty() {
        assert_eq!(
            fetch_with(|_, len| {
                *len = 0;
                0
            }),
            Ok(Some(String::new()))
        );
        assert_eq!(fetch_with(|_, _| 1), Ok(None));
        assert_eq!(fetch_with(|_, _| 6), Err(CloudDbError::Conflict));
    }
}

//! file-provider の iOS 実装。置き場は拡張 `FandheFileProvider`（`ios/provider/`、別プロセス）と共有する
//! App Group のコンテナの [`FOLDER_NAME`] で、読み書きは共通実装 [`DirFileProvider`]。コンテナの場所・
//! ドメインの登録・通知は `ios/fandhe_ios_file_provider.m`（C ABI）。約束は `crate::contract` の「iOS」節。

#[cfg(target_os = "ios")]
use std::sync::Arc;
use std::sync::Mutex;

use crate::contract::{DeleteOutcome, Entry, FileProvider, PutOutcome};
#[cfg(target_os = "ios")]
use crate::contract::{DirFileProvider, FOLDER_NAME, UnsupportedFileProvider};
use crate::error::FileProviderError;

/// このプロセスでドメインの登録を確かめ終えたか。確かめはこのロックで直列にする。
#[cfg(target_os = "ios")]
static REGISTERED: Mutex<bool> = Mutex::new(false);

/// 各操作の前にドメインの登録を確かめる包み。成功だけを覚え、失敗はその操作を行わず `Internal` にする。
struct Registered<P> {
    inner: P,
    done: &'static Mutex<bool>,
    register: fn() -> bool,
}

impl<P: FileProvider> Registered<P> {
    fn ensure(&self) -> Result<(), FileProviderError> {
        let mut done = self
            .done
            .lock()
            .map_err(|_| FileProviderError::Internal("file_provider domain"))?;
        if !*done {
            if !(self.register)() {
                return Err(FileProviderError::Internal("file_provider domain"));
            }
            *done = true;
        }
        Ok(())
    }
}

impl<P: FileProvider> FileProvider for Registered<P> {
    fn list(&self) -> Result<Vec<Entry>, FileProviderError> {
        self.ensure()?;
        self.inner.list()
    }
    fn put(&self, base_name: &str, content: &[u8]) -> Result<PutOutcome, FileProviderError> {
        self.ensure()?;
        self.inner.put(base_name, content)
    }
    fn delete(&self, id: &str) -> Result<DeleteOutcome, FileProviderError> {
        self.ensure()?;
        self.inner.delete(id)
    }
}

/// iOS の実装を返す。拡張が同梱されていない・App Group が取れないときは非対応（0 件の成功にしない）。
#[cfg(target_os = "ios")]
pub(crate) fn implementation() -> Arc<dyn FileProvider> {
    let Some(container) = imp::container() else {
        return Arc::new(UnsupportedFileProvider);
    };
    let notify = Box::new(|| {
        if imp::signal() {
            Ok(())
        } else {
            Err(FileProviderError::Internal("file_provider notify"))
        }
    });
    Arc::new(Registered {
        inner: DirFileProvider::new(container.join(FOLDER_NAME), notify),
        done: &REGISTERED,
        register: imp::register,
    })
}

#[cfg(target_os = "ios")]
mod imp {
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    // SAFETY: `ios/fandhe_ios_file_provider.m` が定義する C ABI（`build.rs` が iOS でコンパイル・リンクする）。
    // 契約は `.m` ファイル冒頭コメントに集約する。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_ios_file_provider_container(buf: *mut u8, cap: usize) -> usize;
        fn fandhe_ios_file_provider_register() -> i32;
        fn fandhe_ios_file_provider_signal() -> i32;
    }

    pub(super) fn container() -> Option<PathBuf> {
        // ponytail: 1024 は iOS の PATH_MAX。超えるパスは使えない扱い。
        let mut buf = vec![0u8; 1024];
        // SAFETY: `buf` は `buf.len()` バイト書ける。`.m` は cap を超えて書かない。
        #[allow(unsafe_code)]
        let n = unsafe { fandhe_ios_file_provider_container(buf.as_mut_ptr(), buf.len()) };
        if n == 0 || n > buf.len() {
            return None;
        }
        buf.truncate(n);
        Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
    }

    pub(super) fn register() -> bool {
        // SAFETY: 引数なし。ワーカーから呼ぶ（`.m` が完了を待つ）。
        #[allow(unsafe_code)]
        let r = unsafe { fandhe_ios_file_provider_register() };
        r == 1
    }

    pub(super) fn signal() -> bool {
        // SAFETY: 引数なし。ワーカーから呼ぶ（`.m` が完了を待つ）。
        #[allow(unsafe_code)]
        let r = unsafe { fandhe_ios_file_provider_signal() };
        r == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedFileProvider;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn leak() -> &'static Mutex<bool> {
        Box::leak(Box::new(Mutex::new(false)))
    }

    static FAIL_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn fail() -> bool {
        FAIL_CALLS.fetch_add(1, Ordering::SeqCst);
        false
    }

    static OK_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn ok() -> bool {
        OK_CALLS.fetch_add(1, Ordering::SeqCst);
        true
    }

    #[test]
    fn register_failure_blocks_the_operation_and_is_retried() {
        let r = Registered {
            inner: UnsupportedFileProvider,
            done: leak(),
            register: fail,
        };
        // 登録に失敗したら中身を呼ばない（Unsupported ではなく Internal）。
        assert!(matches!(r.list(), Err(FileProviderError::Internal(_))));
        assert!(matches!(
            r.put("a.txt", b"x"),
            Err(FileProviderError::Internal(_))
        ));
        assert!(matches!(r.delete("a"), Err(FileProviderError::Internal(_))));
        assert_eq!(FAIL_CALLS.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn register_success_is_remembered() {
        let r = Registered {
            inner: UnsupportedFileProvider,
            done: leak(),
            register: ok,
        };
        assert!(matches!(r.list(), Err(FileProviderError::Unsupported)));
        assert!(matches!(r.delete("a"), Err(FileProviderError::Unsupported)));
        assert_eq!(OK_CALLS.load(Ordering::SeqCst), 1);
    }
}

//! クイック設定タイル・コントロールの iOS 実装。読み方は macOS と同じ [`AppGroupQuickSettingsTile`]
//! （App Group コンテナの回数ファイル）で、コンテナの場所は `ios/fandhe_ios_quick_settings_tile.m` が引く。
//! 書くのは拡張 `FandheCountControl`（`ios/control/`）の `AppIntent` で、別プロセス。

use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use crate::apple::AppGroupQuickSettingsTile;

// SAFETY: `ios/fandhe_ios_quick_settings_tile.m` が定義する C ABI（`build.rs` が iOS でコンパイル・リンクする）。
// 契約は `.m` ファイル冒頭コメントに集約する。
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_quick_settings_tile_dir(buf: *mut u8, cap: usize) -> usize;
}

/// iOS 既定の実装を作る。iOS 18 未満・拡張が同梱されていない・App Group が取れないときは `None`
/// （呼び出し側が `Unsupported` へ倒す。0 回と見せない）。
pub(crate) fn ios_default() -> Option<AppGroupQuickSettingsTile> {
    // ponytail: 1024 は iOS の PATH_MAX。超えるパスは使えない扱い。
    let mut buf = vec![0u8; 1024];
    // SAFETY: `buf` は `buf.len()` バイト書ける。`.m` は cap を超えて書かない。
    #[allow(unsafe_code)]
    let n = unsafe { fandhe_ios_quick_settings_tile_dir(buf.as_mut_ptr(), buf.len()) };
    if n == 0 || n > buf.len() {
        return None;
    }
    buf.truncate(n);
    Some(AppGroupQuickSettingsTile::new(PathBuf::from(
        std::ffi::OsString::from_vec(buf),
    )))
}

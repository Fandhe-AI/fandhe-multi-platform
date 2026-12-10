//! ホーム画面ウィジェットの iOS 実装。保存は macOS と同じ [`AppGroupHomeWidget`]（App Group コンテナのファイル）で、
//! コンテナの場所と再描画要求は Swift 薄層（`ios/fandhe_ios_home_widget.swift`。ABI は同ファイル冒頭）に任せる。
//! ウィジェット本体は拡張 `FandheTextWidget`（`cargo fandhe run|build --os ios` が `.app` の `PlugIns/` へ入れる）。

use std::path::PathBuf;
use std::sync::Arc;

use crate::macos::AppGroupHomeWidget;

#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_home_widget_container(buf: *mut u8, cap: usize) -> isize;
    fn fandhe_ios_home_widget_reload();
}

/// コンテナのパスを受ける上限（iOS のコンテナのパスは 200 バイト程度）。
const PATH_CAP: usize = 1024;

/// iOS 既定の実装を作る。App Group コンテナが取れなければ（Info.plist・entitlements の欠け）`None`。
pub(crate) fn ios_default() -> Option<AppGroupHomeWidget> {
    let mut buf = [0u8; PATH_CAP];
    // SAFETY: `buf` は `PATH_CAP` バイトの書き込み可能な領域で、Swift 側は `cap` を超えて書かない。
    #[allow(unsafe_code)]
    let n = unsafe { fandhe_ios_home_widget_container(buf.as_mut_ptr(), PATH_CAP) };
    let n = usize::try_from(n).ok().filter(|&n| n <= PATH_CAP)?;
    let dir = PathBuf::from(std::str::from_utf8(&buf[..n]).ok()?);
    Some(AppGroupHomeWidget::new(
        dir,
        Arc::new(|| {
            // SAFETY: 引数なし。WidgetCenter の要求を出して即 return する。
            #[allow(unsafe_code)]
            unsafe {
                fandhe_ios_home_widget_reload()
            };
            true
        }),
    ))
}

//! Windows 共通層（TASK-21.4 / Issue #1184）。機能をまたいで使う Windows 固有の部品だけを置く。
//!
//! - メインウィンドウの HWND の保持: 起動側（`fandhe-gallery`）が [`remember_window`] で 1 度控え、
//!   各機能の Windows 実装が [`window`] で読む。1 プロセス 1 ウィンドウが前提
//! - COM 初期化（MTA）の RAII ガード [`ComInit`]: 機能ごとの作業スレッドで使う
//! - 既定の関連付けで URL を開く [`open_url`] と、その戻り値 [`SE_ERR_NOASSOC`]: メール・SMS の作成、OS の設定画面、
//!   Web 認証の既定ブラウザの起動が共用する。渡すのは各機能が組み立てた固定 scheme の URL だけで、任意の scheme・引数を受ける口ではない
//! - `&str` を VT_LPWSTR の `PROPVARIANT` にする [`lpwstr_variant`]: スタートメニューのショートカットとジャンプリストの
//!   プロパティ書き込み（通知の AUMID 登録・アプリのショートカット）が共用する
//! - メインウィンドウの最小化・復元の切り替わりを配る [`minimize`]: 最小化で保持を手放し復元で取り直す機能（environment-sensors・
//!   motion-raw-sensors）が、互いの OS 実装を呼び合わずに同じ判定を共用する
//! - WinRT 非同期操作の完了をキューへ積む [`winrt_async`]: 作業スレッドで完了を待たない機能が共用する
//! - Known Folder のパス解決 [`known_folder`]: Pictures（photo-library）・Music（music-library）が共用する
//! - 今の画面の回転 [`display_rotation`]: 端末固定の座標で届くセンサの値を画面の向きへ直す機能（tilt-motion）が使う
//! - パッケージ ID の照会 [`package_family_name`]: ID が無いと動かない機能が、実行時に有無を見て非対応を返すために使う
//!
//! egui・eframe・winit・`fandhe-device` には依存しない（機能 crate の依存グラフに入れないため）。
//! Windows 以外ではクレート全体が空。`unsafe` は次の計 10 か所だけで、
//! - [`ComInit`] の COM 呼び出し 2 か所
//! - [`open_url`] の `ShellExecuteW` 1 か所
//! - [`lpwstr_variant`] の `PropVariantChangeType` 1 か所
//! - [`minimize`] の `IsIconic`・`InvalidateRect` 2 か所
//! - [`known_folder`] の `SHGetKnownFolderPath`・`PWSTR` 変換・`CoTaskMemFree` 3 か所
//! - [`display_rotation`] の `EnumDisplaySettingsW`（と、書き込まれた共用体の読み取り）1 か所
//!
//! クレートルートは `deny(unsafe_code)`。

#![cfg(target_os = "windows")]
#![deny(unsafe_code)]

use std::marker::PhantomData;
use std::sync::OnceLock;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::ApplicationModel::Package;
use windows::Win32::Foundation::{APPMODEL_ERROR_NO_PACKAGE, HWND};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVAR_CHANGE_FLAGS, PROPVARIANT, PropVariantChangeType,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING, PCWSTR, w};

pub mod minimize;
pub mod winrt_async;

/// [`remember_window`] が控える HWND（`isize` で持つのは `HWND` が `Sync` でないため）。
static WINDOW: OnceLock<isize> = OnceLock::new();

/// 起動クロージャから構築時に 1 度だけ呼ぶ契約。HWND を取得できない場合
/// （`HandleError` またはウィンドウ以外のハンドル種別）は何もせず、[`window`] が `None` を返す。
/// effect ドライバは起動コンテキストに触れられないため、この static 経由でしか HWND を得られない。
pub fn remember_window(window: &impl HasWindowHandle) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(h) = handle.as_raw() {
        let _ = WINDOW.set(h.hwnd.get());
    }
}

/// [`remember_window`] が控えたメインウィンドウの HWND。未登録なら `None`。
pub fn window() -> Option<HWND> {
    WINDOW.get().map(|&h| HWND(h as *mut std::ffi::c_void))
}

/// 今の画面の回転（`dmDisplayOrientation`。0〜3 が、端末の既定の向きから反時計回りに 0・90・180・270 度）。
/// 読めなければ `None`。画面が複数あるときは、呼び出したスレッドの画面（公式の既定）の値。
#[allow(unsafe_code)]
pub fn display_rotation() -> Option<u32> {
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `mode` は `dmSize` を設定した有効な構造体で、関数はポインタを保持しない。画面の名前の NULL は
    // 今の画面を指す（公式）。共用体は全体がゼロ初期化済みで、どのビット列でも有効な整数だけを読む。
    unsafe {
        EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode)
            .as_bool()
            .then_some(mode.Anonymous1.Anonymous2.dmDisplayOrientation.0)
    }
}

/// [`lpwstr_variant`] の失敗（型変換が失敗）。呼び出し元が自分の契約上のエラーへ写像する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropVariantFailed;

/// `&str` を VT_LPWSTR の `PROPVARIANT` にする。`PROPVARIANT::from(&str)` は VT_BSTR になり、
/// プロパティストアの正規型（`System.AppUserModel.ID`・`System.Title` は VT_LPWSTR）と合わないため変換する。
#[allow(unsafe_code)]
pub fn lpwstr_variant(value: &str) -> Result<PROPVARIANT, PropVariantFailed> {
    let bstr_variant = PROPVARIANT::from(value);
    let mut out = PROPVARIANT::default();
    // SAFETY: `bstr_variant`/`out` はどちらも有効な PROPVARIANT
    // （前者は `From<&str>`、後者は `Default` によるゼロ初期化）。
    unsafe { PropVariantChangeType(&mut out, &bstr_variant, PROPVAR_CHANGE_FLAGS(0), VT_LPWSTR) }
        .map_err(|_| PropVariantFailed)?;
    Ok(out)
}

/// [`ComInit::new`] の失敗（`CoInitializeEx` が失敗）。呼び出し元が自分の契約上のエラーへ写像する
/// （共通層は `fandhe-device` に依存できないため、エラー型を持ち込まない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComInitFailed;

/// COM 初期化（MTA）の RAII ガード。呼び出しのたびに初期化し、作ったスレッドで drop して
/// `CoUninitialize` と対にする（`!Send` で型として守る）。`CoInitializeEx` が失敗したら `Err` を返し、
/// 後続の COM 操作を未初期化のまま続けさせない。
///
/// MTA 専用。winit が STA で初期化済みの UI スレッドでは `RPC_E_CHANGED_MODE` で失敗するため、
/// 専用の作業スレッドで使う。
#[must_use]
pub struct ComInit {
    _not_send: PhantomData<*const ()>,
}

impl ComInit {
    /// 呼び出しスレッドを MTA で COM 初期化する。
    #[allow(unsafe_code)]
    pub fn new() -> Result<Self, ComInitFailed> {
        // SAFETY: `CoInitializeEx` は呼び出しスレッドに対する初期化要求であり、
        // 失敗時（`RPC_E_CHANGED_MODE` 等）もプロセス状態を破壊しない。
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            // 成功時（`S_OK`/`S_FALSE`）のみガードを作る。失敗時は作らないので
            // `CoUninitialize` も呼ばれない（二重 uninit を避ける）。
            Ok(Self {
                _not_send: PhantomData,
            })
        } else {
            Err(ComInitFailed)
        }
    }
}

impl Drop for ComInit {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: ガードは `new` 内の `CoInitializeEx` が成功したときだけ作られ、
        // `!Send` のため作ったスレッドで 1 度だけ drop される。
        unsafe { CoUninitialize() };
    }
}

/// `ShellExecuteW` の戻り値 `SE_ERR_NOASSOC`: URL に関連付けられたアプリが無い（公式の表の値）。
/// `> 32` が成功、これが「関連付け無し」、それ以外の 0〜32 は失敗。
pub const SE_ERR_NOASSOC: isize = 31;

/// `ShellExecuteW` で `url` を既定の関連付けで開き、その戻り値を返す。UI（STA）スレッドから呼ぶ。
/// 戻り値の読み方は [`SE_ERR_NOASSOC`] を参照（呼び出し側が自機能の結果へ写像する）。
/// `url` は呼び出し側が組み立てた固定 scheme のものだけを渡す。外部入力の scheme・引数を通さない。
#[allow(unsafe_code)]
pub fn open_url(url: &str) -> isize {
    let url = HSTRING::from(url);
    // SAFETY: `url` は NUL 終端の UTF-16 で、この呼び出しの間だけ生きる。`w!("open")` は
    // 静的な NUL 終端文字列。`ShellExecuteW` は引数を保持せず、UI スレッドから同期に呼ぶ。
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &url,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as isize
}

/// [`package_family_name`] の失敗（パッケージ ID の有無を OS から読めなかった）。「ID が無い」とは区別する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageQueryFailed;

/// このプロセスのパッケージ ファミリー名。パッケージ ID が無い（素の exe）なら `Ok(None)`。
/// パッケージ ID が要ると公式文書に明記された機能だけが呼び、`None` なら非対応を返す
/// （`docs/architecture/windows-package-identity-consideration.md` §7）。どのスレッドからでも呼べる。
pub fn package_family_name() -> Result<Option<String>, PackageQueryFailed> {
    let name = Package::Current()
        .and_then(|package| package.Id())
        .and_then(|id| id.FamilyName());
    match name {
        Ok(name) => Ok(Some(name.to_string_lossy())),
        Err(e) if e.code() == APPMODEL_ERROR_NO_PACKAGE.to_hresult() => Ok(None),
        Err(_) => Err(PackageQueryFailed),
    }
}

/// Known Folder（`FOLDERID_Pictures`・`FOLDERID_Music` など）のパスを OS から得る。失敗は `None`（HRESULT の詳細は
/// 載せない）。OneDrive 等へリダイレクトされたパスもそのまま返す。`CoInitializeEx` は不要（Known Folder API と
/// `CoTaskMemFree` は COM の初期化を要さない）。呼び出し元は photo-library と music-library の Windows 実装。
#[allow(unsafe_code)]
pub fn known_folder(id: &GUID) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: `id` は有効な KNOWNFOLDERID への参照で、token は既定（現在のユーザー）。成功時の戻り値は
    // 呼び出し側が `CoTaskMemFree` で 1 回だけ解放する所有権付きの NUL 終端 UTF-16。
    let pwstr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
    // SAFETY: `pwstr` は上で得た有効な NUL 終端文字列。変換の成否にかかわらず直後に解放するため、
    // 変換失敗の経路でもリークしない。
    let converted = unsafe { pwstr.to_string() };
    // SAFETY: `pwstr.0` は `SHGetKnownFolderPath` が確保したブロックで、ここで 1 回だけ解放する。
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const _)) };
    converted.ok().map(std::path::PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テストの実行ファイルは素の exe なので、OS は「ID なし」と答える。
    #[test]
    fn test_binary_has_no_package_identity() {
        assert_eq!(package_family_name(), Ok(None));
    }
}

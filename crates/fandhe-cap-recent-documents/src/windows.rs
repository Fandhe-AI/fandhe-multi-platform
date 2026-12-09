//! Windows 向け「最近使った項目」の実装。
//! `driver`（effect ドライバ）の windows 経路から UI スレッドで同期に呼ばれ、
//! 契約は `crate::contract`。
//!
//! # 方式
//!
//! - 登録: `SHAddToRecentDocs(SHARD_PATHW, パス)`。`pv` は必ず非 NULL（NULL は全アプリの履歴を消す）。
//!   パスは `ShellPath` を `fandhe_cap_open_in_shell::to_win32_path` で正規化したものだけ
//! - 読み戻し: シェルの「最近使った項目」のフォルダ（`FOLDERID_Recent`）にある、名前が対象のファイル名で
//!   始まる `.lnk` のリンク先（`IPersistFile::Load` → `IShellLinkW::GetPath`）。`SHAddToRecentDocs` は
//!   ここへ `<ファイル名>.lnk` を置く。アプリの Jump List の「最近」（`IApplicationDocumentLists`）は
//!   そのファイル型の「開くアプリ」として関連付けたときしか載らないため使わない
//! - 登録直後に同じ読み戻しを行い、載っていれば `Listed`。登録 API は戻り値を持たず、成功に畳まない
//!
//! # 結果の写像
//!
//! 候補の `.lnk` のリンク先をすべて読めて一致があれば `Listed`、無ければ（候補なしを含む）`NotListed`。
//! 候補が 1 件でも読めない、フォルダを解決・列挙できない、または HRESULT が失敗なら
//! `Internal("recent documents os")`（残りの候補だけで結果を決めない）。
//! 比較は `\\?\` を外し大文字小文字を無視する。
//!
//! # 解放と期限
//!
//! COM 参照は windows-rs の Drop が全経路で解放する。STA 初期化は `ComGuard` が対で解放する。
//! 同期呼び出しのため期限は設けない。
//!
//! # 守らない範囲
//!
//! 登録後の非同期反映の時間差（再試行・待ちのタイマーは置かず、利用者が「確かめる」で OS を読み直す）、
//! Jump List の表示そのもの、複数プロセス。名前が対象のファイル名で始まらない `.lnk` は読まない。
//! パス・HRESULT・フォルダの他の項目（他アプリの履歴を含みうる）はログにもエラー文言にも出さない。

#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
use crate::contract::RecentOutcome;
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
use crate::error::RecentDocumentsError;

/// 比較用の正規化: `\\?\` を外し、大文字小文字を無視する。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn normalize(p: &str) -> String {
    p.strip_prefix(r"\\?\").unwrap_or(p).to_lowercase()
}

/// 読み戻した一覧（`None` は要素のパスが取れなかったもの）から結果を決める。
/// 1 件でも `None` があれば、一致の有無や順序にかかわらず `Internal`（`NotListed` に畳まない）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn outcome_from_entries(
    target: &str,
    entries: impl IntoIterator<Item = Option<String>>,
) -> Result<RecentOutcome, RecentDocumentsError> {
    let want = normalize(target);
    let mut found = false;
    for e in entries {
        let Some(p) = e else {
            return Err(RecentDocumentsError::Internal("recent documents os"));
        };
        found |= normalize(&p) == want;
    }
    Ok(if found {
        RecentOutcome::Listed
    } else {
        RecentOutcome::NotListed
    })
}

/// Recent フォルダの項目名 `entry` が、ファイル名 `file_name` の登録で置かれうる `.lnk` か。
/// `SHAddToRecentDocs` は `<ファイル名>.lnk` を置くため、ファイル名で始まり `.lnk` で終わるものを候補にする
/// （大文字小文字は無視）。候補でない項目（他アプリの履歴）は開かない。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn is_link_candidate(entry: &str, file_name: &str) -> bool {
    let e = entry.to_lowercase();
    e.ends_with(".lnk") && e.starts_with(&file_name.to_lowercase())
}

/// Windows の `RecentDocuments` 実装を返す（`driver` の dispatch から呼ばれる）。
#[cfg(target_os = "windows")]
pub(crate) fn implementation() -> Box<dyn crate::contract::RecentDocuments> {
    Box::new(win::WinRecentDocuments)
}

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::c_void;
    use std::path::Path;

    use crate::contract::{RecentDocuments, ShellPath};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoUninitialize, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Recent, IShellLinkW, SHARD_PATHW, SHAddToRecentDocs, ShellLink,
    };
    use windows::core::{HSTRING, Interface};

    use super::*;
    use fandhe_cap_open_in_shell::to_win32_path;

    const ERR: RecentDocumentsError = RecentDocumentsError::Internal("recent documents os");

    /// COM（STA）初期化ガード。成功（`S_OK`/`S_FALSE`）時だけ Drop で解放する。
    /// `fandhe-cap-open-in-shell`（`src/windows.rs`）の `ComGuard` と同型。
    struct ComGuard(bool);
    impl ComGuard {
        #[allow(unsafe_code)]
        fn new() -> Self {
            // SAFETY: 呼び出しスレッドへの初期化要求。失敗時はプロセス状態を壊さず、解放もしない。
            let hr =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            Self(hr.is_ok())
        }
    }
    impl Drop for ComGuard {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: `new` で成功した初期化と 1 対 1 に対応する。
                unsafe { CoUninitialize() };
            }
        }
    }

    /// `.lnk` のリンク先のファイルパス。読めなければ `None`。
    #[allow(unsafe_code)]
    fn link_target(lnk: &Path) -> Option<String> {
        // SAFETY: COM 初期化済みスレッドでの生成。戻りの参照は Drop が解放する。
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let name = HSTRING::from(lnk.to_str()?);
        // SAFETY: `file` は有効、`name` は呼び出しの間だけ生きる NUL 終端の UTF-16。OS は引数を保持しない。
        unsafe { file.Load(&name, STGM_READ) }.ok()?;
        // 切り詰めによる誤一致を避けるため 32768 要素（Win32 パス長の上限）を確保する。
        let mut buf = vec![0u16; 32768];
        // SAFETY: `buf` は書き込み可能な領域で、OS はその長さを超えて書かない。`pfd` は未使用で null。
        unsafe { link.GetPath(&mut buf, std::ptr::null_mut(), 0) }.ok()?;
        let n = buf.iter().position(|&c| c == 0)?;
        String::from_utf16(&buf[..n]).ok().filter(|s| !s.is_empty())
    }

    /// Recent フォルダの候補 `.lnk` のリンク先。フォルダの解決・列挙の失敗は `Internal`。
    fn read_entries(file_name: &str) -> Result<Vec<Option<String>>, RecentDocumentsError> {
        let dir = fandhe_platform_windows::known_folder(&FOLDERID_Recent).ok_or(ERR)?;
        let _com = ComGuard::new();
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).map_err(|_| ERR)? {
            let e = e.map_err(|_| ERR)?;
            // UTF-8 でない名前は、UTF-8 の対象名で始まりえないため候補にならない。
            if e.file_name()
                .to_str()
                .is_some_and(|n| is_link_candidate(n, file_name))
            {
                out.push(link_target(&e.path()));
            }
        }
        Ok(out)
    }

    fn read_back(path: &ShellPath) -> Result<RecentOutcome, RecentDocumentsError> {
        let p = to_win32_path(path.as_str())?;
        let file_name = Path::new(&p)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(ERR)?;
        outcome_from_entries(&p, read_entries(file_name)?)
    }

    pub(super) struct WinRecentDocuments;

    impl RecentDocuments for WinRecentDocuments {
        #[allow(unsafe_code)]
        fn register(&self, path: &ShellPath) -> Result<RecentOutcome, RecentDocumentsError> {
            let p = to_win32_path(path.as_str())?;
            let h = HSTRING::from(p.as_str());
            // SAFETY: `h` は呼び出しの間だけ生きる NUL 終端の UTF-16 で、`to_win32_path` が 3 文字以上を
            // 保証するため空でない。`pv` は必ず非 NULL（NULL は全アプリの履歴を消す）。OS は引数を保持しない。
            unsafe { SHAddToRecentDocs(SHARD_PATHW.0 as u32, Some(h.as_ptr() as *const c_void)) };
            read_back(path)
        }

        fn check(&self, path: &ShellPath) -> Result<RecentOutcome, RecentDocumentsError> {
            read_back(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Option<String> {
        Some(x.to_string())
    }

    #[test]
    fn match_is_listed() {
        let r = outcome_from_entries(r"C:\a\b.txt", [s(r"C:\x.txt"), s(r"C:\a\b.txt")]);
        assert_eq!(r.unwrap(), RecentOutcome::Listed);
    }

    #[test]
    fn mismatch_and_empty_are_not_listed() {
        assert_eq!(
            outcome_from_entries(r"C:\a.txt", [s(r"C:\b.txt")]).unwrap(),
            RecentOutcome::NotListed
        );
        assert_eq!(
            outcome_from_entries(r"C:\a.txt", []).unwrap(),
            RecentOutcome::NotListed
        );
    }

    #[test]
    fn case_and_prefix_are_ignored() {
        let r = outcome_from_entries(r"\\?\C:\Temp\A.TXT", [s(r"c:\temp\a.txt")]);
        assert_eq!(r.unwrap(), RecentOutcome::Listed);
    }

    #[test]
    fn unreadable_entry_is_internal_regardless_of_position() {
        for entries in [
            vec![None, s(r"C:\a.txt")],
            vec![s(r"C:\a.txt"), None],
            vec![None],
        ] {
            assert!(matches!(
                outcome_from_entries(r"C:\a.txt", entries),
                Err(RecentDocumentsError::Internal("recent documents os"))
            ));
        }
    }

    #[test]
    fn link_candidate_is_file_name_prefixed_lnk() {
        assert!(is_link_candidate("sample.txt.lnk", "sample.txt"));
        assert!(is_link_candidate("SAMPLE.TXT.LNK", "sample.txt"));
        assert!(is_link_candidate("sample.txt (2).lnk", "sample.txt"));
        assert!(!is_link_candidate("other.txt.lnk", "sample.txt"));
        assert!(!is_link_candidate("sample.txt", "sample.txt"));
        assert!(!is_link_candidate("AutomaticDestinations", "sample.txt"));
    }
}

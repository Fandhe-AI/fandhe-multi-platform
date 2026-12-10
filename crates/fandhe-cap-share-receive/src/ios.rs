//! iOS 向け共有の受け取り。Share Extension（`ios/extension/`）が App Group の共有コンテナの
//! `share-receive/` に 1 件 1 ファイルで置いたものを、`snapshot` のたびに名前順に読んで消し、[`ShareInbox`] に通す。
//! コンテナの場所は `ios/fandhe_ios_share_receive.m` が引く（拡張が同梱されていなければ `Unsupported`）。
//! 拡張は本体を開けないため、本体が前面に戻ったときのポーリングで届く。本文はログへ出さない。

use std::io::Read;
use std::path::Path;

use crate::{MAX_TEXT_BYTES, ShareInbox};
#[cfg(target_os = "ios")]
use crate::{ShareReceive, ShareReceiveError, ShareSnapshot};

/// 受信したテキストの受け口（プロセス全体で 1 つ）。
#[cfg(target_os = "ios")]
static INBOX: ShareInbox = ShareInbox::new();

// SAFETY: `ios/fandhe_ios_share_receive.m` が定義する C ABI（`build.rs` が iOS でコンパイル・リンクする）。
// 契約は `.m` ファイル冒頭コメントに集約する。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
unsafe extern "C" {
    fn fandhe_ios_share_receive_dir(buf: *mut u8, cap: usize) -> usize;
}

/// 共有コンテナの `share-receive/`。使えなければ `None`（プロセス内で 1 回だけ引く）。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
fn container() -> Option<&'static Path> {
    use std::os::unix::ffi::OsStringExt;
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        // ponytail: 1024 は iOS の PATH_MAX。超えるパスは使えない扱い。
        let mut buf = vec![0u8; 1024];
        // SAFETY: `buf` は `buf.len()` バイト書ける。`.m` は cap を超えて書かない。
        let n = unsafe { fandhe_ios_share_receive_dir(buf.as_mut_ptr(), buf.len()) };
        if n == 0 || n > buf.len() {
            return None;
        }
        buf.truncate(n);
        Some(std::ffi::OsString::from_vec(buf).into())
    })
    .as_deref()
}

/// iOS 向け `ShareReceive` 実装。拡張が同梱されていない成果物では `Unsupported`。
#[cfg(target_os = "ios")]
pub(crate) struct IosShareReceive;

#[cfg(target_os = "ios")]
impl ShareReceive for IosShareReceive {
    fn snapshot(&self) -> Result<ShareSnapshot, ShareReceiveError> {
        let dir = container().ok_or(ShareReceiveError::Unsupported)?;
        drain(dir, &INBOX, crate::now_ms());
        Ok(INBOX.snapshot())
    }
}

/// `dir` に置かれた共有を名前順にすべて受けて消す。受信時刻は名前の先頭（ms）、読めなければ `now_ms`。
/// - 開いてから消し、消せた 1 件だけを数える（同時に呼ばれても二重に数えない）
/// - 上限 + 1 バイトまでしか読まない（超過は [`ShareInbox::receive_bytes`] が拒否に数える）
/// - `.txt` でないもの・`.` 始まり（拡張の書きかけの一時ファイル）は触らない
pub(crate) fn drain(dir: &Path, inbox: &ShareInbox, now_ms: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".txt") && !n.starts_with('.'))
        .collect();
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        // ponytail: 消せないファイルは数えずに残す（毎回読み直す）。権限の壊れたコンテナは想定しない。
        if std::fs::remove_file(&path).is_err() {
            continue;
        }
        let mut buf = Vec::new();
        let read = file
            .take(MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .is_ok();
        let at = name
            .split('-')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(now_ms);
        let _ = inbox.receive_bytes(read.then_some(&buf[..]), at);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn put(dir: &Path, name: &str, body: &[u8]) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    #[test]
    fn drains_in_name_order_and_removes() {
        let dir = std::env::temp_dir().join(format!("share-receive-ios-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        put(&dir, "0000000000000020-b.txt", b"second");
        put(&dir, "0000000000000010-a.txt", b"first");
        put(&dir, ".tmp-c.txt", b"writing");
        put(&dir, "note.json", b"x");
        let inbox = ShareInbox::new();
        drain(&dir, &inbox, 99);
        let s = inbox.snapshot();
        let last = s.last.unwrap();
        assert_eq!(
            (last.text.as_str(), last.received_at_unix_ms),
            ("second", 20)
        );
        assert_eq!((s.seq, s.rejected), (2, 0));
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [".tmp-c.txt", "note.json"]);
        // 2 回目は何も増えない（二重に数えない）。
        drain(&dir, &inbox, 99);
        assert_eq!(inbox.snapshot().seq, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_empty_oversized_and_invalid_and_keeps_last() {
        let dir =
            std::env::temp_dir().join(format!("share-receive-ios-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        put(&dir, "0000000000000001-ok.txt", b"keep");
        put(&dir, "0000000000000002-empty.txt", b"");
        put(
            &dir,
            "0000000000000003-big.txt",
            &vec![b'a'; MAX_TEXT_BYTES + 1],
        );
        put(&dir, "0000000000000004-utf8.txt", &[0xff, 0xfe]);
        put(&dir, "x-noname.txt", b"\0");
        let inbox = ShareInbox::new();
        drain(&dir, &inbox, 7);
        let s = inbox.snapshot();
        assert_eq!(s.last.unwrap().text, "keep");
        assert_eq!((s.seq, s.rejected), (5, 4));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_dir_is_quiet() {
        let inbox = ShareInbox::new();
        drain(Path::new("/nonexistent/share-receive"), &inbox, 0);
        assert_eq!(inbox.snapshot().seq, 0);
    }
}

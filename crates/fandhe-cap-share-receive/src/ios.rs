//! iOS 向け共有の受け取り。Share Extension（`ios/extension/`）が App Group の共有コンテナの
//! `share-receive/` に 1 件 1 ファイルで置いたものを、`snapshot` のたびに名前順に読んで消し、[`ShareInbox`] に通す。
//! コンテナの場所は `ios/fandhe_ios_share_receive.m` が引く（拡張が同梱されていなければ `Unsupported`）。
//! 拡張は本体を開けないため、本体が前面に戻ったときのポーリングで届く。本文はログへ出さない。

use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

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
        drain(dir, &INBOX, crate::now_ms()).map_err(|_| ShareReceiveError::Unavailable)?;
        Ok(INBOX.snapshot())
    }
}

/// 列挙から [`ShareInbox::receive_bytes`] までを直列にする（並行の `snapshot` で受信順を逆転させない）。
static DRAIN: Mutex<()> = Mutex::new(());

/// `dir` に置かれた共有を名前順にすべて受けて消す。受信時刻は名前の先頭（ms）、読めなければ `now_ms`。
/// - 前提: 1 プロセス内の呼び出しは [`DRAIN`] で直列。拡張は書くだけで、読む・消すのは本体だけ
/// - 戻り値: `dir` が無いのは未受信（`Ok`）。列挙・読み取り・削除の失敗は `Err` で、そのファイルから先は残して次回に回す
/// - 読んでから消し、消せた 1 件だけを数える。上限 + 1 バイトまでしか読まない（超過は拒否に数える）
/// - `.txt` でないもの・`.` 始まり（拡張の書きかけの一時ファイル）は触らない
pub(crate) fn drain(dir: &Path, inbox: &ShareInbox, now_ms: u64) -> std::io::Result<()> {
    let _guard = DRAIN.lock().unwrap_or_else(|e| e.into_inner());
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let mut names = Vec::new();
    for e in entries {
        if let Ok(n) = e?.file_name().into_string()
            && n.ends_with(".txt")
            && !n.starts_with('.')
        {
            names.push(n);
        }
    }
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let mut buf = Vec::new();
        std::fs::File::open(&path)?
            .take(MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut buf)?;
        std::fs::remove_file(&path)?;
        let at = name
            .split('-')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(now_ms);
        let _ = inbox.receive_bytes(Some(&buf), at);
    }
    Ok(())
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
        drain(&dir, &inbox, 99).unwrap();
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
        drain(&dir, &inbox, 99).unwrap();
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
        drain(&dir, &inbox, 7).unwrap();
        let s = inbox.snapshot();
        assert_eq!(s.last.unwrap().text, "keep");
        assert_eq!((s.seq, s.rejected), (5, 4));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_dir_is_quiet() {
        let inbox = ShareInbox::new();
        drain(Path::new("/nonexistent/share-receive"), &inbox, 0).unwrap();
        assert_eq!(inbox.snapshot().seq, 0);
    }

    #[test]
    fn unreadable_dir_is_an_error_not_empty() {
        // 列挙できない（ファイルを dir として渡す）のは未受信ではなく失敗。
        let file =
            std::env::temp_dir().join(format!("share-receive-ios-file-{}", std::process::id()));
        std::fs::write(&file, b"").unwrap();
        let inbox = ShareInbox::new();
        assert!(drain(&file, &inbox, 0).is_err());
        assert_eq!(inbox.snapshot().seq, 0);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn concurrent_drains_keep_the_newest_last() {
        // 同時に drain しても、最後に受けるのは名前が最大（最新）のファイル。
        let dir =
            std::env::temp_dir().join(format!("share-receive-ios-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let inbox = ShareInbox::new();
        for round in 0..50u64 {
            for i in 0..16u64 {
                let n = round * 100 + i;
                put(&dir, &format!("{n:016}-x.txt"), n.to_string().as_bytes());
            }
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        start.wait();
                        drain(&dir, &inbox, 0).unwrap();
                    });
                }
            });
            let last = inbox.snapshot().last.unwrap();
            assert_eq!(last.text, (round * 100 + 15).to_string(), "round {round}");
        }
        assert_eq!(inbox.snapshot().seq, 50 * 16);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

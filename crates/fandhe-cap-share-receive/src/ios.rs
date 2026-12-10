//! iOS 向け共有の受け取り。Share Extension（`ios/extension/`）が App Group の共有コンテナの
//! `share-receive/latest.txt` へ原子的に上書きしたもの（最新 1 件だけが残る）を、`snapshot` のたびに
//! 取り出して消し、[`ShareInbox`] に通す。
//! コンテナの場所は `ios/fandhe_ios_share_receive.m` が引く（拡張が同梱されていなければ `Unsupported`）。
//! 拡張は本体を開けないため、本体が前面に戻ったときのポーリングで届く。本文はログへ出さない。

use std::io::{ErrorKind, Read};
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
        take(dir, &INBOX, crate::now_ms()).map_err(|_| ShareReceiveError::Unavailable)?;
        Ok(INBOX.snapshot())
    }
}

/// 拡張が上書きする 1 ファイル（`ios/extension/` の Swift と揃える）。
pub(crate) const LATEST: &str = "latest.txt";
/// 本体が取り出してから消すまでの名前。読めなければ残り、次回に読み直す（新しい共有が来ればそちらで置き換わる）。
const TAKEN: &str = ".taken";

/// 取り出し（rename）から受理までを直列にする。
static TAKE: Mutex<()> = Mutex::new(());

/// `dir` の [`LATEST`] を 1 件受けて消す。受信時刻はファイルの更新時刻（拡張が書いた時刻）、取れなければ `now_ms`。
/// - 前提: 拡張は [`LATEST`] を一時ファイル経由の rename で上書きするだけで、ほかは触らない。読む・消すのは本体だけ
/// - 戻り値: 未受信（`dir` も [`LATEST`] も無い）は `Ok`。取り出し・読み取り・削除の失敗は `Err`
/// - 取り出しは [`TAKEN`] への rename。読んでいる間に拡張が上書きしても、新しい分は [`LATEST`] に残って次回に届く
/// - 読んでから消し、消せたときだけ数える。上限 + 1 バイトまでしか読まない（超過は拒否に数える）
/// - 順序: 残るのは常に 1 ファイルなので、複数件を列挙して並行に受けたときの順の逆転（古い件が後から `last` を
///   上書きする）は起きない。1 プロセス内の呼び出しは [`TAKE`] で直列で、先に取り出した分が先に受理される
pub(crate) fn take(dir: &Path, inbox: &ShareInbox, now_ms: u64) -> std::io::Result<()> {
    let _guard = TAKE.lock().unwrap_or_else(|e| e.into_inner());
    let taken = dir.join(TAKEN);
    match std::fs::rename(dir.join(LATEST), &taken) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let file = match std::fs::File::open(&taken) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let at = file
        .metadata()?
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(now_ms, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let mut buf = Vec::new();
    file.take(MAX_TEXT_BYTES as u64 + 1).read_to_end(&mut buf)?;
    std::fs::remove_file(&taken)?;
    let _ = inbox.receive_bytes(Some(&buf), at);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn fresh(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("share-receive-ios-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 拡張と同じ書き方（一時ファイルに書いて rename で上書き）。
    fn share(dir: &Path, body: &[u8], at_ms: u64) {
        let tmp = dir.join(".tmp");
        std::fs::write(&tmp, body).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_millis(at_ms))
            .unwrap();
        std::fs::rename(&tmp, dir.join(LATEST)).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn two_shares_leave_one_file_and_the_newest_is_read() {
        let dir = fresh("two");
        share(&dir, b"first", 10);
        share(&dir, b"second", 20);
        assert_eq!(names(&dir), [LATEST]);
        let inbox = ShareInbox::new();
        take(&dir, &inbox, 99).unwrap();
        let s = inbox.snapshot();
        let last = s.last.unwrap();
        assert_eq!(
            (last.text.as_str(), last.received_at_unix_ms),
            ("second", 20)
        );
        assert_eq!((s.seq, s.rejected), (1, 0));
        assert!(names(&dir).is_empty());
        // 2 回目は何も増えない（二重に数えない）。
        take(&dir, &inbox, 99).unwrap();
        assert_eq!(inbox.snapshot().seq, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_empty_oversized_and_invalid_and_keeps_last() {
        let dir = fresh("bad");
        let inbox = ShareInbox::new();
        share(&dir, b"keep", 1);
        take(&dir, &inbox, 7).unwrap();
        for body in [&b""[..], &vec![b'a'; MAX_TEXT_BYTES + 1], &[0xff, 0xfe]] {
            share(&dir, body, 2);
            take(&dir, &inbox, 7).unwrap();
        }
        let s = inbox.snapshot();
        assert_eq!(s.last.unwrap().text, "keep");
        assert_eq!((s.seq, s.rejected), (4, 3));
        assert!(names(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_dir_is_quiet() {
        let inbox = ShareInbox::new();
        take(Path::new("/nonexistent/share-receive"), &inbox, 0).unwrap();
        assert_eq!(inbox.snapshot().seq, 0);
    }

    #[test]
    fn unreadable_is_an_error_then_recovers_with_the_next_share() {
        // 列挙できない（ファイルを dir として渡す）のは未受信ではなく失敗。
        let file =
            std::env::temp_dir().join(format!("share-receive-ios-file-{}", std::process::id()));
        std::fs::write(&file, b"").unwrap();
        let inbox = ShareInbox::new();
        assert!(take(&file, &inbox, 0).is_err());
        std::fs::remove_file(&file).unwrap();

        // 取り出した後に読めない（ディレクトリ）ものは残り、次回も失敗する。新しい共有が来れば置き換わって届く。
        let dir = fresh("unreadable");
        std::fs::create_dir(dir.join(LATEST)).unwrap();
        assert!(take(&dir, &inbox, 0).is_err());
        assert!(take(&dir, &inbox, 0).is_err());
        std::fs::remove_dir(dir.join(TAKEN)).unwrap();
        share(&dir, b"back", 5);
        take(&dir, &inbox, 0).unwrap();
        let s = inbox.snapshot();
        assert_eq!((s.last.unwrap().text.as_str(), s.seq), ("back", 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_takes_count_once() {
        let dir = fresh("race");
        let inbox = ShareInbox::new();
        for round in 1..=50u64 {
            share(&dir, round.to_string().as_bytes(), round);
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        start.wait();
                        take(&dir, &inbox, 0).unwrap();
                    });
                }
            });
            let s = inbox.snapshot();
            assert_eq!((s.last.unwrap().text, s.seq), (round.to_string(), round));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

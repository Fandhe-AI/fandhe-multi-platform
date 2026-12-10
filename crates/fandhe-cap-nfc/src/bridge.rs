//! NFC の OS 層との橋渡しの共通部分。Android と iOS で共有する部分を `android.rs` から移した。
//! 結果コード・コードの写像・要求 1 件の待ち合わせを持つ。
//! 結果コードの SSOT は Java 側 `NfcReadHelper.CODE_*` で、iOS の `.m` も同じ値を使う。
//! 期限の扱い: 呼び出し元から渡る残り時間（起点は単調時計）が切れたら OS 層へ取り消しを頼み、
//! 解除を済ませた最終通知を待ってから `TimedOut` を返す（期限の後に届いた成功は成功にしない）。

use std::time::{Duration, Instant};

use crate::contract::{NfcReadFailure, NfcReadOutcome, parse_ndef};

use fandhe_runtime::request_slot::{POLL_INTERVAL, RequestSlot};

/// 結果コード（SSOT は Java 側 `NfcReadHelper.CODE_*`）。
pub(crate) const CODE_OK: i32 = 0;
pub(crate) const CODE_EMPTY: i32 = 1;
pub(crate) const CODE_UNSUPPORTED: i32 = 2;
pub(crate) const CODE_DISABLED: i32 = 3;
pub(crate) const CODE_PERMISSION_DENIED: i32 = 4;
pub(crate) const CODE_UNREADABLE: i32 = 5;
pub(crate) const CODE_TOO_LARGE: i32 = 6;
pub(crate) const CODE_INTERRUPTED: i32 = 7;
pub(crate) const CODE_FAILED: i32 = 8;
pub(crate) const CODE_CANCELLED: i32 = 9;

/// OS 層から届く 1 件ぶんの結果（コード・NDEF のバイト列）。
pub(crate) type Reply = (i32, Option<Vec<u8>>);
pub(crate) type Outcome = Result<NfcReadOutcome, NfcReadFailure>;

/// 結果コードを契約の結果へ写す。OK でもバイト列が無ければ `Failed`、未知のコードと
/// `CODE_CANCELLED`（Rust が取り消した要求の最終通知）は `Failed`（嘘の成功にしない）。
pub(crate) fn decode(code: i32, ndef: Option<Vec<u8>>) -> Outcome {
    match code {
        CODE_OK => match ndef {
            Some(bytes) => parse_ndef(&bytes),
            None => Err(NfcReadFailure::Failed),
        },
        CODE_EMPTY => Ok(NfcReadOutcome::EmptyTag),
        CODE_UNSUPPORTED => Err(NfcReadFailure::Unsupported),
        CODE_DISABLED => Err(NfcReadFailure::Disabled),
        CODE_PERMISSION_DENIED => Err(NfcReadFailure::PermissionDenied),
        CODE_UNREADABLE => Err(NfcReadFailure::Unreadable),
        CODE_TOO_LARGE => Err(NfcReadFailure::TooLarge),
        CODE_INTERRUPTED => Err(NfcReadFailure::Interrupted),
        CODE_FAILED | CODE_CANCELLED => Err(NfcReadFailure::Failed),
        _ => Err(NfcReadFailure::Failed),
    }
}

/// 要求 1 件を出して結果を待つ。`start` は OS へ要求を渡す（false は呼び出し失敗）。
/// `remaining` を過ぎたら `cancel` を成功するまで呼び、Java が解除を済ませた最終通知を待って `TimedOut` を返す。
/// reset や差し替えで slot が他の要求のものになったら、その slot は消さずに戻る。
pub(crate) fn read_with(
    slot: &RequestSlot<Reply>,
    remaining: Duration,
    start: impl FnOnce(u64) -> bool,
    mut cancel: impl FnMut(u64) -> bool,
) -> Outcome {
    let begin = Instant::now();
    let id = slot.begin();
    if !start(id) {
        slot.clear(id);
        return Err(NfcReadFailure::Failed);
    }
    let mut timed_out = false;
    let mut cancelled = false;
    loop {
        match slot.snapshot() {
            Some((cur, Some((code, ndef)))) if cur == id => {
                slot.clear(id);
                // 期限の後に届いた成功と取り消しの最終通知は TimedOut。それ以外の失敗は実際の理由を通す。
                let outcome = decode(code, ndef);
                return if timed_out && (code == CODE_CANCELLED || outcome.is_ok()) {
                    Err(NfcReadFailure::TimedOut)
                } else {
                    outcome
                };
            }
            Some((cur, None)) if cur == id => {
                if !timed_out && begin.elapsed() >= remaining {
                    timed_out = true;
                }
                // 取消の呼び出しが失敗したら slot を消さず、成功するまで毎回再試行する（reader mode の
                // 解除を追跡し続ける）。reset・Java 側の onPause 等で確定すれば抜ける。
                // ponytail: 失敗し続けるとワーカーは最終通知まで戻らない（天井）。
                if timed_out && !cancelled {
                    cancelled = cancel(id);
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            _ => {
                return Err(if timed_out {
                    NfcReadFailure::TimedOut
                } else {
                    NfcReadFailure::Failed
                });
            }
        }
    }
}

/// 橋渡しの slot。画面のワーカーと公開入口が共有する。ホストの試験が「画面の破棄で空けない」ことを確かめるため `test` でも持つ。
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) static SLOT: RequestSlot<Reply> = RequestSlot::new();

#[cfg(test)]
mod tests {
    use super::*;
    use NfcReadFailure as F;

    const SHORT: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(30);

    /// Well-known `T`、lang `en`、本文 `hi` の NDEF メッセージ 1 件。
    fn text_ndef() -> Vec<u8> {
        vec![0xD1, 0x01, 0x05, b'T', 0x02, b'e', b'n', b'h', b'i']
    }

    fn ok_reply() -> Reply {
        (CODE_OK, Some(text_ndef()))
    }

    #[test]
    fn decode_maps_every_code_and_never_folds_to_success() {
        assert!(matches!(
            decode(CODE_OK, Some(text_ndef())),
            Ok(NfcReadOutcome::Read(_))
        ));
        assert_eq!(decode(CODE_EMPTY, None), Ok(NfcReadOutcome::EmptyTag));
        let cases = [
            (CODE_UNSUPPORTED, F::Unsupported),
            (CODE_DISABLED, F::Disabled),
            (CODE_PERMISSION_DENIED, F::PermissionDenied),
            (CODE_UNREADABLE, F::Unreadable),
            (CODE_TOO_LARGE, F::TooLarge),
            (CODE_INTERRUPTED, F::Interrupted),
            (CODE_FAILED, F::Failed),
            (CODE_CANCELLED, F::Failed),
            (10, F::Failed),
            (-1, F::Failed),
        ];
        for (code, want) in cases {
            assert_eq!(decode(code, None).err(), Some(want), "code {code}");
        }
    }

    #[test]
    fn decode_ok_requires_parsable_bytes() {
        assert_eq!(decode(CODE_OK, None).err(), Some(F::Failed));
        assert_eq!(
            decode(CODE_OK, Some(vec![0xFF, 0xFF])).err(),
            Some(F::Unreadable)
        );
    }

    #[test]
    fn read_fails_and_clears_when_start_fails() {
        let slot = RequestSlot::<Reply>::new();
        let r = read_with(&slot, LONG, |_| false, |_| true);
        assert_eq!(r.err(), Some(F::Failed));
        assert!(slot.snapshot().is_none());
    }

    #[test]
    fn read_returns_delivered_result_and_clears() {
        let slot = RequestSlot::<Reply>::new();
        let r = read_with(
            &slot,
            LONG,
            |id| {
                slot.deliver(id, ok_reply());
                true
            },
            |_| panic!("cancel must not run"),
        );
        assert!(matches!(r, Ok(NfcReadOutcome::Read(_))));
        assert!(slot.snapshot().is_none());
    }

    #[test]
    fn read_ignores_other_ids_and_fails_after_reset() {
        let slot = RequestSlot::<Reply>::new();
        let r = read_with(
            &slot,
            LONG,
            |id| {
                assert!(!slot.deliver(id + 1, ok_reply()));
                slot.reset();
                true
            },
            |_| true,
        );
        assert_eq!(r.err(), Some(F::Failed));
    }

    #[test]
    fn deadline_cancels_once_and_waits_for_final_notice() {
        let slot = RequestSlot::<Reply>::new();
        let mut calls = 0;
        let r = read_with(
            &slot,
            SHORT,
            |_| true,
            |id| {
                calls += 1;
                slot.deliver(id, (CODE_CANCELLED, None));
                true
            },
        );
        assert_eq!(r.err(), Some(F::TimedOut));
        assert_eq!(calls, 1);
        assert!(slot.snapshot().is_none());
    }

    #[test]
    fn success_after_deadline_is_not_accepted() {
        let slot = RequestSlot::<Reply>::new();
        let r = read_with(
            &slot,
            SHORT,
            |_| true,
            |id| {
                slot.deliver(id, ok_reply());
                true
            },
        );
        assert_eq!(r.err(), Some(F::TimedOut));
    }

    #[test]
    fn failure_after_deadline_keeps_real_reason() {
        let slot = RequestSlot::<Reply>::new();
        let r = read_with(
            &slot,
            SHORT,
            |_| true,
            |id| {
                slot.deliver(id, (CODE_FAILED, None));
                true
            },
        );
        assert_eq!(r.err(), Some(F::Failed));
    }

    #[test]
    fn cancel_call_failure_is_retried_and_slot_kept() {
        let slot = RequestSlot::<Reply>::new();
        let mut calls = 0;
        let r = read_with(
            &slot,
            SHORT,
            |_| true,
            |id| {
                calls += 1;
                if calls < 3 {
                    return false;
                }
                slot.deliver(id, (CODE_CANCELLED, None));
                true
            },
        );
        assert_eq!(r.err(), Some(F::TimedOut));
        assert_eq!(calls, 3);
        assert!(slot.snapshot().is_none());
    }
}

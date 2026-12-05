//! 完了通知の登録に失敗した操作の後始末（OS に依らない手順）。
//!
//! WinRT の呼び出しは引数の関数で受け、host の単体試験で順序を確かめる（`tests/winrt_async_settle.rs`）。

use std::time::Duration;

/// 操作の状態を見直す間隔。
// ponytail: 固定間隔のポーリング。登録の失敗はまれで取り消しはすぐ終わる前提。長引くならワーカーが止まる
const POLL: Duration = Duration::from_millis(5);

/// 登録の結果を返す。失敗なら、操作を取り消して終わりを確かめてから、その失敗を返す。
/// - `cancel`: 取り消しを頼む。結果は見ない（取り消せなくても終わりは待つ）
/// - `running`: 操作がまだ動いているか。状態を読めないときは `false`（それ以上は確かめられない）
/// - 呼び出したスレッドは、操作が終わるまで戻らない
pub(crate) fn settle_on_register_failure<E>(
    registered: Result<(), E>,
    cancel: impl FnOnce(),
    mut running: impl FnMut() -> bool,
) -> Result<(), E> {
    let Err(e) = registered else {
        return Ok(());
    };
    cancel();
    while running() {
        std::thread::sleep(POLL);
    }
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn registered_does_not_cancel_or_wait() {
        let log = RefCell::new(Vec::new());
        let r: Result<(), &str> = settle_on_register_failure(
            Ok(()),
            || log.borrow_mut().push("cancel"),
            || {
                log.borrow_mut().push("running");
                true
            },
        );
        assert_eq!(r, Ok(()));
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn register_failure_cancels_then_waits_for_end_before_failing() {
        let log = RefCell::new(Vec::new());
        let mut states = [true, true, false].into_iter();
        let r = settle_on_register_failure(
            Err("register"),
            || log.borrow_mut().push("cancel"),
            || {
                let running = states.next().expect("終わった後は見直さない");
                log.borrow_mut()
                    .push(if running { "running" } else { "ended" });
                running
            },
        );
        log.borrow_mut().push("returned");
        assert_eq!(r, Err("register"));
        assert_eq!(
            *log.borrow(),
            ["cancel", "running", "running", "ended", "returned"]
        );
    }
}

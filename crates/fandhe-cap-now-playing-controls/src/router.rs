//! 表示の番号と、OS の操作を入れる受け口の対応（`docs/architecture/capability-crate-contract.md` 3.5 節）。全 OS の実装が使う。
//!
//! 錠は 2 つに分ける。`order` は `publish`・`clear` を OS の操作が終わるまで順に通し、`state` は番号と受け口を守る。
//! OS の通知（[`push`](Router::push)・[`lose`](Router::lose)）は `state` だけを取り、`state` を持ったまま OS を呼ばない。

use std::sync::{Mutex, MutexGuard};

use crate::contract::{OsMediaCommand, SharedOsCommand};
use crate::error::NowPlayingControlsError;

/// プロセスに 1 つ（OS の「再生中」表示も 1 つ）。
pub(crate) static ROUTER: Router = Router::new();

pub(crate) struct Router {
    order: Mutex<()>,
    state: Mutex<State>,
}

struct State {
    last: u64,
    /// 失ったと通知された登録の最大値。これ以下の登録は受け付けない。
    lost_upto: i64,
    /// 登録の id なしで失った回数。`publish` の途中で増えたら、その表示は受け付けない。
    losses: u64,
    current: Option<Current>,
}

struct Current {
    number: u64,
    /// OS への登録の id（Android の session id）。登録を見分けない OS は 0。
    registration: i64,
    commands: SharedOsCommand,
}

impl State {
    fn lose_current(&mut self) -> bool {
        let Some(c) = self.current.take() else {
            return false;
        };
        c.commands.mark_lost(c.number);
        true
    }
}

impl Router {
    pub(crate) const fn new() -> Self {
        Self {
            order: Mutex::new(()),
            state: Mutex::new(State {
                last: 0,
                lost_upto: -1,
                losses: 0,
                current: None,
            }),
        }
    }

    fn order(&self) -> MutexGuard<'_, ()> {
        self.order.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `os` で表示を渡し、成功したら番号を振って受け口を切り替える。`os` の戻り値は登録の id。
    /// `os` が失敗したら前の番号は残る。前の表示も消える OS は、`os` の中で [`lose`](Self::lose)`(None)` を呼ぶ。
    pub(crate) fn publish(
        &self,
        commands: &SharedOsCommand,
        os: impl FnOnce() -> Result<i64, NowPlayingControlsError>,
    ) -> Result<u64, NowPlayingControlsError> {
        let _order = self.order();
        let losses = self.state().losses;
        let registration = os()?;
        let mut st = self.state();
        if registration <= st.lost_upto || losses != st.losses {
            st.lose_current();
            return Err(NowPlayingControlsError::Internal);
        }
        if let Some(old) = st.current.take()
            && !old.commands.same(commands)
        {
            old.commands.disarm();
        }
        commands.arm();
        st.last += 1;
        let number = st.last;
        st.current = Some(Current {
            number,
            registration,
            commands: commands.clone(),
        });
        Ok(number)
    }

    /// 受け口を閉じてから `os` で表示を取り下げる。`Some` はその番号が動いているときだけ、`None` は誰の表示でも。
    pub(crate) fn clear(&self, only: Option<u64>, os: impl FnOnce()) {
        let _order = self.order();
        {
            let mut st = self.state();
            if only.is_some() && only != st.current.as_ref().map(|c| c.number) {
                return;
            }
            if let Some(c) = st.current.take() {
                c.commands.disarm();
            }
        }
        os();
    }

    /// OS から届いた操作を、今の受け口へ入れる。戻り値は受け付けたか。
    pub(crate) fn push(&self, registration: i64, cmd: OsMediaCommand) -> bool {
        self.state()
            .current
            .as_ref()
            .is_some_and(|c| c.registration == registration && c.commands.push(cmd))
    }

    /// OS が表示を失った。`Some` はその登録の表示、`None` は今の表示。戻り値は今の番号が終わったか。
    pub(crate) fn lose(&self, registration: Option<i64>) -> bool {
        let mut st = self.state();
        if let Some(r) = registration {
            st.lost_upto = st.lost_upto.max(r);
            if st.current.as_ref().is_none_or(|c| c.registration != r) {
                return false;
            }
        } else {
            st.losses += 1;
        }
        st.lose_current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    use OsMediaCommand::{Pause, Play};

    const FAILED: NowPlayingControlsError = NowPlayingControlsError::Internal;

    #[test]
    fn old_number_does_not_clear_the_replacing_display() {
        let (r, a, b) = (
            Router::new(),
            SharedOsCommand::new(),
            SharedOsCommand::new(),
        );
        let first = r.publish(&a, || Ok(0)).unwrap();
        assert!(r.push(0, Play));
        let second = r.publish(&b, || Ok(0)).unwrap();
        assert!(second > first);
        assert_eq!(a.take(), None, "置き換えられた受け口は保留ごと閉じる");
        r.clear(Some(first), || panic!("後の表示を消した"));
        assert!(r.push(0, Pause));
        assert_eq!(b.take(), Some(Pause));
        let mut cleared = false;
        r.clear(Some(second), || cleared = true);
        assert!(cleared);
        assert!(!r.push(0, Play));
    }

    #[test]
    fn update_with_same_commands_keeps_pending() {
        let (r, a) = (Router::new(), SharedOsCommand::new());
        let first = r.publish(&a, || Ok(0)).unwrap();
        r.push(0, Play);
        assert_ne!(r.publish(&a, || Ok(0)).unwrap(), first);
        assert_eq!(a.take(), Some(Play));
    }

    #[test]
    fn failed_publish_keeps_previous_number() {
        let (r, a, b) = (
            Router::new(),
            SharedOsCommand::new(),
            SharedOsCommand::new(),
        );
        let first = r.publish(&a, || Ok(0)).unwrap();
        assert!(r.publish(&b, || Err(FAILED)).is_err());
        assert!(r.push(0, Play));
        assert_eq!((a.take(), a.lost()), (Some(Play), None));
        let mut cleared = false;
        r.clear(Some(first), || cleared = true);
        assert!(cleared);
    }

    #[test]
    fn failed_publish_that_lost_previous_display_leaves_its_number() {
        let (r, a, b) = (
            Router::new(),
            SharedOsCommand::new(),
            SharedOsCommand::new(),
        );
        let first = r.publish(&a, || Ok(0)).unwrap();
        let failed = r.publish(&b, || {
            assert!(r.lose(None));
            Err(FAILED)
        });
        assert!(failed.is_err());
        assert_eq!((a.lost(), b.lost()), (Some(first), None));
        assert!(!r.push(0, Play));
    }

    #[test]
    fn loss_is_tied_to_the_registration() {
        let (r, a) = (Router::new(), SharedOsCommand::new());
        let first = r.publish(&a, || Ok(7)).unwrap();
        assert!(!r.push(6, Play));
        assert!(!r.lose(Some(6)));
        assert!(r.lose(Some(7)));
        assert_eq!(a.lost(), Some(first));
        assert!(r.publish(&a, || Ok(7)).is_err(), "失った登録は受け付けない");
        assert!(r.publish(&a, || Ok(8)).is_ok());
    }

    /// `os` の途中に届いた操作は前の番号のもの。今回の表示まで失ったら失敗にする。
    #[test]
    fn notifications_during_publish_belong_to_previous_number() {
        let (r, a, b) = (
            Router::new(),
            SharedOsCommand::new(),
            SharedOsCommand::new(),
        );
        let first = r.publish(&a, || Ok(1)).unwrap();
        let second = r.publish(&b, || {
            assert!(r.push(1, Play));
            assert_eq!(a.take(), Some(Play));
            assert!(r.lose(Some(1)));
            Ok(1)
        });
        assert!(second.is_err());
        assert_eq!((a.lost(), b.lost()), (Some(first), None));
        assert!(!b.push(Play));
    }

    /// 登録を見分けない OS でも、`os` の途中で表示を失ったら受け口を開かない。
    #[test]
    fn loss_without_registration_during_publish_fails() {
        let (r, a) = (Router::new(), SharedOsCommand::new());
        let lost_while_publishing = || {
            r.publish(&a, || {
                r.lose(None);
                Ok(0)
            })
        };
        assert!(lost_while_publishing().is_err(), "前の表示なし");
        assert!(!r.push(0, Play));
        let first = r.publish(&a, || Ok(0)).unwrap();
        assert!(lost_while_publishing().is_err(), "前の表示あり");
        assert_eq!(a.lost(), Some(first));
        assert!(!r.push(0, Play));
        assert!(r.publish(&a, || Ok(0)).is_ok(), "次の表示は受け付ける");
    }

    /// 並行の `publish` は直列になり、最後に OS へ渡した側の受け口だけが開いている。
    #[test]
    fn parallel_publish_keeps_os_and_commands_in_the_same_order() {
        let r = Arc::new(Router::new());
        let shown = Arc::new(Mutex::new(usize::MAX));
        for _ in 0..200 {
            let cmds = [SharedOsCommand::new(), SharedOsCommand::new()];
            let gate = Arc::new(Barrier::new(2));
            std::thread::scope(|s| {
                for (i, c) in cmds.iter().enumerate() {
                    let (r, shown, gate) = (r.clone(), shown.clone(), gate.clone());
                    s.spawn(move || {
                        gate.wait();
                        r.publish(c, || {
                            *shown.lock().unwrap() = i;
                            Ok(0)
                        })
                        .unwrap();
                    });
                }
            });
            let last = *shown.lock().unwrap();
            assert!(cmds[last].push(Play));
            assert!(!cmds[1 - last].push(Play));
        }
    }
}

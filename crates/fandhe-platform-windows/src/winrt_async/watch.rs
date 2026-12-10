//! 完了通知の登録に失敗した操作を見張る監視役（OS に依らない部分）。
//!
//! 契約は `docs/architecture/windows-winrt-async.md` 3 節。WinRT の状態の読み取りは引数の関数で受け、
//! host の単体試験で「積む・見張り続ける」と「1 回だけ」を確かめる（`tests/winrt_async_watch.rs`）。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

/// 見張っている操作の状態を読み直す間隔。
/// 固定間隔で読む。登録の失敗はまれで、見張る操作は数件の前提。
const INTERVAL: Duration = Duration::from_millis(50);

/// WinRT の `AsyncStatus` の値。
const STARTED: i32 = 0;
const COMPLETED: i32 = 1;
const CANCELED: i32 = 2;
const ERROR: i32 = 3;

/// 監視役が読んだ操作の状態。
#[derive(Debug, PartialEq)]
pub(crate) enum Seen {
    /// まだ動いている。
    Started,
    /// 終わった（成功・失敗・取り消し）。中身は `AsyncStatus` の値。
    Ended(i32),
    /// 状態を読めない・知らない値。終わったと見なさない（資源を閉じさせない側）。
    Unreadable,
}

/// `Status()` の読み取り結果（`AsyncStatus` の値）を写す。
pub(crate) fn seen<E>(status: Result<i32, E>) -> Seen {
    match status {
        Ok(STARTED) => Seen::Started,
        Ok(s @ (COMPLETED | CANCELED | ERROR)) => Seen::Ended(s),
        _ => Seen::Unreadable,
    }
}

/// 完了を 1 回だけ届ける口。完了通知と監視役が分け合い、先に取り出した側だけが届ける。
pub(crate) struct Once<R>(Mutex<Option<Deliver<R>>>);

type Deliver<R> = Box<dyn FnOnce(R) + Send>;

impl<R> Once<R> {
    pub(crate) fn new(deliver: impl FnOnce(R) + Send + 'static) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(Box::new(deliver)))))
    }

    /// まだ届けていなければ、`result` で結果を作って届けて `true`。結果は取り出せた側だけが作る。
    pub(crate) fn fire(&self, result: impl FnOnce() -> R) -> bool {
        let deliver = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        deliver.map(|deliver| deliver(result())).is_some()
    }
}

/// 見張る仕事。終わりを見て完了を届けたら `true`（一覧から外す）。
type Job = Box<dyn FnMut() -> bool + Send>;

struct State {
    jobs: Vec<Job>,
    /// 監視役のスレッドを作れたか。
    thread: bool,
}

/// 見張る操作の一覧と、それを読むスレッド（プロセスに 1 本）。
pub(crate) struct Watch {
    state: Mutex<State>,
    wake: Condvar,
}

impl Watch {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                jobs: Vec::new(),
                thread: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 完了通知の登録の結果を受ける。失敗なら終わりを見張る仕事を足す。呼び出し側へ失敗は返さない。
    /// - `status`: `Status()` を読む
    /// - `ended`: 終わった操作の結果を作る（引数は `AsyncStatus` の値）
    pub(crate) fn after_register<R: 'static, E, S>(
        &self,
        registered: Result<(), E>,
        once: Arc<Once<R>>,
        mut status: impl FnMut() -> Result<i32, S> + Send + 'static,
        mut ended: impl FnMut(i32) -> R + Send + 'static,
    ) {
        if registered.is_ok() {
            return;
        }
        self.lock()
            .jobs
            .push(Box::new(move || match seen(status()) {
                Seen::Ended(s) => {
                    // 受信側（ワーカー）が終わっていて積めなくても外す。
                    once.fire(|| ended(s));
                    true
                }
                Seen::Started | Seen::Unreadable => false,
            }));
        self.wake.notify_one();
    }

    /// 見張る操作を 1 巡読む。まだ残っていれば `true`。読む間は一覧の錠を持たない。
    /// 仕事の中（`Status()`・`wrap` など）の panic はその 1 件だけを外し、監視役とほかの見張りを止めない。
    /// 外した操作の完了は届かない（資源を閉じさせない側。設計 5 節）。
    /// 捕まえた panic はここでは記録しない。捕まえる前に panic フックが呼ばれ、スレッド名と場所が残る（設計 3 節）。
    /// 1 件の仕事が戻らないと、この巡とほかの見張りは止まる（設計 3 節・5 節）。
    pub(crate) fn poll(&self) -> bool {
        let mut jobs = std::mem::take(&mut self.lock().jobs);
        jobs.retain_mut(|job| !catch_unwind(AssertUnwindSafe(job)).unwrap_or(true));
        let mut state = self.lock();
        jobs.append(&mut state.jobs);
        state.jobs = jobs;
        !state.jobs.is_empty()
    }

    /// 見張る操作があってスレッドが無ければ作る。作れなければ一覧に残し、次の呼び出しで作り直す。
    pub(crate) fn ensure_thread(&'static self) {
        let mut state = self.lock();
        if state.thread || state.jobs.is_empty() {
            return;
        }
        state.thread = thread::Builder::new()
            .name("fandhe-winrt-watch".into())
            .spawn(move || self.run())
            .is_ok();
    }

    /// 一覧が空の間は眠り、ある間は [`INTERVAL`] ごとに読む。プロセスの終わりまで戻らない。
    fn run(&self) {
        loop {
            {
                let mut state = self.lock();
                while state.jobs.is_empty() {
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
            if self.poll() {
                thread::sleep(INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, TryRecvError};

    /// 登録の失敗を受けた `Watch` と、届いた完了（`AsyncStatus` の値）の受け口。
    /// `Status()` は `states` を 1 つずつ返す。
    fn failed(states: Vec<Result<i32, ()>>) -> (Watch, mpsc::Receiver<i32>) {
        let watch = Watch::new();
        let (tx, rx) = mpsc::channel();
        let once = Once::new(move |r| {
            let _ = tx.send(r);
        });
        let mut states = states.into_iter();
        watch.after_register(
            Err("register"),
            once,
            move || states.next().expect("外した後は読まない"),
            |s| s,
        );
        (watch, rx)
    }

    #[test]
    fn status_maps_to_seen() {
        assert_eq!(seen::<()>(Ok(STARTED)), Seen::Started);
        for s in [COMPLETED, CANCELED, ERROR] {
            assert_eq!(seen::<()>(Ok(s)), Seen::Ended(s));
        }
        assert_eq!(
            seen::<()>(Ok(4)),
            Seen::Unreadable,
            "知らない値は終わりと見なさない"
        );
        assert_eq!(
            seen(Err(())),
            Seen::Unreadable,
            "読めなければ終わりと見なさない"
        );
    }

    #[test]
    fn registered_is_not_watched() {
        let watch = Watch::new();
        let once = Once::new(|_: i32| {});
        watch.after_register(
            Ok::<(), ()>(()),
            once,
            || -> Result<i32, ()> { panic!("登録できた操作は読まない") },
            |s| s,
        );
        assert!(!watch.poll());
    }

    #[test]
    fn register_failure_delivers_once_after_end() {
        let (watch, rx) = failed(vec![Ok(STARTED), Ok(CANCELED)]);
        assert!(watch.poll(), "動いている間は見張り続ける");
        assert_eq!(
            rx.try_recv(),
            Err(TryRecvError::Empty),
            "終わる前は積まない"
        );
        assert!(!watch.poll(), "終わったら外す");
        assert!(!watch.poll());
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [CANCELED], "1 回だけ");
    }

    #[test]
    fn unreadable_is_not_an_end() {
        let (watch, rx) = failed(vec![Err(()), Ok(4), Ok(COMPLETED)]);
        assert!(watch.poll());
        assert!(watch.poll());
        assert_eq!(
            rx.try_recv(),
            Err(TryRecvError::Empty),
            "状態不明では積まない"
        );
        assert!(!watch.poll());
        assert_eq!(rx.try_recv(), Ok(COMPLETED));
    }

    #[test]
    fn notified_and_watched_deliver_once() {
        let watch = Watch::new();
        let (tx, rx) = mpsc::channel();
        let once = Once::new(move |r| {
            let _ = tx.send(r);
        });
        watch.after_register(
            Err(()),
            once.clone(),
            || Ok::<_, ()>(COMPLETED),
            |_| panic!("届けた後は結果を作らない"),
        );
        assert!(once.fire(|| "notified"));
        assert!(!watch.poll());
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["notified"]);
    }

    #[test]
    fn panic_drops_only_that_job() {
        let watch = Watch::new();
        let once = Once::new(|_: i32| panic!("wrap の panic"));
        watch.after_register(Err(()), once, || Ok::<_, ()>(COMPLETED), |s| s);
        let (tx, rx) = mpsc::channel();
        let once = Once::new(move |r| {
            let _ = tx.send(r);
        });
        watch.after_register(Err(()), once, || Ok::<_, ()>(COMPLETED), |s| s);
        assert!(!watch.poll(), "panic した仕事を外し、後ろの仕事も読む");
        assert_eq!(rx.try_recv(), Ok(COMPLETED));
    }

    #[test]
    fn closed_queue_is_dropped_from_watch() {
        let (watch, rx) = failed(vec![Ok(COMPLETED)]);
        drop(rx);
        assert!(!watch.poll());
    }

    #[test]
    fn thread_rereads_until_end() {
        static WATCH: Watch = Watch::new();
        let (tx, rx) = mpsc::channel();
        let once = Once::new(move |r| {
            let _ = tx.send(r);
        });
        let (end_tx, end_rx) = mpsc::channel::<()>();
        let (read_tx, read_rx) = mpsc::channel::<()>();
        WATCH.after_register(
            Err(()),
            once,
            move || {
                let ended = end_rx.try_recv().is_ok();
                let _ = read_tx.send(());
                Ok::<_, ()>(if ended { COMPLETED } else { STARTED })
            },
            |s| s,
        );
        WATCH.ensure_thread();
        let wait = Duration::from_secs(10);
        // 1 巡目は終わりの合図より前に読む（`Started` を見る）。
        read_rx.recv_timeout(wait).expect("監視役が読む");
        end_tx.send(()).expect("見張りは end_rx を持つ");
        assert_eq!(rx.recv_timeout(wait), Ok(COMPLETED));
    }
}

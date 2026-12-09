//! Windows の測位。`Windows.Devices.Geolocation.Geolocator` をプロセス内で呼ぶ。
//!
//! 開始・取り消し・解放の形は `docs/architecture/windows-location.md`。
//! - 許可: [`WinrtLocation::start`] の呼び出し元（UI スレッド）で `RequestAccessAsync` を出し、待たずに
//!   ワーカーへ渡す。同意の画面は、アプリが前面にあり UI スレッドから呼んだときにだけ出る（OS の要件）
//! - 測位: プロセスに 1 本のワーカーが命令を順に処理する。OS の操作の完了は `winrt_async::spawn` で
//!   キューへ積み、ワーカーは待たない。測位の操作は同時に 1 つまで（前の測位が終わるまで次を出さない）
//! - 停止・再起動: 先に `SharedLocation` の世代を進める。前の世代の結果は `push_at` が捨てる
//!
//! `unsafe` は使わない。座標と HRESULT はログに出さない。

#[cfg(any(target_os = "windows", test))]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "windows", test))]
use crate::contract::{Fix, LocationFailure, SharedLocation};

/// 測位の間隔と、失敗・サービス無効の後に見直す間隔。
#[cfg(any(target_os = "windows", test))]
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// ワーカーへの命令。`A` は UI 側が出した許可の操作。
#[cfg(any(target_os = "windows", test))]
enum Cmd<A> {
    /// 開始・再起動。`access` が `None` なら許可の操作を出せなかった（UI 側が `Unsupported` を書いた）。
    Start {
        epoch: u64,
        access: Option<A>,
    },
    Stop,
    /// 許可の結果。`Some(true)` 許可・`Some(false)` 拒否・`None` 取り消し・失敗。
    Access {
        epoch: u64,
        allowed: Option<bool>,
    },
    /// 測位の結果（`None` は失敗・取り消し）と、出してから完了までの経過。
    Position {
        epoch: u64,
        fix: Option<Fix>,
        elapsed: Duration,
    },
}

/// ワーカーが使う OS の操作（試験は fake を渡す）。どれも待たずに戻り、完了は命令でキューへ届く。
/// 操作を出せなければ `None`。
#[cfg(any(target_os = "windows", test))]
trait Os {
    /// UI 側が出した許可の操作。
    type Access;
    /// 出ている操作の取り消し口。
    type Op;
    /// `access` の完了を `Access` で届ける。
    fn watch_access(&mut self, epoch: u64, access: Self::Access) -> Option<Self::Op>;
    /// ワーカーから許可を聞き直し、完了を `Access` で届ける（同意の画面は出ない）。
    fn ask_access(&mut self, epoch: u64) -> Option<Self::Op>;
    /// 期限つきの測位を出し、完了を `Position` で届ける。
    fn measure(&mut self, epoch: u64) -> Option<Self::Op>;
    /// 位置情報サービスが OS の設定で無効か。
    fn disabled(&self) -> bool;
    fn cancel(&mut self, op: &Self::Op);
}

#[cfg(any(target_os = "windows", test))]
enum State<O> {
    Idle,
    Asking {
        epoch: u64,
        op: O,
    },
    /// 次の測位（`disabled` ならサービスの見直し）の時刻を待つ。
    Waiting {
        epoch: u64,
        due: Instant,
        disabled: bool,
    },
    /// 測位を出したいが、前の世代の測位（`in_flight`）の終わりを待つ。
    Pending {
        epoch: u64,
    },
    Measuring {
        epoch: u64,
    },
}

/// ワーカーの状態機械（`windows-location.md` 3.3・3.4）。ロックを持たず、命令と時刻を 1 つずつ受ける。
#[cfg(any(target_os = "windows", test))]
struct Worker<S: Os> {
    os: S,
    shared: SharedLocation,
    state: State<S::Op>,
    /// 出ている測位の操作。完了（`Position`）が届くまで残し、空のときだけ次を出す。
    in_flight: Option<S::Op>,
}

#[cfg(any(target_os = "windows", test))]
impl<S: Os> Worker<S> {
    fn new(os: S, shared: SharedLocation) -> Self {
        Self {
            os,
            shared,
            state: State::Idle,
            in_flight: None,
        }
    }

    /// 次に [`tick`](Self::tick) を呼ぶ時刻。
    fn due(&self) -> Option<Instant> {
        match self.state {
            State::Waiting { due, .. } => Some(due),
            _ => None,
        }
    }

    fn handle(&mut self, cmd: Cmd<S::Access>, now: Instant) {
        match cmd {
            Cmd::Start { epoch, access } => {
                self.cancel_all();
                self.state = match access.map(|a| self.os.watch_access(epoch, a)) {
                    None => State::Idle,
                    Some(Some(op)) => State::Asking { epoch, op },
                    Some(None) => {
                        self.shared.push_at(epoch, Err(LocationFailure::Failed));
                        State::Idle
                    }
                };
            }
            Cmd::Stop => {
                self.cancel_all();
                self.state = State::Idle;
            }
            Cmd::Access { epoch, allowed } => {
                if !matches!(self.state, State::Asking { epoch: e, .. } if e == epoch) {
                    return;
                }
                match allowed {
                    Some(true) => self.measure(epoch, now),
                    // サービスが無効だと許可も拒否で返る。有効に戻るのを待って聞き直す。
                    Some(false) if self.os.disabled() => {
                        self.fail(epoch, LocationFailure::ServiceDisabled, now, true);
                    }
                    Some(false) => {
                        self.shared
                            .push_at(epoch, Err(LocationFailure::PermissionDenied));
                        self.state = State::Idle;
                    }
                    None => {
                        self.shared.push_at(epoch, Err(LocationFailure::Failed));
                        self.state = State::Idle;
                    }
                }
            }
            Cmd::Position {
                epoch,
                fix,
                elapsed,
            } => {
                self.in_flight = None;
                match self.state {
                    State::Measuring { epoch: e } if e == epoch => {
                        let result = fix.ok_or_else(|| {
                            position_failure(self.os.disabled(), elapsed, crate::LOCATION_TIMEOUT)
                        });
                        self.shared.push_at(epoch, result);
                        self.state = waiting(epoch, now, false);
                    }
                    State::Pending { epoch: e } => self.measure(e, now),
                    _ => {}
                }
            }
        }
    }

    /// 期限が来た `Waiting` を進める。期限前・他の状態では何もしない。
    fn tick(&mut self, now: Instant) {
        let State::Waiting {
            epoch,
            due,
            disabled,
        } = self.state
        else {
            return;
        };
        if now < due {
            return;
        }
        if !disabled {
            self.measure(epoch, now);
        } else if self.os.disabled() {
            self.state = waiting(epoch, now, true);
        } else if let Some(op) = self.os.ask_access(epoch) {
            self.state = State::Asking { epoch, op };
        } else {
            self.fail(epoch, LocationFailure::Failed, now, true);
        }
    }

    /// 測位を出す。出せなければ失敗を書いて間隔の後に出し直す。
    fn measure(&mut self, epoch: u64, now: Instant) {
        if self.os.disabled() {
            self.fail(epoch, LocationFailure::ServiceDisabled, now, false);
        } else if self.in_flight.is_some() {
            self.state = State::Pending { epoch };
        } else if let Some(op) = self.os.measure(epoch) {
            self.in_flight = Some(op);
            self.state = State::Measuring { epoch };
        } else {
            self.fail(epoch, LocationFailure::Failed, now, false);
        }
    }

    fn fail(&mut self, epoch: u64, failure: LocationFailure, now: Instant, disabled: bool) {
        self.shared.push_at(epoch, Err(failure));
        self.state = waiting(epoch, now, disabled);
    }

    /// 出ている許可・測位の操作を取り消す。測位は完了が届くまで `in_flight` に残す。
    fn cancel_all(&mut self) {
        if let State::Asking { op, .. } = &self.state {
            self.os.cancel(op);
        }
        if let Some(op) = &self.in_flight {
            self.os.cancel(op);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn waiting<O>(epoch: u64, now: Instant, disabled: bool) -> State<O> {
    State::Waiting {
        epoch,
        due: now + RETRY_INTERVAL,
        disabled,
    }
}

/// 測位 1 回の失敗を写す。期限まで待って失敗したら `Timeout`（OS の HRESULT の値に依らない）。
#[cfg(any(target_os = "windows", test))]
fn position_failure(disabled: bool, elapsed: Duration, timeout: Duration) -> LocationFailure {
    if disabled {
        LocationFailure::ServiceDisabled
    } else if elapsed >= timeout {
        LocationFailure::Timeout
    } else {
        LocationFailure::Failed
    }
}

/// 開始・停止の手順（`windows-location.md` 3.2）。`W` はワーカーへの口で、初回の開始で作りプロセスに 1 本。
#[cfg(any(target_os = "windows", test))]
struct Control<W> {
    tx: Option<W>,
    running: bool,
}

#[cfg(any(target_os = "windows", test))]
impl<W> Control<W> {
    const fn new() -> Self {
        Self {
            tx: None,
            running: false,
        }
    }

    /// 世代を進め、許可の操作 `access()` を `Start` で送る。`force` なら動いていても始め直す。
    /// - ワーカーを作れなければ `spawn` の失敗（`Unsupported`・`Failed`）を書く。送れなければ `Failed`
    /// - 許可の操作を出せなければ（位置情報の API が無い）`Unsupported` を書き、`Start` は送る
    /// - 失敗の後も動いている扱いのまま。作り直すのは次の再起動（`force`）で、毎回の開始では試さない
    fn start<A>(
        &mut self,
        shared: &SharedLocation,
        force: bool,
        spawn: impl FnOnce() -> Result<W, LocationFailure>,
        access: impl FnOnce() -> Option<A>,
        send: impl FnOnce(&W, Cmd<A>) -> bool,
    ) {
        if self.running && !force {
            return;
        }
        self.running = true;
        let epoch = shared.begin_epoch();
        let tx = match self.tx.take().map_or_else(spawn, Ok) {
            Ok(tx) => self.tx.insert(tx),
            Err(failure) => {
                shared.push_at(epoch, Err(failure));
                return;
            }
        };
        let access = access();
        if access.is_none() {
            shared.push_at(epoch, Err(LocationFailure::Unsupported));
        }
        if !send(tx, Cmd::Start { epoch, access }) {
            self.tx = None;
            shared.push_at(epoch, Err(LocationFailure::Failed));
        }
    }

    /// 世代を進めて `Stop` を送る。動いていなければ何もしない。
    fn stop(&mut self, shared: &SharedLocation, send_stop: impl FnOnce(&W)) {
        if !self.running {
            return;
        }
        self.running = false;
        shared.advance_epoch();
        if let Some(tx) = &self.tx {
            send_stop(tx);
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::Instant;

    use fandhe_platform_windows::winrt_async::spawn;
    use windows::Devices::Geolocation::{
        GeolocationAccessStatus, Geolocator, Geoposition, PositionStatus,
    };
    use windows::Foundation::TimeSpan;
    use windows_future::{IAsyncInfo, IAsyncOperation};

    use super::{Cmd, Control, Os, Worker};
    use crate::contract::{Fix, LocationFailure, SharedLocation};

    type AccessOp = IAsyncOperation<GeolocationAccessStatus>;
    type WinCmd = Cmd<AccessOp>;

    /// 測位の開始・停止の口。`driver.rs` の `WINDOWS_DRIVER` が持ち、そのロックの内側で呼ぶ
    /// （命令が世代の順にキューへ入る）。
    pub(crate) struct WinrtLocation(Control<Sender<WinCmd>>);

    impl WinrtLocation {
        pub(crate) const fn new() -> Self {
            Self(Control::new())
        }

        /// 測位を始める。`force` なら動いていても始め直す。UI スレッドから呼ぶ（同意の画面はそのときだけ出る）。
        pub(crate) fn start(&mut self, shared: &SharedLocation, force: bool) {
            self.0.start(
                shared,
                force,
                || spawn_worker(shared.clone()),
                || Geolocator::RequestAccessAsync().ok(),
                |tx, cmd| tx.send(cmd).is_ok(),
            );
        }

        /// 測位を止める。戻った後は前の世代の結果を書かない。ワーカーの取り消しは待たない。
        pub(crate) fn stop(&mut self, shared: &SharedLocation) {
            self.0.stop(shared, |tx| {
                let _ = tx.send(Cmd::Stop);
            });
        }
    }

    struct WinOs {
        locator: Geolocator,
        tx: Sender<WinCmd>,
    }

    impl Os for WinOs {
        type Access = AccessOp;
        type Op = IAsyncInfo;

        fn watch_access(&mut self, epoch: u64, access: AccessOp) -> Option<IAsyncInfo> {
            watch_access(Ok(access), &self.tx, epoch)
        }

        fn ask_access(&mut self, epoch: u64) -> Option<IAsyncInfo> {
            watch_access(Geolocator::RequestAccessAsync(), &self.tx, epoch)
        }

        fn measure(&mut self, epoch: u64) -> Option<IAsyncInfo> {
            let started = Instant::now();
            let op = self.locator.GetGeopositionAsyncWithAgeAndTimeout(
                TimeSpan::default(),
                TimeSpan::from(crate::LOCATION_TIMEOUT),
            );
            spawn(op, &self.tx, move |r| Cmd::Position {
                epoch,
                fix: r.and_then(|p| to_fix(&p)).ok(),
                elapsed: started.elapsed(),
            })
            .ok()
        }

        fn disabled(&self) -> bool {
            matches!(self.locator.LocationStatus(), Ok(s) if s == PositionStatus::Disabled)
        }

        fn cancel(&mut self, op: &IAsyncInfo) {
            let _ = op.Cancel();
        }
    }

    fn watch_access(
        op: windows::core::Result<AccessOp>,
        tx: &Sender<WinCmd>,
        epoch: u64,
    ) -> Option<IAsyncInfo> {
        spawn(op, tx, move |r| Cmd::Access {
            epoch,
            allowed: r.ok().map(|s| s == GeolocationAccessStatus::Allowed),
        })
        .ok()
    }

    fn to_fix(p: &Geoposition) -> windows::core::Result<Fix> {
        let c = p.Coordinate()?;
        let at = c.Point()?.Position()?;
        Ok(Fix {
            latitude_deg: at.Latitude,
            longitude_deg: at.Longitude,
            accuracy_m: c.Accuracy()?,
        })
    }

    /// ワーカーを作る。`Geolocator` を作れなければ（位置情報の API が無い）`Unsupported`、
    /// スレッドを作れなければ `Failed`。
    fn spawn_worker(shared: SharedLocation) -> Result<Sender<WinCmd>, LocationFailure> {
        let locator = Geolocator::new().map_err(|_| LocationFailure::Unsupported)?;
        let (tx, rx) = mpsc::channel();
        let os = WinOs {
            locator,
            tx: tx.clone(),
        };
        std::thread::Builder::new()
            .name("fandhe-location".to_string())
            .spawn(move || run(Worker::new(os, shared), &rx))
            .map_err(|_| LocationFailure::Failed)?;
        Ok(tx)
    }

    /// ワーカーの本体。キューの受信だけを待ち、`Waiting` の期限で `tick` する。
    fn run(mut worker: Worker<WinOs>, rx: &Receiver<WinCmd>) {
        loop {
            let received = match worker.due() {
                Some(due) => rx.recv_timeout(due.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(cmd) => worker.handle(cmd, Instant::now()),
                Err(RecvTimeoutError::Timeout) => worker.tick(Instant::now()),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::WinrtLocation;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::Location;
    use crate::error::LocationError;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Issued {
        Access(u64),
        Ask(u64),
        Measure(u64),
    }

    /// 出した操作と取り消しを記録する fake。操作の id は出した順に 1, 2, ...。
    #[derive(Default)]
    struct Fake {
        disabled: bool,
        refuse: bool,
        issued: Vec<Issued>,
        cancelled: Vec<usize>,
    }

    impl Fake {
        fn issue(&mut self, op: Issued) -> Option<usize> {
            if self.refuse {
                return None;
            }
            self.issued.push(op);
            Some(self.issued.len())
        }
    }

    impl Os for Fake {
        type Access = ();
        type Op = usize;
        fn watch_access(&mut self, epoch: u64, (): ()) -> Option<usize> {
            self.issue(Issued::Access(epoch))
        }
        fn ask_access(&mut self, epoch: u64) -> Option<usize> {
            self.issue(Issued::Ask(epoch))
        }
        fn measure(&mut self, epoch: u64) -> Option<usize> {
            self.issue(Issued::Measure(epoch))
        }
        fn disabled(&self) -> bool {
            self.disabled
        }
        fn cancel(&mut self, op: &usize) {
            self.cancelled.push(*op);
        }
    }

    fn fix(lat: f64) -> Fix {
        Fix {
            latitude_deg: lat,
            longitude_deg: 139.0,
            accuracy_m: 10.0,
        }
    }

    fn worker() -> Worker<Fake> {
        Worker::new(Fake::default(), SharedLocation::new())
    }

    /// UI 側の開始（世代を進めて `Start` を送る）。
    fn start(w: &mut Worker<Fake>, now: Instant) -> u64 {
        let epoch = w.shared.begin_epoch();
        w.handle(
            Cmd::Start {
                epoch,
                access: Some(()),
            },
            now,
        );
        epoch
    }

    fn allow(w: &mut Worker<Fake>, epoch: u64, allowed: Option<bool>, now: Instant) {
        w.handle(Cmd::Access { epoch, allowed }, now);
    }

    fn position(w: &mut Worker<Fake>, epoch: u64, fix: Option<Fix>, now: Instant) {
        let elapsed = Duration::from_secs(1);
        w.handle(
            Cmd::Position {
                epoch,
                fix,
                elapsed,
            },
            now,
        );
    }

    fn measures(w: &Worker<Fake>) -> Vec<u64> {
        w.os.issued
            .iter()
            .filter_map(|i| match i {
                Issued::Measure(e) => Some(*e),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn restart_while_measuring_waits_for_previous_position() {
        let now = Instant::now();
        let mut w = worker();
        let e1 = start(&mut w, now);
        allow(&mut w, e1, Some(true), now);
        assert_eq!(measures(&w), [e1]);

        let e2 = start(&mut w, now);
        assert!(w.os.cancelled.contains(&2), "前の測位を取り消す");
        allow(&mut w, e2, Some(true), now);
        assert_eq!(
            measures(&w),
            [e1],
            "前の測位が終わるまで新しい測位を出さない"
        );

        position(&mut w, e1, Some(fix(1.0)), now);
        assert_eq!(measures(&w), [e1, e2]);
        assert_eq!(w.shared.last_fix(), Ok(None), "前の世代の結果は書かない");

        position(&mut w, e2, Some(fix(2.0)), now);
        assert_eq!(w.shared.last_fix(), Ok(Some(fix(2.0))));
    }

    #[test]
    fn stop_cancels_measurement_and_drops_its_result() {
        let now = Instant::now();
        let mut w = worker();
        let e1 = start(&mut w, now);
        allow(&mut w, e1, Some(true), now);
        // UI 側の停止: 世代を進めてから `Stop`。
        w.shared.advance_epoch();
        w.handle(Cmd::Stop, now);
        assert_eq!(w.os.cancelled, [2]);
        position(&mut w, e1, Some(fix(1.0)), now);
        assert_eq!(w.shared.last_fix(), Ok(None));
        assert_eq!(w.due(), None, "止めた後は測位を続けない");
    }

    #[test]
    fn stale_result_is_dropped_even_before_worker_sees_restart() {
        let now = Instant::now();
        let mut w = worker();
        let e1 = start(&mut w, now);
        allow(&mut w, e1, Some(true), now);
        // UI 側が世代を進めた後、`Start` がまだキューにある間に前の測位が届く。
        let _e2 = w.shared.begin_epoch();
        position(&mut w, e1, Some(fix(1.0)), now);
        assert_eq!(w.shared.last_fix(), Ok(None));
    }

    #[test]
    fn start_without_access_keeps_unsupported_and_cancels_previous() {
        let now = Instant::now();
        let mut w = worker();
        let e1 = start(&mut w, now);
        allow(&mut w, e1, Some(true), now);
        let e2 = w.shared.begin_epoch();
        w.shared.push_at(e2, Err(LocationFailure::Unsupported));
        w.handle(
            Cmd::Start {
                epoch: e2,
                access: None,
            },
            now,
        );
        assert_eq!(w.os.cancelled, [2]);
        position(&mut w, e1, Some(fix(1.0)), now);
        assert_eq!(w.shared.last_fix(), Err(LocationError::Unsupported));
        assert_eq!(measures(&w), [e1]);
    }

    #[test]
    fn restart_while_asking_cancels_previous_access() {
        let now = Instant::now();
        let mut w = worker();
        let e1 = start(&mut w, now);
        let e2 = start(&mut w, now);
        assert_eq!(w.os.cancelled, [1]);
        allow(&mut w, e1, Some(true), now);
        assert!(measures(&w).is_empty(), "前の世代の許可では測らない");
        allow(&mut w, e2, Some(true), now);
        assert_eq!(measures(&w), [e2]);
    }

    #[test]
    fn denied_and_failed_access_do_not_measure() {
        let now = Instant::now();
        let mut w = worker();
        let e = start(&mut w, now);
        allow(&mut w, e, Some(false), now);
        assert_eq!(w.shared.last_fix(), Err(LocationError::PermissionDenied));

        let e = start(&mut w, now);
        allow(&mut w, e, None, now);
        assert!(matches!(
            w.shared.last_fix(),
            Err(LocationError::Internal(_))
        ));
        assert!(measures(&w).is_empty());
        assert_eq!(w.due(), None);
    }

    #[test]
    fn disabled_then_enabled_asks_again_before_measuring() {
        let now = Instant::now();
        let later = |s| now + RETRY_INTERVAL * s;
        let mut w = worker();
        w.os.disabled = true;
        let e = start(&mut w, now);
        allow(&mut w, e, Some(false), now);
        assert!(matches!(
            w.shared.last_fix(),
            Err(LocationError::Disabled(_))
        ));

        w.tick(later(1));
        assert_eq!(w.os.issued, [Issued::Access(e)], "無効の間は聞き直さない");
        w.os.disabled = false;
        w.tick(later(2));
        assert_eq!(w.os.issued, [Issued::Access(e), Issued::Ask(e)]);
        allow(&mut w, e, Some(true), later(2));
        assert_eq!(measures(&w), [e]);
    }

    #[test]
    fn measures_again_after_interval() {
        let now = Instant::now();
        let mut w = worker();
        let e = start(&mut w, now);
        allow(&mut w, e, Some(true), now);
        position(&mut w, e, Some(fix(1.0)), now);
        assert_eq!(w.due(), Some(now + RETRY_INTERVAL));
        w.tick(now + RETRY_INTERVAL / 2);
        assert_eq!(measures(&w), [e], "期限前は測らない");
        w.tick(now + RETRY_INTERVAL);
        assert_eq!(measures(&w), [e, e]);
    }

    #[test]
    fn measure_start_failure_retries_after_interval() {
        let now = Instant::now();
        let mut w = worker();
        let e = start(&mut w, now);
        w.os.refuse = true;
        allow(&mut w, e, Some(true), now);
        assert!(matches!(
            w.shared.last_fix(),
            Err(LocationError::Internal(_))
        ));
        w.os.refuse = false;
        w.tick(now + RETRY_INTERVAL);
        assert_eq!(measures(&w), [e]);
    }

    #[test]
    fn ask_failure_after_enabled_retries_after_interval() {
        let now = Instant::now();
        let mut w = worker();
        w.os.disabled = true;
        let e = start(&mut w, now);
        allow(&mut w, e, Some(false), now);
        w.os.disabled = false;
        w.os.refuse = true;
        w.tick(now + RETRY_INTERVAL);
        assert!(matches!(
            w.shared.last_fix(),
            Err(LocationError::Internal(_))
        ));
        w.os.refuse = false;
        w.tick(now + RETRY_INTERVAL * 2);
        assert_eq!(w.os.issued.last(), Some(&Issued::Ask(e)));
    }

    #[test]
    fn disabled_while_measuring_pushes_service_disabled_and_keeps_polling() {
        let now = Instant::now();
        let mut w = worker();
        let e = start(&mut w, now);
        allow(&mut w, e, Some(true), now);
        position(&mut w, e, Some(fix(1.0)), now);
        w.os.disabled = true;
        w.tick(now + RETRY_INTERVAL);
        assert!(matches!(
            w.shared.last_fix(),
            Err(LocationError::Disabled(_))
        ));
        w.os.disabled = false;
        w.tick(now + RETRY_INTERVAL * 2);
        assert_eq!(measures(&w), [e, e]);
    }

    /// 開始の手順を試験用の口で呼ぶ。`spawn` の結果を返し、送った `Start` の数を `sent` に足す。
    fn control_start(
        c: &mut Control<()>,
        shared: &SharedLocation,
        force: bool,
        spawn: Result<(), LocationFailure>,
        sent: &mut usize,
    ) {
        c.start(
            shared,
            force,
            || spawn,
            || Some(()),
            |(), _| {
                *sent += 1;
                true
            },
        );
    }

    #[test]
    fn spawn_failures_keep_unsupported_and_failed_apart() {
        let shared = SharedLocation::new();
        let mut sent = 0;
        let mut c = Control::new();
        control_start(
            &mut c,
            &shared,
            false,
            Err(LocationFailure::Unsupported),
            &mut sent,
        );
        assert_eq!(shared.last_fix(), Err(LocationError::Unsupported));

        let mut c = Control::new();
        control_start(
            &mut c,
            &shared,
            false,
            Err(LocationFailure::Failed),
            &mut sent,
        );
        assert!(matches!(shared.last_fix(), Err(LocationError::Internal(_))));
        assert_eq!(sent, 0);
    }

    #[test]
    fn spawn_failure_is_retried_by_forced_restart_only() {
        let shared = SharedLocation::new();
        let mut sent = 0;
        let mut c = Control::new();
        control_start(
            &mut c,
            &shared,
            false,
            Err(LocationFailure::Failed),
            &mut sent,
        );
        control_start(&mut c, &shared, false, Ok(()), &mut sent);
        assert_eq!(sent, 0, "毎回の開始では作り直さない");
        assert!(matches!(shared.last_fix(), Err(LocationError::Internal(_))));

        control_start(&mut c, &shared, true, Ok(()), &mut sent);
        assert_eq!(sent, 1, "再起動で作り直して送る");
        assert_eq!(shared.last_fix(), Ok(None));
    }

    #[test]
    fn send_failure_respawns_on_forced_restart() {
        let shared = SharedLocation::new();
        let spawned = std::cell::Cell::new(0);
        let mut c = Control::new();
        let start = |c: &mut Control<()>, ok: bool| {
            c.start(
                &shared,
                true,
                || {
                    spawned.set(spawned.get() + 1);
                    Ok(())
                },
                || Some(()),
                |(), _| ok,
            );
        };
        start(&mut c, false);
        start(&mut c, true);
        assert_eq!(spawned.get(), 2, "送れなかった口は捨てて作り直す");
        start(&mut c, true);
        assert_eq!(spawned.get(), 2, "送れた口は使い回す");
        assert_eq!(shared.last_fix(), Ok(None));
    }

    #[test]
    fn stop_sends_once_and_drops_later_results() {
        let shared = SharedLocation::new();
        let mut sent = 0;
        let mut c = Control::new();
        control_start(&mut c, &shared, false, Ok(()), &mut sent);
        let epoch = shared.begin_epoch();
        let mut stops = 0;
        c.stop(&shared, |()| stops += 1);
        c.stop(&shared, |()| stops += 1);
        assert_eq!(stops, 1, "止まっていれば送らない");
        assert!(!shared.push_at(epoch, Ok(fix(1.0))), "止めた後は書かない");
    }

    #[test]
    fn position_failure_mapping() {
        let t = Duration::from_secs(30);
        assert_eq!(
            position_failure(true, t, t),
            LocationFailure::ServiceDisabled
        );
        assert_eq!(position_failure(false, t, t), LocationFailure::Timeout);
        assert_eq!(
            position_failure(false, Duration::from_secs(1), t),
            LocationFailure::Failed
        );
    }
}

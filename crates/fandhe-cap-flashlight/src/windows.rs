//! Windows 向けライト（トーチ）実装（Issue #459、親 #106）。`driver` の dispatch
//! （Windows 経路）から呼ばれ、WinRT `Windows.Devices.Lights.Lamp` で点灯 / 消灯する
//! （契約は `crate::contract`）。最小化での消灯は `driver` 側が
//! 通常の `set_on(false)` 経路に載せる。
//!
//! # 流れ
//!
//! - `set_on(true)`（ワーカースレッド）: 未保持なら `Lamp::GetDefaultAsync()` の完了を
//!   `SetCompleted` の通知で受け、[`ACQUIRE_TIMEOUT`] まで待つ（#501）。未完了の取得は static の
//!   記録（[`Acquirer`]、世代つき）が持ち、期限切れ・`SetCompleted` の失敗は取消中として残して
//!   `Cancel` し `Internal`（ドライバの走行中の印が外れる）。遅れて届いた `Lamp` は通知か次の
//!   `set_on(true)` の `Status()` の確認が点けずに `Close` する。取消中・未解放（`Close` の失敗）の
//!   間は取得を始めず busy（`Internal`）。規則は `crate::contract`「Windows の取得」。null
//!   （`e.code().0 == 0`）は `Unsupported`、他は `Internal`。`SetIsEnabled(true)` に失敗したら
//!   `Close` して保持しない。成功したら `Lamp` を保持する。保持済みなら `SetIsEnabled(true)` を呼び、
//!   失敗したら（他のアプリに取られた等で失効）`Close` して手放し、取り直しを 1 回だけ行う（#500）
//! - `set_on(false)`: 未保持は `Ok`。`SetIsEnabled(false)` が成功したら `Close` して手放す。
//!   失敗したら保持したまま `Internal`（手放すと点いたまま「消灯」と見せる嘘になり、再試行もできない）
//! - `is_on`（UI スレッド。ブロックしない）: `Unsupported` 確定済みならそれを返す。保持中は
//!   `IsEnabled` の実値（失敗は `Internal`、前回値は返さない）。未保持は `Some(false)`
//!
//! `Lamp` の保持のロックは取得の待ちをまたいで持たない（UI スレッドの `is_on` を止めないため）。HRESULT・
//! デバイス id はログにも画面にも出さない（security.md A09）。`unsafe` と `RoInitialize` は
//! 使わない（既存の Windows 実装群と同じ前提）。
//!
//! 一次情報:
//! <https://learn.microsoft.com/en-us/uwp/api/windows.devices.lights.lamp>
//! <https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/camera-independent-flashlight>
//!
//! # 既知の天井
//!
//! - パッケージ無しの素の exe から `GetDefaultAsync` が届くかは実機確認待ち（#456）。届かない
//!   と判明したら対応表の `done` を取り下げる
//! - 取消中のまま終わらない操作・`Close` が失敗し続ける `Lamp` の間は `set_on(true)` が busy を
//!   返し続ける（ライトは点いていない）。プロセス終了時に残った記録は OS に任せる
//! - 最初の点灯要求までは搭載の有無が分からず「消灯しています」と出る。画面を開いただけで
//!   ライトの利用権を取らないため、事前の probe はしない
//! - `AvailabilityChanged` は購読しない。終了時の後片付けは OS に任せる
//! - ローカルに MSVC が無く、型検査は `x86_64-pc-windows-gnu` のみ

#[cfg(any(target_os = "windows", test))]
use crate::error::FlashlightError;

/// `GetDefaultAsync` の失敗 HRESULT を契約のエラーへ写す。0（S_OK + null）は搭載ライト無し。
/// HRESULT 自体は返さない。
#[cfg(any(target_os = "windows", test))]
fn default_failure(code: i32) -> FlashlightError {
    if code == 0 {
        FlashlightError::Unsupported
    } else {
        FlashlightError::Internal("flashlight")
    }
}

/// `GetDefaultAsync` の完了を待つ期限。超えたら失敗を確定する（契約表 3「取得待ちが固着しない」）。
#[cfg(any(target_os = "windows", test))]
const ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 取得の操作（`IAsyncOperation<Lamp>`）のうち記録が使うもの。試験で代役に差し替える。
#[cfg(any(target_os = "windows", test))]
trait AcquireOp: Clone {
    type Lamp: LampOps;
    /// 終わっていれば結果（`Completed` なら `GetResults`、失敗は HRESULT、取消・エラーは -1）。
    /// `Started` のまま・`Status()` が読めないなら `None`。
    fn poll(&self) -> Option<Result<Self::Lamp, i32>>;
    /// 取り消しを頼む。戻り値は状態の遷移に使わない（契約「`Cancel` の失敗」）。
    fn cancel(&self);
}

/// 未完了の取得の記録の状態（契約 `crate::contract`「Windows の取得」）。
#[cfg(any(target_os = "windows", test))]
enum Pending<O: AcquireOp> {
    Idle,
    /// 待機中。`result` は通知が `deadline` より前と判定した結果だけ（ワーカーが取り出す）。
    Waiting {
        generation: u64,
        op: O,
        deadline: std::time::Instant,
        result: Option<Result<O::Lamp, i32>>,
    },
    /// 期限切れ・`SetCompleted` の失敗の後。終わりを見た側が回収する。
    Canceling {
        generation: u64,
        op: O,
    },
    /// 回収で `Close` に失敗した `Lamp`。次の `set_on(true)` が `Close` をやり直す。
    Unreleased(O::Lamp),
}

#[cfg(any(target_os = "windows", test))]
struct Record<O: AcquireOp> {
    generation: u64,
    pending: Pending<O>,
}

/// 未完了の取得の記録（本番はプロセスで 1 つの static、要求より長く生きる）。待ち・通知・回収は
/// すべて `record` のロックの中で記録を読み替える。完了の通知はロックの外から来る前提。
#[cfg(any(target_os = "windows", test))]
struct Acquirer<O: AcquireOp> {
    record: std::sync::Mutex<Record<O>>,
    delivered: std::sync::Condvar,
}

/// 取り出した結果を回収する。`Lamp` は点けずに `Close` し、失敗したら未解放として残す。
#[cfg(any(target_os = "windows", test))]
fn reclaimed<O: AcquireOp>(result: Result<O::Lamp, i32>) -> Pending<O> {
    match result {
        Ok(lamp) if lamp.close().is_err() => Pending::Unreleased(lamp),
        _ => Pending::Idle,
    }
}

#[cfg(any(target_os = "windows", test))]
fn busy() -> FlashlightError {
    FlashlightError::Internal("flashlight")
}

#[cfg(any(target_os = "windows", test))]
impl<O: AcquireOp> Acquirer<O> {
    const fn new() -> Self {
        Self {
            record: std::sync::Mutex::new(Record {
                generation: 0,
                pending: Pending::Idle,
            }),
            delivered: std::sync::Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Record<O>> {
        self.record.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `start`（`GetDefaultAsync`）で取得を始め、`subscribe`（`SetCompleted`。番号を捕まえて
    /// [`Self::on_completed`] を呼ぶ）で通知を受け、`timeout` まで待つ。前の取得が取消中・未解放で
    /// 片付かなければ始めずに busy（`Internal`）。`subscribe` は通知をその場で呼びうるのでロックの外で呼ぶ。
    fn acquire(
        &self,
        start: impl FnOnce() -> Result<O, i32>,
        subscribe: impl FnOnce(&O, u64) -> Result<(), ()>,
        timeout: std::time::Duration,
    ) -> Result<O::Lamp, FlashlightError> {
        let deadline = std::time::Instant::now() + timeout;
        let (op, generation) = {
            let mut record = self.lock();
            Self::settle(&mut record)?;
            let op = start().map_err(default_failure)?;
            record.generation += 1;
            let generation = record.generation;
            record.pending = Pending::Waiting {
                generation,
                op: op.clone(),
                deadline,
                result: None,
            };
            (op, generation)
        };
        let subscribed = subscribe(&op, generation).is_ok();
        let mut record = self.lock();
        if subscribed {
            let wait = deadline.saturating_duration_since(std::time::Instant::now());
            record = self
                .delivered
                .wait_timeout_while(record, wait, |r| {
                    matches!(&r.pending,
                        Pending::Waiting { generation: g, result: None, .. } if *g == generation)
                })
                .unwrap_or_else(|p| p.into_inner())
                .0;
            // 結果は通知が期限内と判定したときだけ入っている。
            if let Pending::Waiting {
                generation: g,
                result,
                ..
            } = &mut record.pending
                && *g == generation
                && let Some(result) = result.take()
            {
                record.pending = Pending::Idle;
                return result.map_err(default_failure);
            }
        }
        // 待ちが明けたロックのまま諦める。届いていた結果は捨てずに回収し、未着なら取消中へ移す。
        let cancel = match std::mem::replace(&mut record.pending, Pending::Idle) {
            Pending::Waiting {
                generation: g,
                op,
                result,
                ..
            } if g == generation => match result {
                Some(result) => {
                    record.pending = reclaimed(result);
                    false
                }
                None => {
                    record.pending = Pending::Canceling { generation, op };
                    true
                }
            },
            other => {
                record.pending = other;
                false
            }
        };
        drop(record);
        // `Cancel` は通知をその場で呼びうるのでロックの外。
        if cancel {
            op.cancel();
        }
        Err(busy())
    }

    /// 取得の入口で前の記録を片付ける。取消中は `Status()` で終わりを見たら回収し、未解放は `Close` を
    /// やり直す。片付かなければ busy。
    fn settle(record: &mut Record<O>) -> Result<(), FlashlightError> {
        record.pending = match std::mem::replace(&mut record.pending, Pending::Idle) {
            Pending::Idle => Pending::Idle,
            Pending::Unreleased(lamp) if lamp.close().is_err() => Pending::Unreleased(lamp),
            Pending::Unreleased(_) => Pending::Idle,
            Pending::Canceling { generation, op } => match op.poll() {
                Some(result) => reclaimed(result),
                None => Pending::Canceling { generation, op },
            },
            waiting @ Pending::Waiting { .. } => waiting,
        };
        match record.pending {
            Pending::Idle => Ok(()),
            _ => Err(busy()),
        }
    }

    /// 完了の通知（`SetCompleted` のハンドラ）。自分の番号と記録の番号が一致したときだけ取り出す。
    /// 待機中は期限をロックの中で見て、期限内ならワーカーへ渡して起こし、期限後ならその場で回収する。
    /// 取消中ならその場で回収する。`Status()` が読めなければ記録をそのまま残す（期限切れ・次の要求に任せる）。
    fn on_completed(&self, generation: u64) {
        let mut record = self.lock();
        let current = std::mem::replace(&mut record.pending, Pending::Idle);
        record.pending = match current {
            Pending::Waiting {
                generation: g,
                op,
                deadline,
                result: None,
            } if g == generation => match op.poll() {
                Some(result) if std::time::Instant::now() < deadline => Pending::Waiting {
                    generation,
                    op,
                    deadline,
                    result: Some(result),
                },
                Some(result) => reclaimed(result),
                None => Pending::Waiting {
                    generation,
                    op,
                    deadline,
                    result: None,
                },
            },
            Pending::Canceling { generation: g, op } if g == generation => match op.poll() {
                Some(result) => reclaimed(result),
                None => Pending::Canceling { generation, op },
            },
            other => other,
        };
        self.delivered.notify_all();
    }
}

/// 点灯の流れが使う `Lamp` の操作。試験で代役に差し替えるための薄い trait。
#[cfg(any(target_os = "windows", test))]
trait LampOps {
    fn set_enabled(&self, on: bool) -> Result<(), ()>;
    fn close(&self) -> Result<(), ()>;
}

/// `set_on(true)` の本体。保持済みの点灯に失敗したら失効とみなして手放し、`acquire` で
/// 1 回だけ取り直す。`acquire`（期限付きで待つ）はロックを外して呼ぶ。
#[cfg(any(target_os = "windows", test))]
fn turn_on<L: LampOps>(
    slot: &std::sync::Mutex<Option<L>>,
    acquire: impl FnOnce() -> Result<L, FlashlightError>,
) -> Result<(), FlashlightError> {
    let lock = || slot.lock().unwrap_or_else(|p| p.into_inner());
    {
        let mut guard = lock();
        if let Some(lamp) = guard.as_ref() {
            if lamp.set_enabled(true).is_ok() {
                return Ok(());
            }
            if let Some(stale) = guard.take() {
                let _ = stale.close();
            }
        }
    }
    let lamp = acquire()?;
    if lamp.set_enabled(true).is_err() {
        let _ = lamp.close();
        return Err(FlashlightError::Internal("flashlight"));
    }
    if let Some(old) = lock().replace(lamp) {
        let _ = old.close();
    }
    Ok(())
}

/// メインウィンドウが最小化中か。ウィンドウ未取得なら `None`（`unsafe` を本ファイルに閉じるための薄い関数）。
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn main_window_minimized() -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    let hwnd = fandhe_platform_windows::window()?;
    // SAFETY: `hwnd` は `remember_window` が控えたメインウィンドウで、プロセス生存中は有効。
    // `IsIconic` は無効な HWND でも FALSE を返すだけで副作用がない。
    Some(unsafe { IsIconic(hwnd) }.as_bool())
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};

    use windows::Devices::Lights::Lamp;
    use windows_future::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};

    use super::{ACQUIRE_TIMEOUT, AcquireOp, Acquirer, LampOps, turn_on};
    use crate::contract::Flashlight;
    use crate::error::FlashlightError;

    /// 点灯中だけ保持する `Lamp`（プロセスで 1 個）と、搭載無し確定の印。
    #[derive(Default)]
    struct WindowsFlashlight {
        lamp: Mutex<Option<Lamp>>,
        unsupported: AtomicBool,
    }

    pub(crate) fn implementation() -> Arc<dyn Flashlight> {
        Arc::new(WindowsFlashlight::default())
    }

    fn lock(m: &Mutex<Option<Lamp>>) -> MutexGuard<'_, Option<Lamp>> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }

    impl LampOps for Lamp {
        fn set_enabled(&self, on: bool) -> Result<(), ()> {
            self.SetIsEnabled(on).map_err(|_| ())
        }
        fn close(&self) -> Result<(), ()> {
            self.Close().map_err(|_| ())
        }
    }

    impl AcquireOp for IAsyncOperation<Lamp> {
        type Lamp = Lamp;
        fn poll(&self) -> Option<Result<Lamp, i32>> {
            match self.Status() {
                Ok(AsyncStatus::Completed) => Some(self.GetResults().map_err(|e| e.code().0)),
                Ok(AsyncStatus::Started) | Err(_) => None,
                // エラー・キャンセルは null（0）と区別して Internal へ寄せる。
                Ok(_) => Some(Err(-1)),
            }
        }
        fn cancel(&self) {
            let _ = self.Cancel();
        }
    }

    /// 未完了の取得の記録（プロセスで 1 つ。`WindowsFlashlight` より長く生きる）。
    static ACQUIRER: Acquirer<IAsyncOperation<Lamp>> = Acquirer::new();

    /// `GetDefaultAsync` を期限付きで待つ。通知は自分の番号を捕まえて記録へ渡す。
    fn acquire_default() -> Result<Lamp, FlashlightError> {
        ACQUIRER.acquire(
            || Lamp::GetDefaultAsync().map_err(|e| e.code().0),
            |op, generation| {
                op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
                    ACQUIRER.on_completed(generation);
                    Ok(())
                }))
                .map_err(|_| ())
            },
            ACQUIRE_TIMEOUT,
        )
    }

    fn internal() -> FlashlightError {
        FlashlightError::Internal("flashlight")
    }

    impl Flashlight for WindowsFlashlight {
        fn set_on(&self, on: bool) -> Result<(), FlashlightError> {
            if on {
                turn_on(&self.lamp, || {
                    acquire_default().inspect_err(|err| {
                        if matches!(err, FlashlightError::Unsupported) {
                            self.unsupported.store(true, Ordering::Relaxed);
                        }
                    })
                })
            } else {
                let mut guard = lock(&self.lamp);
                let Some(lamp) = guard.as_ref() else {
                    return Ok(());
                };
                // 失敗時は保持を続ける（実際には点いたままなので、`is_on` が嘘をつかない）。
                lamp.SetIsEnabled(false).map_err(|_| internal())?;
                if let Some(lamp) = guard.take() {
                    let _ = lamp.Close();
                }
                Ok(())
            }
        }

        fn is_on(&self) -> Result<Option<bool>, FlashlightError> {
            if self.unsupported.load(Ordering::Relaxed) {
                return Err(FlashlightError::Unsupported);
            }
            match lock(&self.lamp).as_ref() {
                Some(lamp) => lamp.IsEnabled().map(Some).map_err(|_| internal()),
                None => Ok(Some(false)),
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::implementation;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::time::Duration;

    /// `Lamp` の代役。`ok` が偽なら点灯に失敗する（失効を模す）。`close_ok` が偽なら `Close` に失敗する。
    struct FakeLamp {
        ok: bool,
        closed: Rc<Cell<bool>>,
        close_ok: Rc<Cell<bool>>,
    }

    impl LampOps for FakeLamp {
        fn set_enabled(&self, _on: bool) -> Result<(), ()> {
            if self.ok { Ok(()) } else { Err(()) }
        }
        fn close(&self) -> Result<(), ()> {
            if !self.close_ok.get() {
                return Err(());
            }
            self.closed.set(true);
            Ok(())
        }
    }

    fn lamp(ok: bool) -> (FakeLamp, Rc<Cell<bool>>) {
        let closed = Rc::new(Cell::new(false));
        (
            FakeLamp {
                ok,
                closed: closed.clone(),
                close_ok: Rc::new(Cell::new(true)),
            },
            closed,
        )
    }

    /// `IAsyncOperation<Lamp>` の代役。`done` が `None` の間は `Started`。
    #[derive(Clone, Default)]
    struct FakeOp {
        done: Rc<RefCell<Option<Result<FakeLamp, i32>>>>,
        cancels: Rc<Cell<u32>>,
    }

    impl FakeOp {
        fn finish(&self, result: Result<FakeLamp, i32>) {
            *self.done.borrow_mut() = Some(result);
        }
    }

    impl AcquireOp for FakeOp {
        type Lamp = FakeLamp;
        fn poll(&self) -> Option<Result<FakeLamp, i32>> {
            self.done.borrow_mut().take()
        }
        fn cancel(&self) {
            // 取り消しが効かない（`Cancel` の失敗）を模し、状態は変えない。
            self.cancels.set(self.cancels.get() + 1);
        }
    }

    const SHORT: Duration = Duration::from_millis(10);

    /// `op` で取得を始め、通知を張らずに期限まで待つ（完了しない `GetDefaultAsync`）。番号を返す。
    fn time_out(acq: &Acquirer<FakeOp>, op: &FakeOp) -> u64 {
        let generation = Cell::new(0);
        let result = acq.acquire(
            || Ok(op.clone()),
            |_, g| {
                generation.set(g);
                Ok(())
            },
            SHORT,
        );
        assert!(matches!(result, Err(FlashlightError::Internal(_))));
        generation.get()
    }

    /// 取得を始めようとしたか（`start` が呼ばれたか）と結果を返す。結果はその場の通知で届ける。
    fn try_acquire(
        acq: &Acquirer<FakeOp>,
        result: Result<FakeLamp, i32>,
    ) -> (bool, Result<FakeLamp, FlashlightError>) {
        let started = Cell::new(false);
        let op = FakeOp::default();
        op.finish(result);
        let got = acq.acquire(
            || {
                started.set(true);
                Ok(op.clone())
            },
            |_, g| {
                acq.on_completed(g);
                Ok(())
            },
            ACQUIRE_TIMEOUT,
        );
        (started.get(), got)
    }

    #[test]
    fn stale_lamp_is_closed_and_reacquired() {
        let (stale, stale_closed) = lamp(false);
        let slot = Mutex::new(Some(stale));
        let (fresh, fresh_closed) = lamp(true);
        let acquired = Cell::new(0);
        let result = turn_on(&slot, || {
            acquired.set(acquired.get() + 1);
            Ok(fresh)
        });
        assert!(result.is_ok());
        assert_eq!(acquired.get(), 1);
        assert!(stale_closed.get());
        assert!(!fresh_closed.get());
        assert!(slot.lock().unwrap().as_ref().is_some_and(|l| l.ok));
    }

    #[test]
    fn held_lamp_that_works_is_not_reacquired() {
        let (held, closed) = lamp(true);
        let slot = Mutex::new(Some(held));
        let result = turn_on(&slot, || panic!("取り直さない"));
        assert!(result.is_ok());
        assert!(!closed.get());
    }

    #[test]
    fn reacquire_failure_is_returned_and_nothing_is_held() {
        let (stale, _) = lamp(false);
        let slot = Mutex::new(Some(stale));
        let result = turn_on(&slot, || Err(FlashlightError::Internal("flashlight")));
        assert!(matches!(result, Err(FlashlightError::Internal(_))));
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn results_delivered_in_time_are_mapped_as_before() {
        let acq = Acquirer::new();
        let (fresh, closed) = lamp(true);
        let (_, got) = try_acquire(&acq, Ok(fresh));
        assert!(got.is_ok());
        assert!(!closed.get());
        assert!(matches!(
            try_acquire(&acq, Err(0)).1,
            Err(FlashlightError::Unsupported)
        ));
        assert!(matches!(
            try_acquire(&acq, Err(-1)).1,
            Err(FlashlightError::Internal(_))
        ));
        // どれも記録を残さない（次の取得が始まる）。
        assert!(try_acquire(&acq, Err(-1)).0);
    }

    #[test]
    fn start_failure_leaves_no_record() {
        let acq = Acquirer::<FakeOp>::new();
        let result = acq.acquire(|| Err(-1), |_, _| panic!("張らない"), SHORT);
        assert!(matches!(result, Err(FlashlightError::Internal(_))));
        assert!(try_acquire(&acq, Err(-1)).0);
    }

    #[test]
    fn timeout_cancels_and_stays_busy_while_started() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        time_out(&acq, &op);
        assert_eq!(op.cancels.get(), 1);
        // `Cancel` が効かず `Started` のまま → 始めずに busy。何度でも同じ。
        for _ in 0..2 {
            let (started, got) = try_acquire(&acq, Err(-1));
            assert!(!started);
            assert!(matches!(got, Err(FlashlightError::Internal(_))));
        }
    }

    #[test]
    fn late_lamp_is_closed_by_the_notification() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        let generation = time_out(&acq, &op);
        let (late, closed) = lamp(true);
        op.finish(Ok(late));
        acq.on_completed(generation);
        assert!(closed.get());
        let (fresh, _) = lamp(true);
        let (started, got) = try_acquire(&acq, Ok(fresh));
        assert!(started);
        assert!(got.is_ok());
    }

    #[test]
    fn finished_cancel_is_reclaimed_by_status_at_the_next_request() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        time_out(&acq, &op);
        // 通知は来ないが、操作は終わっている。
        let (late, closed) = lamp(true);
        op.finish(Ok(late));
        let (fresh, _) = lamp(true);
        let (started, got) = try_acquire(&acq, Ok(fresh));
        assert!(closed.get());
        assert!(started);
        assert!(got.is_ok());
    }

    #[test]
    fn subscribe_failure_cancels_and_is_reclaimed_later() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        let result = acq.acquire(|| Ok(op.clone()), |_, _| Err(()), ACQUIRE_TIMEOUT);
        assert!(matches!(result, Err(FlashlightError::Internal(_))));
        assert_eq!(op.cancels.get(), 1);
        assert!(!try_acquire(&acq, Err(-1)).0);
        let (late, closed) = lamp(true);
        op.finish(Ok(late));
        assert!(try_acquire(&acq, Err(-1)).0);
        assert!(closed.get());
    }

    #[test]
    fn stale_notification_does_not_take_the_current_record() {
        let acq = Acquirer::new();
        let old = FakeOp::default();
        let old_generation = time_out(&acq, &old);
        old.finish(Err(-1));
        let op = FakeOp::default();
        let (fresh, _) = lamp(true);
        let got = acq.acquire(
            || Ok(op.clone()),
            |_, g| {
                // 前の取得の通知が遅れて届く（今の操作は `Started` のまま）。
                acq.on_completed(old_generation);
                op.finish(Ok(fresh));
                acq.on_completed(g);
                Ok(())
            },
            ACQUIRE_TIMEOUT,
        );
        assert!(got.is_ok());
    }

    #[test]
    fn unreleased_lamp_is_closed_before_the_next_acquire() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        let generation = time_out(&acq, &op);
        let (late, closed) = lamp(true);
        let close_ok = late.close_ok.clone();
        close_ok.set(false);
        op.finish(Ok(late));
        acq.on_completed(generation);
        // `Close` が失敗し続ける間は始めずに busy。
        let (started, got) = try_acquire(&acq, Err(-1));
        assert!(!started);
        assert!(matches!(got, Err(FlashlightError::Internal(_))));
        assert!(!closed.get());
        close_ok.set(true);
        let (fresh, _) = lamp(true);
        let (started, got) = try_acquire(&acq, Ok(fresh));
        assert!(closed.get());
        assert!(started);
        assert!(got.is_ok());
    }

    #[test]
    fn lamp_delivered_after_the_deadline_is_closed_and_not_returned() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        let (late, closed) = lamp(true);
        let late = RefCell::new(Some(late));
        // 期限 0: 購読の中で届く結果はすべて期限後。
        let got = acq.acquire(
            || Ok(op.clone()),
            |_, g| {
                op.finish(Ok(late.take().expect("1 回だけ")));
                acq.on_completed(g);
                Ok(())
            },
            Duration::ZERO,
        );
        assert!(matches!(got, Err(FlashlightError::Internal(_))));
        assert!(closed.get());
        assert!(try_acquire(&acq, Err(-1)).0);
    }

    #[test]
    fn result_delivered_before_giving_up_is_closed() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        let (lamp_, closed) = lamp(true);
        let lamp_ = RefCell::new(Some(lamp_));
        // 期限内に結果が届いた直後に購読の失敗で取消へ移る。
        let got = acq.acquire(
            || Ok(op.clone()),
            |_, g| {
                op.finish(Ok(lamp_.take().expect("1 回だけ")));
                acq.on_completed(g);
                Err(())
            },
            ACQUIRE_TIMEOUT,
        );
        assert!(matches!(got, Err(FlashlightError::Internal(_))));
        assert!(closed.get());
        assert!(try_acquire(&acq, Err(-1)).0);
    }

    #[test]
    fn unreadable_status_at_the_notification_keeps_waiting() {
        let acq = Acquirer::new();
        let op = FakeOp::default();
        // 通知は来たが `Status()` が読めない（代役では `Started` のまま）。
        let got = acq.acquire(
            || Ok(op.clone()),
            |_, g| {
                acq.on_completed(g);
                Ok(())
            },
            SHORT,
        );
        assert!(matches!(got, Err(FlashlightError::Internal(_))));
        // 手放さずに期限切れから取消中へ移り、終わりを見た次の要求で回収する。
        assert_eq!(op.cancels.get(), 1);
        assert!(!try_acquire(&acq, Err(-1)).0);
        let (late, closed) = lamp(true);
        op.finish(Ok(late));
        assert!(try_acquire(&acq, Err(-1)).0);
        assert!(closed.get());
    }

    #[test]
    fn default_failure_maps_null_to_unsupported_and_others_to_internal() {
        assert!(matches!(default_failure(0), FlashlightError::Unsupported));
        for code in [-1, 0x8007_0005_u32 as i32, 0x8000_4005_u32 as i32] {
            assert!(matches!(
                default_failure(code),
                FlashlightError::Internal(_)
            ));
        }
    }
}

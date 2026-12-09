//! Windows の測位。`Windows.Devices.Geolocation.Geolocator` をプロセス内で呼ぶ。
//!
//! - 許可: [`WinrtLocation::start`] の呼び出し元（UI スレッド）で `RequestAccessAsync` を始める。
//!   同意を聞く画面は、アプリが前面にあり UI スレッドから呼んだときにだけ出る（OS の要件）
//! - 測位: 専用スレッドが許可の結果を待ち、期限 [`crate::LOCATION_TIMEOUT`] の測位を [`RETRY_INTERVAL`] ごとに繰り返す
//! - 停止: [`Gate`] を閉じて保留中の操作を取り消す。閉じた後は共有状態へ書かない。スレッドの終わりは待たない
//!   （取り消しが効かなくても UI スレッドを止めないため。残ったスレッドは操作の期限で抜ける）
//!
//! 守らない範囲: 位置情報サービスが無効の間に拒否が返ったときは、有効に戻るのを待って専用スレッドから聞き直す。
//! UI スレッドではないので同意の画面は出ず、未回答なら拒否になる（再試行で聞き直す）。
//! `unsafe` は使わない。座標と HRESULT はログに出さない。

#[cfg(any(target_os = "windows", test))]
use std::sync::{Condvar, Mutex, MutexGuard};
#[cfg(any(target_os = "windows", test))]
use std::time::Duration;

#[cfg(any(target_os = "windows", test))]
use crate::contract::{Fix, LocationFailure, SharedLocation};

/// 測位の間隔と、サービスの無効が直ったかを見直す間隔。
#[cfg(target_os = "windows")]
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(any(target_os = "windows", test))]
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// 止めた後に共有状態へ書かせない門。判定と書き込みを同じロックの内側で行う（ロックの順は門 → `SharedLocation`）。
#[cfg(any(target_os = "windows", test))]
struct Gate {
    stopped: Mutex<bool>,
    wake: Condvar,
    shared: SharedLocation,
}

#[cfg(any(target_os = "windows", test))]
impl Gate {
    fn new(shared: SharedLocation) -> Self {
        Self {
            stopped: Mutex::new(false),
            wake: Condvar::new(),
            shared,
        }
    }

    /// 止まっていなければ書いて `true`。止まっていれば書かずに `false`。
    fn push(&self, result: Result<Fix, LocationFailure>) -> bool {
        let stopped = lock(&self.stopped);
        if *stopped {
            return false;
        }
        match result {
            Ok(fix) => self.shared.push_fix(fix),
            Err(failure) => self.shared.push_failure(failure),
        }
        true
    }

    /// `interval` だけ待つ。止められたらすぐ `false` を返す。
    fn wait(&self, interval: Duration) -> bool {
        let stopped = lock(&self.stopped);
        let (stopped, _) = self
            .wake
            .wait_timeout_while(stopped, interval, |s| !*s)
            .unwrap_or_else(|p| p.into_inner());
        !*stopped
    }

    fn stop(&self) {
        *lock(&self.stopped) = true;
        self.wake.notify_all();
    }
}

/// 測位スレッドの本体（OS に依らない。試験は fake を渡す）。
/// - `access`: 許可を待つ。`Some(true)` は許可、`Some(false)` は拒否、`None` は取り消し・OS の失敗
/// - `disabled`: 位置情報サービスが OS の設定で無効か
/// - `position`: 1 回測る（期限つき）
///
/// 拒否と失敗では測位せずに終わる。許可の後は止められるまで測位を続ける。
#[cfg(any(target_os = "windows", test))]
fn run(
    gate: &Gate,
    interval: Duration,
    mut access: impl FnMut() -> Option<bool>,
    disabled: impl Fn() -> bool,
    position: impl Fn() -> Result<Fix, LocationFailure>,
) {
    loop {
        match access() {
            Some(true) => break,
            None => {
                gate.push(Err(LocationFailure::Failed));
                return;
            }
            Some(false) if !disabled() => {
                gate.push(Err(LocationFailure::PermissionDenied));
                return;
            }
            // サービスが無効だと許可も拒否で返る。有効に戻るのを待って聞き直す。
            Some(false) => {
                if !gate.push(Err(LocationFailure::ServiceDisabled)) {
                    return;
                }
                while disabled() {
                    if !gate.wait(interval) {
                        return;
                    }
                }
            }
        }
    }
    loop {
        let result = if disabled() {
            Err(LocationFailure::ServiceDisabled)
        } else {
            position()
        };
        if !gate.push(result) || !gate.wait(interval) {
            return;
        }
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

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use windows::Devices::Geolocation::{
        GeolocationAccessStatus, Geolocator, Geoposition, PositionStatus,
    };
    use windows::Foundation::TimeSpan;
    use windows_future::IAsyncOperation;

    use super::{Gate, RETRY_INTERVAL, lock, position_failure, run};
    use crate::contract::{Fix, LocationFailure, SharedLocation};
    use crate::error::LocationError;

    /// 測位の書き手（`driver.rs` の `WINDOWS_DRIVER` が持つ）。落とすと止まる。
    pub(crate) struct WinrtLocation {
        gate: Arc<Gate>,
        access: IAsyncOperation<GeolocationAccessStatus>,
        current: Arc<Mutex<Option<IAsyncOperation<Geoposition>>>>,
    }

    impl WinrtLocation {
        /// 許可の要求を始め、測位のスレッドを起こす。UI スレッドから呼ぶ（同意の画面はそのときだけ出る）。
        /// - エラー: `RequestAccessAsync` を始められない（この環境に位置情報の API が無い）は `Unsupported`、
        ///   スレッドを作れないは `Internal`
        pub(crate) fn start(shared: SharedLocation) -> Result<Self, LocationError> {
            let access =
                Geolocator::RequestAccessAsync().map_err(|_| LocationError::Unsupported)?;
            let gate = Arc::new(Gate::new(shared));
            let current = Arc::new(Mutex::new(None));
            let (thread_gate, first, thread_current) =
                (Arc::clone(&gate), access.clone(), Arc::clone(&current));
            let spawned = std::thread::Builder::new()
                .name("fandhe-location".to_string())
                .spawn(move || measure_loop(&thread_gate, first, &thread_current));
            if spawned.is_err() {
                let _ = access.Cancel();
                return Err(LocationError::Internal("location spawn"));
            }
            Ok(Self {
                gate,
                access,
                current,
            })
        }

        /// 測位を止める。以後は共有状態へ書かない。スレッドの終わりは待たない（モジュール doc）。
        pub(crate) fn stop(&self) {
            self.gate.stop();
            let _ = self.access.Cancel();
            if let Some(op) = lock(&self.current).take() {
                let _ = op.Cancel();
            }
        }
    }

    impl Drop for WinrtLocation {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn measure_loop(
        gate: &Gate,
        first: IAsyncOperation<GeolocationAccessStatus>,
        current: &Mutex<Option<IAsyncOperation<Geoposition>>>,
    ) {
        let Ok(locator) = Geolocator::new() else {
            gate.push(Err(LocationFailure::Failed));
            return;
        };
        let disabled =
            || matches!(locator.LocationStatus(), Ok(s) if s == PositionStatus::Disabled);
        let mut first = Some(first);
        run(
            gate,
            RETRY_INTERVAL,
            || {
                // 2 回目以降（サービスの無効が直った後）はこのスレッドから聞き直す。
                let op = first.take().map_or_else(Geolocator::RequestAccessAsync, Ok);
                op.and_then(|op| op.get())
                    .ok()
                    .map(|s| s == GeolocationAccessStatus::Allowed)
            },
            disabled,
            || measure(&locator, current, disabled),
        )
    }

    fn measure(
        locator: &Geolocator,
        current: &Mutex<Option<IAsyncOperation<Geoposition>>>,
        disabled: impl Fn() -> bool,
    ) -> Result<Fix, LocationFailure> {
        let started = Instant::now();
        let timeout = crate::LOCATION_TIMEOUT;
        let fix = locator
            .GetGeopositionAsyncWithAgeAndTimeout(TimeSpan::default(), TimeSpan::from(timeout))
            .and_then(|op| {
                // ponytail: stop() がここより前に current を見ると、この操作は取り消されず期限まで走る（門が書き込みを止める）。
                *lock(current) = Some(op.clone());
                let result = op.get();
                lock(current).take();
                result
            })
            .and_then(|p| p.Coordinate())
            .and_then(|c| {
                let at = c.Point()?.Position()?;
                Ok(Fix {
                    latitude_deg: at.Latitude,
                    longitude_deg: at.Longitude,
                    accuracy_m: c.Accuracy()?,
                })
            });
        fix.map_err(|_| position_failure(disabled(), started.elapsed(), timeout))
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::WinrtLocation;

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::contract::Location;
    use crate::error::LocationError;

    fn fix(lat: f64) -> Fix {
        Fix {
            latitude_deg: lat,
            longitude_deg: 139.0,
            accuracy_m: 10.0,
        }
    }

    fn gate() -> Gate {
        Gate::new(SharedLocation::new())
    }

    #[test]
    fn denied_pushes_permission_denied_without_measuring() {
        let g = gate();
        let measured = Cell::new(false);
        run(
            &g,
            Duration::ZERO,
            || Some(false),
            || false,
            || {
                measured.set(true);
                Ok(fix(1.0))
            },
        );
        assert!(matches!(
            g.shared.last_fix(),
            Err(LocationError::PermissionDenied)
        ));
        assert!(!measured.get());
    }

    #[test]
    fn access_failure_pushes_failed() {
        let g = gate();
        run(&g, Duration::ZERO, || None, || false, || Ok(fix(1.0)));
        assert!(matches!(
            g.shared.last_fix(),
            Err(LocationError::Internal(_))
        ));
    }

    #[test]
    fn allowed_measures_until_stopped() {
        let g = gate();
        let count = Cell::new(0);
        run(
            &g,
            Duration::ZERO,
            || Some(true),
            || false,
            || {
                count.set(count.get() + 1);
                if count.get() == 2 {
                    g.stop();
                }
                Ok(fix(f64::from(count.get())))
            },
        );
        // 止めた後の 2 回目は書かない。
        assert_eq!(g.shared.last_fix(), Ok(Some(fix(1.0))));
    }

    #[test]
    fn disabled_at_start_waits_then_asks_again() {
        let g = gate();
        let asks = Cell::new(0);
        // 1 回目の拒否はサービスが無効なため。2 回目の見直しで有効に戻る。
        let checks = Cell::new(0);
        let measured = Cell::new(0);
        run(
            &g,
            Duration::ZERO,
            || {
                asks.set(asks.get() + 1);
                Some(asks.get() > 1)
            },
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 2
            },
            || {
                measured.set(measured.get() + 1);
                if measured.get() == 2 {
                    g.stop();
                }
                Ok(fix(2.0))
            },
        );
        assert_eq!(asks.get(), 2);
        assert_eq!(g.shared.last_fix(), Ok(Some(fix(2.0))));
    }

    #[test]
    fn disabled_while_measuring_pushes_service_disabled() {
        let g = gate();
        let checks = Cell::new(0);
        run(
            &g,
            Duration::ZERO,
            || Some(true),
            || {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    g.stop();
                }
                true
            },
            || Ok(fix(1.0)),
        );
        assert!(matches!(
            g.shared.last_fix(),
            Err(LocationError::Disabled(_))
        ));
    }

    #[test]
    fn stopped_gate_refuses_push_and_wait() {
        let g = gate();
        g.stop();
        assert!(!g.push(Ok(fix(1.0))));
        assert!(!g.wait(Duration::from_secs(3600)), "止めた後は待たずに戻る");
        assert_eq!(g.shared.last_fix(), Ok(None));
    }

    #[test]
    fn stop_wakes_waiting_thread() {
        let g = std::sync::Arc::new(gate());
        let waiter = {
            let g = std::sync::Arc::clone(&g);
            std::thread::spawn(move || g.wait(Duration::from_secs(3600)))
        };
        g.stop();
        assert!(!waiter.join().unwrap_or(true));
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

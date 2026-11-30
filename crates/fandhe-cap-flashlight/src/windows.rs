//! Windows 向けライト（トーチ）実装（Issue #459、親 #106）。`driver` の dispatch
//! （Windows 経路）から呼ばれ、WinRT `Windows.Devices.Lights.Lamp` で点灯 / 消灯する
//! （契約は `crate::contract`）。最小化での消灯は `driver` 側が
//! 通常の `set_on(false)` 経路に載せる。
//!
//! # 流れ
//!
//! - `set_on(true)`（ワーカースレッド）: 未保持なら `Lamp::GetDefaultAsync()` の完了を
//!   `SetCompleted` + `recv_timeout`（[`ACQUIRE_TIMEOUT`]）で待つ（#501）。期限切れは `Cancel` して
//!   `Internal`（ドライバの走行中の印が外れ、次の要求を受け付ける）。null
//!   （`e.code().0 == 0`）は `Unsupported`、他は `Internal`。`SetIsEnabled(true)` に失敗したら
//!   `Close` して保持しない。成功したら `Lamp` を保持する。保持済みなら `SetIsEnabled(true)` を呼び、
//!   失敗したら（他のアプリに取られた等で失効）`Close` して手放し、取り直しを 1 回だけ行う（#500）
//! - `set_on(false)`: 未保持は `Ok`。`SetIsEnabled(false)` が成功したら `Close` して手放す。
//!   失敗したら保持したまま `Internal`（手放すと点いたまま「消灯」と見せる嘘になり、再試行もできない）
//! - `is_on`（UI スレッド。ブロックしない）: `Unsupported` 確定済みならそれを返す。保持中は
//!   `IsEnabled` の実値（失敗は `Internal`、前回値は返さない）。未保持は `Some(false)`
//!
//! ロックは取得の待ちをまたいで持たない（UI スレッドの `is_on` を止めないため）。HRESULT・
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
//! - 期限切れの後に `Cancel` が効かず完了した `Lamp` は受け手が無く、保持されないまま捨てられる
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

/// 完了ハンドラが送る取得の結果（失敗は HRESULT）を期限まで待つ。期限切れ・送り手の消失は
/// `Internal`。`imp` から呼ばれ、期限切れの後の `Cancel` は呼び出し側が行う。
#[cfg(any(target_os = "windows", test))]
fn await_default<T>(
    rx: &std::sync::mpsc::Receiver<Result<T, i32>>,
    timeout: std::time::Duration,
) -> Result<T, FlashlightError> {
    match rx.recv_timeout(timeout) {
        Ok(Ok(lamp)) => Ok(lamp),
        Ok(Err(code)) => Err(default_failure(code)),
        Err(_) => Err(FlashlightError::Internal("flashlight")),
    }
}

/// 点灯の流れが使う `Lamp` の操作。試験で代役に差し替えるための薄い trait。
#[cfg(any(target_os = "windows", test))]
trait LampOps {
    fn set_enabled(&self, on: bool) -> Result<(), ()>;
    fn close(&self);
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
                stale.close();
            }
        }
    }
    let lamp = acquire()?;
    if lamp.set_enabled(true).is_err() {
        lamp.close();
        return Err(FlashlightError::Internal("flashlight"));
    }
    if let Some(old) = lock().replace(lamp) {
        old.close();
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
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex, MutexGuard};

    use windows::Devices::Lights::Lamp;
    use windows_future::{AsyncOperationCompletedHandler, AsyncStatus};

    use super::{ACQUIRE_TIMEOUT, LampOps, await_default, default_failure, turn_on};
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
        fn close(&self) {
            let _ = self.Close();
        }
    }

    /// `GetDefaultAsync` を期限付きで待つ。期限切れ・失敗のときは操作を `Cancel` する
    /// （完了済みなら何もしない）。
    fn acquire_default() -> Result<Lamp, FlashlightError> {
        let op = Lamp::GetDefaultAsync().map_err(|e| default_failure(e.code().0))?;
        let (tx, rx) = mpsc::channel();
        op.SetCompleted(&AsyncOperationCompletedHandler::new(move |op, status| {
            let result = match op.ok() {
                Ok(op) if status == AsyncStatus::Completed => {
                    op.GetResults().map_err(|e| e.code().0)
                }
                // エラー・キャンセルは null（0）と区別して Internal へ寄せる。
                _ => Err(-1),
            };
            // 受信側が期限切れで落ちていても無視してよい。
            let _ = tx.send(result);
            Ok(())
        }))
        .map_err(|_| internal())?;
        let result = await_default(&rx, ACQUIRE_TIMEOUT);
        if result.is_err() {
            let _ = op.Cancel();
        }
        result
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
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Mutex;

    /// `Lamp` の代役。`ok` が偽なら点灯に失敗する（失効を模す）。
    struct FakeLamp {
        ok: bool,
        closed: Rc<Cell<bool>>,
    }

    impl LampOps for FakeLamp {
        fn set_enabled(&self, _on: bool) -> Result<(), ()> {
            if self.ok { Ok(()) } else { Err(()) }
        }
        fn close(&self) {
            self.closed.set(true);
        }
    }

    fn lamp(ok: bool) -> (FakeLamp, Rc<Cell<bool>>) {
        let closed = Rc::new(Cell::new(false));
        (
            FakeLamp {
                ok,
                closed: closed.clone(),
            },
            closed,
        )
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
    fn acquire_wait_that_never_completes_fails_at_the_deadline() {
        // 送り手を生かしたまま何も送らない（完了しない `GetDefaultAsync` を模す）。
        let (_tx, rx) = std::sync::mpsc::channel::<Result<(), i32>>();
        let result = await_default(&rx, std::time::Duration::from_millis(10));
        assert!(matches!(result, Err(FlashlightError::Internal(_))));
    }

    #[test]
    fn acquire_wait_maps_results() {
        let (tx, rx) = std::sync::mpsc::channel::<Result<u8, i32>>();
        tx.send(Ok(1)).unwrap();
        tx.send(Err(0)).unwrap();
        tx.send(Err(-1)).unwrap();
        let wait = || await_default(&rx, ACQUIRE_TIMEOUT);
        assert!(matches!(wait(), Ok(1)));
        assert!(matches!(wait(), Err(FlashlightError::Unsupported)));
        assert!(matches!(wait(), Err(FlashlightError::Internal(_))));
        drop(tx);
        assert!(matches!(wait(), Err(FlashlightError::Internal(_))));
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

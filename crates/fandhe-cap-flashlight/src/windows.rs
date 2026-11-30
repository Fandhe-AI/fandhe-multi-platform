//! Windows 向けライト（トーチ）実装（Issue #459、親 #106）。`driver` の dispatch
//! （Windows 経路）から呼ばれ、WinRT `Windows.Devices.Lights.Lamp` で点灯 / 消灯する
//! （契約は `crate::contract`）。最小化での消灯は `driver` 側が
//! 通常の `set_on(false)` 経路に載せる。
//!
//! # 流れ
//!
//! - `set_on(true)`（ワーカースレッド）: 未保持なら `Lamp::GetDefaultAsync().get()`。null
//!   （`e.code().0 == 0`）は `Unsupported`、他は `Internal`。`SetIsEnabled(true)` に失敗したら
//!   `Close` して保持しない。成功したら `Lamp` を保持する。保持済みなら `SetIsEnabled(true)` を呼び、
//!   失敗したら（他のアプリに取られた等で失効）`Close` して手放し、取り直しを 1 回だけ行う（#500）
//! - `set_on(false)`: 未保持は `Ok`。`SetIsEnabled(false)` が成功したら `Close` して手放す。
//!   失敗したら保持したまま `Internal`（手放すと点いたまま「消灯」と見せる嘘になり、再試行もできない）
//! - `is_on`（UI スレッド。ブロックしない）: `Unsupported` 確定済みならそれを返す。保持中は
//!   `IsEnabled` の実値（失敗は `Internal`、前回値は返さない）。未保持は `Some(false)`
//!
//! ロックは `.get()` をまたいで持たない（UI スレッドの `is_on` を止めないため）。HRESULT・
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
//!   と判明したら対応表の `done` を取り下げる。`.get()` に期限は設けない（haptics と同じ）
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

/// 点灯の流れが使う `Lamp` の操作。試験で代役に差し替えるための薄い trait。
#[cfg(any(target_os = "windows", test))]
trait LampOps {
    fn set_enabled(&self, on: bool) -> Result<(), ()>;
    fn close(&self);
}

/// `set_on(true)` の本体。保持済みの点灯に失敗したら失効とみなして手放し、`acquire` で
/// 1 回だけ取り直す。`acquire`（`.get()` で待つ）はロックを外して呼ぶ。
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
    use std::sync::{Arc, Mutex, MutexGuard};

    use windows::Devices::Lights::Lamp;

    use super::{LampOps, default_failure, turn_on};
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

    fn internal() -> FlashlightError {
        FlashlightError::Internal("flashlight")
    }

    impl Flashlight for WindowsFlashlight {
        fn set_on(&self, on: bool) -> Result<(), FlashlightError> {
            if on {
                turn_on(&self.lamp, || {
                    Lamp::GetDefaultAsync()
                        .and_then(|op| op.get())
                        .map_err(|e| {
                            let err = default_failure(e.code().0);
                            if matches!(err, FlashlightError::Unsupported) {
                                self.unsupported.store(true, Ordering::Relaxed);
                            }
                            err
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

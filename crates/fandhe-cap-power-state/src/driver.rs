//! Phase 11 の拡充ループ（親 #1128）型サンプル「電源状態」（Issue #1274）の effect ドライバ。
//! `crate::contract::PowerState` を 1 秒間隔で UI スレッドから同期 pull し、
//! `fandhe_core::screens::power_state_show`（端末依存ゼロ）へ結果を `CompletionSender` 経由で
//! 渡す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、`fandhe_runtime::EffectFn` 参照）。契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_power_state`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を
//! 持つモジュールだけを埋める（macOS: `macos`、Windows: `windows`、
//! iOS: `ios`（#1275）、Android: `android`（#1276））。それ以外は
//! `UnsupportedPowerState` 固定で、ダミーの成功実装へは倒さない。wasm32 は `web.rs` の実装を返し、DOM 出力の画面用に同名の wasm32 版 `power_state_show_effect`
//! （`fandhe_platform_web::Applier` を受け取り、マウントごとに 1 秒間隔で読む）を持つ。
//!
//! # 再描画の予約（契約表 4）
//!
//! - 間隔未満・結果が前回と同じ・読み取り成功・一時失敗: どれも次回読み取り時刻に再描画を予約する
//!   （入力が無いと egui が描画せず、pull が止まるため）
//! - 非対応（`Unsupported`）だけは予約しない。恒久的で回復しないため、失敗状態のまま再描画を
//!   回し続けない。一時失敗は 1Hz なので再描画嵐にならず、回復を待つために予約を続ける

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedPowerState;
use crate::contract::{Battery, Charging, PowerSnapshot, PowerState, Thermal};
use crate::error::PowerStateError;
use fandhe_core::screens::power_state_show::{
    BatteryView, ChargingView, PowerReadError, PowerReading, PowerStateShowState, ThermalView,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::power_state_show::{PowerView, finish_read, view};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// OS を読み直す間隔。
const READ_INTERVAL: Duration = Duration::from_secs(1);

/// 直近の読み取り時刻。wasm32 は DOM の画面がマウントごとに `setInterval` で読むため使わない。
/// ponytail: プロセス内 1 画面前提のグローバル。複数 Context が要るなら Context 単位へ移す。
#[cfg(not(target_arch = "wasm32"))]
static LAST_READ: Mutex<Option<Instant>> = Mutex::new(None);

/// 現在のプラットフォームに応じた `PowerState` 実装を返す（状態を持たないため呼び出しごとに構築）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える。
pub fn platform_power_state() -> Box<dyn PowerState> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Box::new(crate::web::WebPowerState)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        Box::new(UnsupportedPowerState)
    }
}

/// device の値を画面用の値へ写す。
fn to_reading(s: PowerSnapshot) -> PowerReading {
    let battery = match s.battery {
        Battery::Absent => BatteryView::Absent,
        Battery::Unknown => BatteryView::Unknown,
        Battery::Present { level, charging } => BatteryView::Present {
            level,
            charging: match charging {
                Charging::Charging => ChargingView::Charging,
                Charging::Discharging => ChargingView::Discharging,
                Charging::Full => ChargingView::Full,
                Charging::Unknown => ChargingView::Unknown,
            },
        },
    };
    let thermal = match s.thermal {
        Thermal::Nominal => ThermalView::Nominal,
        Thermal::Fair => ThermalView::Fair,
        Thermal::Serious => ThermalView::Serious,
        Thermal::Critical => ThermalView::Critical,
        Thermal::Unknown => ThermalView::Unknown,
    };
    PowerReading {
        battery,
        low_power_mode: s.low_power_mode,
        thermal,
    }
}

/// 読み取り結果を画面用の結果へ写す（native の `drive` と wasm32 の画面で共有する）。
fn to_result(r: Result<PowerSnapshot, PowerStateError>) -> Result<PowerReading, PowerReadError> {
    match r {
        Ok(snapshot) => Ok(to_reading(snapshot)),
        Err(PowerStateError::Unsupported) => Err(PowerReadError::Unavailable),
        // 画面へは機能名程度の Display のみ（OS の生コードは出さない、security.md A09）。
        Err(e) => Err(PowerReadError::Failed(e.to_string())),
    }
}

/// 1 回分の処理。戻り値は予約した再描画の遅延（テスト用。予約しなければ `None`）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &PowerStateShowState,
    sender: &CompletionSender<PowerStateShowState>,
    ps: &dyn PowerState,
    now: Instant,
    last: &mut Option<Instant>,
) -> Option<Duration> {
    // 非対応が確定済みなら間隔判定より先に止める（再描画・再読み取りを予約しない）。
    if matches!(view(state), PowerView::Unavailable) {
        return None;
    }
    if let Some(prev) = *last {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < READ_INTERVAL {
            let remaining = READ_INTERVAL - elapsed;
            sender.request_repaint_after(remaining);
            return Some(remaining);
        }
    }
    *last = Some(now);

    let result = to_result(ps.read());
    let unchanged = match (&result, view(state)) {
        (Ok(r), PowerView::Read(prev)) => r == prev,
        (Err(PowerReadError::Unavailable), PowerView::Unavailable) => true,
        (Err(PowerReadError::Failed(m)), PowerView::Failed(prev)) => m == prev,
        _ => false,
    };
    if !unchanged {
        // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
        let r = result.clone();
        let _ = sender.send(Box::new(move |s: &mut PowerStateShowState| {
            finish_read(s, r)
        }));
    }
    if matches!(result, Err(PowerReadError::Unavailable)) {
        return None;
    }
    sender.request_repaint_after(READ_INTERVAL);
    Some(READ_INTERVAL)
}

/// `registry.rs` の `effect` 区画から `power_state_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn power_state_show_effect(
    state: &PowerStateShowState,
    sender: &CompletionSender<PowerStateShowState>,
) {
    let mut last = LAST_READ
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    drive(
        state,
        sender,
        platform_power_state().as_ref(),
        Instant::now(),
        &mut last,
    );
}

#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use wasm_bindgen::prelude::*;

    use super::{READ_INTERVAL, to_result};
    use fandhe_core::screens::power_state_show::{
        PowerReadError, PowerReading, PowerStateShowState, finish_read,
    };
    use fandhe_platform_web::{Applier, is_live, on_mount_release};

    /// マウントごとの読み取り。失敗で止めた後も残し、再描画で effect が再起動しない（外すのは破棄時だけ）。
    struct Entry {
        interval: Option<i32>,
        last: Option<Result<PowerReading, PowerReadError>>,
        /// 発火中に drop しない（drop は `release_mount` だけ）。
        _ticker: Closure<dyn FnMut()>,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    fn clear(interval: Option<i32>) {
        if let (Some(h), Some(w)) = (interval, web_sys::window()) {
            w.clear_interval_with_handle(h);
        }
    }

    /// 1 回分。値が前回と同じなら反映しない。失敗（恒久）で止める。
    fn tick(mount_id: u64, applier: &Applier<PowerStateShowState>) {
        if !is_live(mount_id) {
            return;
        }
        let Some(read) = crate::web::poll() else {
            return;
        };
        let result = to_result(read);
        // ENTRIES の borrow は apply の前に落とす（apply → effect が再び借りるため）。
        let changed = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.get_mut(&mount_id)?;
            if result.is_err() {
                clear(e.interval.take());
            }
            (e.last.as_ref() != Some(&result)).then(|| {
                e.last = Some(result.clone());
            })
        });
        if changed.is_some() {
            applier.apply(move |s| finish_read(s, result));
        }
    }

    fn release_mount(mount_id: u64) {
        if let Some(e) = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id)) {
            clear(e.interval);
        }
    }

    pub(super) fn effect(applier: &Applier<PowerStateShowState>) {
        on_mount_release("power_state", release_mount);
        let mount_id = applier.mount_id();
        if ENTRIES.with(|m| m.borrow().contains_key(&mount_id)) {
            return;
        }
        let ticker = {
            let applier = applier.clone();
            Closure::<dyn FnMut()>::new(move || tick(mount_id, &applier))
        };
        let interval = web_sys::window().and_then(|w| {
            w.set_interval_with_callback_and_timeout_and_arguments_0(
                ticker.as_ref().unchecked_ref(),
                READ_INTERVAL.as_millis() as i32,
            )
            .ok()
        });
        let scheduled = interval.is_some();
        ENTRIES.with(|m| {
            m.borrow_mut().insert(
                mount_id,
                Entry {
                    interval,
                    last: None,
                    _ticker: ticker,
                },
            )
        });
        if scheduled {
            // 初回はすぐ読む（`getBattery()` をここで始める）。
            tick(mount_id, applier);
        } else {
            let failed = to_result(Err(crate::error::PowerStateError::Internal));
            applier.apply(move |s| finish_read(s, failed));
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。マウントごとに 1 度だけ起動し、
/// `setInterval(READ_INTERVAL)` で [`crate::web`] を読む（`getBattery()` はページに 1 回で、同期の入口と共有する）。
#[cfg(target_arch = "wasm32")]
pub fn power_state_show_effect(
    _state: &PowerStateShowState,
    applier: &fandhe_platform_web::Applier<PowerStateShowState>,
) {
    web_screen::effect(applier);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    struct Mock {
        count: AtomicUsize,
        f: Box<dyn Fn() -> Result<PowerSnapshot, PowerStateError> + Send + Sync>,
    }

    impl PowerState for Mock {
        fn read(&self) -> Result<PowerSnapshot, PowerStateError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            (self.f)()
        }
    }

    fn mock(
        f: impl Fn() -> Result<PowerSnapshot, PowerStateError> + Send + Sync + 'static,
    ) -> Mock {
        Mock {
            count: AtomicUsize::new(0),
            f: Box::new(f),
        }
    }

    fn snap() -> PowerSnapshot {
        PowerSnapshot {
            battery: Battery::Absent,
            low_power_mode: Some(false),
            thermal: Thermal::Nominal,
        }
    }

    fn channel() -> (
        CompletionSender<PowerStateShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<PowerStateShowState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn apply(
        rx: &std::sync::mpsc::Receiver<fandhe_runtime::Completion<PowerStateShowState>>,
    ) -> PowerStateShowState {
        let mut s = PowerStateShowState::default();
        (rx.recv().expect("完了が送られる"))(&mut s);
        s
    }

    #[test]
    fn first_read_sends_and_schedules() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(snap()));
        let mut last = None;
        let d = drive(
            &PowerStateShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        assert_eq!(d, Some(READ_INTERVAL));
        assert!(matches!(view(&apply(&rx)), PowerView::Read(_)));
    }

    #[test]
    fn within_interval_does_not_read_but_schedules_remaining() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(snap()));
        let t0 = Instant::now();
        let mut last = Some(t0);
        let d = drive(
            &PowerStateShowState::default(),
            &sender,
            &ps,
            t0 + Duration::from_millis(400),
            &mut last,
        );
        assert_eq!(d, Some(Duration::from_millis(600)));
        assert_eq!(ps.count.load(Ordering::SeqCst), 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn same_result_is_not_sent_but_repaint_is_scheduled() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(snap()));
        let mut state = PowerStateShowState::default();
        finish_read(&mut state, Ok(to_reading(snap())));
        let mut last = None;
        let d = drive(&state, &sender, &ps, Instant::now(), &mut last);
        assert_eq!(d, Some(READ_INTERVAL));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn unsupported_sends_unavailable_and_stops_repaint() {
        let (sender, rx) = channel();
        let ps = mock(|| Err(PowerStateError::Unsupported));
        let mut last = None;
        let d = drive(
            &PowerStateShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        assert_eq!(d, None);
        assert_eq!(view(&apply(&rx)), &PowerView::Unavailable);
    }

    #[test]
    fn unavailable_state_stops_before_interval_check() {
        let (sender, rx) = channel();
        let ps = mock(|| Ok(snap()));
        let mut state = PowerStateShowState::default();
        finish_read(&mut state, Err(PowerReadError::Unavailable));
        let t0 = Instant::now();
        let mut last = Some(t0);
        let d = drive(
            &state,
            &sender,
            &ps,
            t0 + Duration::from_millis(400),
            &mut last,
        );
        assert_eq!(d, None);
        assert_eq!(ps.count.load(Ordering::SeqCst), 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn internal_error_sends_failed_and_keeps_polling() {
        let (sender, rx) = channel();
        let ps = mock(|| Err(PowerStateError::Internal));
        let mut last = None;
        let d = drive(
            &PowerStateShowState::default(),
            &sender,
            &ps,
            Instant::now(),
            &mut last,
        );
        assert_eq!(d, Some(READ_INTERVAL));
        assert!(matches!(view(&apply(&rx)), PowerView::Failed(_)));
    }

    #[test]
    fn to_reading_maps_every_variant() {
        for (c, v) in [
            (Charging::Charging, ChargingView::Charging),
            (Charging::Discharging, ChargingView::Discharging),
            (Charging::Full, ChargingView::Full),
            (Charging::Unknown, ChargingView::Unknown),
        ] {
            let r = to_reading(PowerSnapshot {
                battery: Battery::Present {
                    level: Some(5),
                    charging: c,
                },
                low_power_mode: Some(true),
                thermal: Thermal::Unknown,
            });
            assert_eq!(
                r.battery,
                BatteryView::Present {
                    level: Some(5),
                    charging: v
                }
            );
            assert_eq!(r.low_power_mode, Some(true));
        }
        for (t, v) in [
            (Thermal::Nominal, ThermalView::Nominal),
            (Thermal::Fair, ThermalView::Fair),
            (Thermal::Serious, ThermalView::Serious),
            (Thermal::Critical, ThermalView::Critical),
            (Thermal::Unknown, ThermalView::Unknown),
        ] {
            let mut s = snap();
            s.thermal = t;
            assert_eq!(to_reading(s).thermal, v);
        }
        let mut s = snap();
        s.battery = Battery::Unknown;
        assert_eq!(to_reading(s).battery, BatteryView::Unknown);
    }
}

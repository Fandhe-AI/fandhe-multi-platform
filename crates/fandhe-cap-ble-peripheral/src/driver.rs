//! Phase 11（親 #164）型サンプル「BLE の周辺機器役」（Issue #778）の effect ドライバ。
//! `fandhe_core::screens::ble_peripheral`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::BlePeripheral` で OS へ公開・停止を依頼し、結果と事象を
//! `CompletionSender` 経由で返す（`screens/registry.rs` の `effect` 区画から呼ばれる契約）。
//! 契約と守る範囲は `crate::contract` のモジュール doc を参照。
//!
//! `start` は非ブロッキング、`stop_if` は専用キューへの短い同期呼び出しなので UI スレッドで
//! 同期に呼ぶ。待ち・期限・`request_repaint_after` は持たない（事象は OS の通知 →
//! `CompletionSender::send` が UI を起こす）。**macOS は `apple`、iOS は #779 で
//! `src/ios.rs` から `apple` へ委譲済み**。Windows は `windows`（Issue #1101）。
//! Android は `android`（Issue #1123、`BlePeripheralHelper` と JNI）。
//!
//! 画面が始めた公開の番号だけを [`ScreenNumber`] で覚え、停止の操作と画面の破棄では、その番号の公開だけを止める。
//!
//! 読み取りは「世代つきのまとめ送り」にする: 未適用件数を数え、0 → 1 になったときだけ完了を
//! 1 件送る。読み取りが大量に届いても完了キューが伸びない。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

#[cfg(any(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )),
    test
))]
use crate::contract::UnsupportedBlePeripheral;
use crate::contract::{
    BlePeripheral, EndReason, LOCAL_NAME, OnEvent, PeripheralEvent, SERVICE_UUID, StopOutcome,
};
use crate::error::BlePeripheralError;
use fandhe_core::screens::ble_peripheral::{
    BlePeripheralState, EndKind, OS_CHOSEN_NAME_LABEL, PeripheralAction, PeripheralFailure,
    ScreenEvent, StartResult, StopResult, apply_event, apply_reads, finish_start, finish_stop,
    mark_in_flight, take_action,
};

use fandhe_runtime::CompletionSender;

/// 開始の番号を振り、今の公開の番号と通知先を持つ受け口。どの OS でもコンパイルし Linux CI でもテストする。
/// 判定と取り出しだけをロックの内側で行い、`OnEvent` の呼び出しと破棄はロックの外で行う（契約表 2）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Default)]
pub(crate) struct SessionSlot {
    inner: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    /// 最後に振った番号（0 は未使用で、OS 側では「誰のでも」「動いていない」の意味に使う）。
    last: u64,
    current: Option<(u64, OnEvent)>,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl SessionSlot {
    /// 空の受け口。
    pub(crate) const fn new() -> Self {
        Self {
            inner: Mutex::new(Slot {
                last: 0,
                current: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 番号を振り、`enqueue` で開始を直列キューへ積み、通知先を差し替える。1 つのロックの中で行うので、
    /// 並行の開始でも番号の順に積まれる。積めなければ前の通知先を残す。`enqueue` は OS を待たない。
    pub(crate) fn start<E>(
        &self,
        on_event: OnEvent,
        enqueue: impl FnOnce(u64) -> Result<(), E>,
    ) -> Result<u64, E> {
        let mut slot = self.lock();
        slot.last += 1;
        let number = slot.last;
        enqueue(number)?;
        let old = slot.current.replace((number, on_event));
        drop(slot);
        drop(old);
        Ok(number)
    }

    /// ロックを持たずに `run` で止め、止まった番号（`only`、無ければ今の番号）の通知先を外す。
    /// 失敗したら、まだ動いているかもしれないので通知先を残す。`run` へは OS 側の番号を渡す
    /// （0 は誰のでも。受け取った 0 は振っていない番号なので、どの公開とも一致しない値に替える）。
    pub(crate) fn stop<E>(
        &self,
        only: Option<u64>,
        run: impl FnOnce(u64) -> Result<StopOutcome, E>,
    ) -> Result<StopOutcome, E> {
        let ended = only.or_else(|| self.lock().current.as_ref().map(|(n, _)| *n));
        let outcome = run(only.map_or(0, |n| if n == 0 { u64::MAX } else { n }))?;
        let old = self.lock().current.take_if(|(n, _)| Some(*n) == ended);
        drop(old);
        Ok(outcome)
    }

    /// 通知先を捨てる（Android の再生成）。
    pub(crate) fn clear(&self) {
        let old = self.lock().current.take();
        drop(old);
    }

    /// 番号が一致するときだけ通知先へ渡す。`Ended` なら受け口を空にし、以後を捨てる。
    pub(crate) fn deliver(&self, number: u64, event: PeripheralEvent) {
        let target = {
            let mut slot = self.lock();
            match &slot.current {
                Some((current, _)) if *current != number => None,
                _ if matches!(event, PeripheralEvent::Ended(_)) => slot.current.take(),
                current => current.clone(),
            }
        };
        if let Some((_, on_event)) = target {
            on_event(event);
        }
    }
}

/// 画面に出す広告名。Windows・Android はローカル名を指定できず OS が端末名を載せるため、事実と違う
/// 名前を出さずに「OS が決める」旨の文言にする。
fn advertised_name() -> &'static str {
    if cfg!(any(target_os = "windows", target_os = "android")) {
        OS_CHOSEN_NAME_LABEL
    } else {
        LOCAL_NAME
    }
}

fn to_end_kind(reason: EndReason) -> EndKind {
    match reason {
        EndReason::BluetoothOff => EndKind::BluetoothOff,
        EndReason::PermissionDenied => EndKind::PermissionDenied,
        EndReason::Unsupported => EndKind::Unsupported,
        EndReason::Failed => EndKind::Failed,
        EndReason::Interrupted => EndKind::Interrupted,
    }
}

/// 依頼結果を画面用へ写像する。内部構造・OS のコードは出さない（security.md A09）。
fn to_start_result(
    result: Result<u64, BlePeripheralError>,
) -> Result<StartResult, PeripheralFailure> {
    match result {
        Ok(_) => Ok(StartResult::Accepted),
        Err(BlePeripheralError::Unsupported) => Ok(StartResult::Unsupported),
        Err(_) => Err(PeripheralFailure),
    }
}

/// 停止結果を画面用へ写像する。解放を確かめていない `Requested` は成功にしない。
fn to_stop_result(
    result: Result<StopOutcome, BlePeripheralError>,
) -> Result<StopResult, PeripheralFailure> {
    match result {
        Ok(StopOutcome::Stopped) => Ok(StopResult::Stopped),
        Ok(StopOutcome::NotRunning) => Ok(StopResult::NotRunning),
        Ok(StopOutcome::Requested) | Err(_) => Err(PeripheralFailure),
    }
}

/// 世代（session）つきの `OnEvent` を作る。読み取りはまとめ送りにする。
fn make_on_event(sender: CompletionSender<BlePeripheralState>, session: u64) -> OnEvent {
    let pending = Arc::new(AtomicU64::new(0));
    Arc::new(move |event| match event {
        PeripheralEvent::Read => {
            // 0 → 1 のときだけ完了を送る。適用側が swap(0) で取り切るので、その後の読み取りは再び送られる。
            if pending.fetch_add(1, Ordering::SeqCst) == 0 {
                let pending = Arc::clone(&pending);
                let _ = sender.send(Box::new(move |s: &mut BlePeripheralState| {
                    let n = pending.swap(0, Ordering::SeqCst);
                    apply_reads(s, session, n);
                }));
            }
        }
        PeripheralEvent::Advertising => {
            let _ = sender.send(Box::new(move |s: &mut BlePeripheralState| {
                apply_event(
                    s,
                    session,
                    ScreenEvent::Advertising {
                        local_name: advertised_name().to_string(),
                        service_uuid: SERVICE_UUID.to_string(),
                    },
                );
            }));
        }
        PeripheralEvent::Ended(reason) => {
            let kind = to_end_kind(reason);
            let _ = sender.send(Box::new(move |s: &mut BlePeripheralState| {
                apply_event(s, session, ScreenEvent::Ended(kind));
            }));
        }
    })
}

/// 画面が始めた公開の番号。停止が「止めた」か「動いていなかった」を返すまで忘れない。
struct ScreenNumber(Mutex<Option<u64>>);

static SCREEN: ScreenNumber = ScreenNumber(Mutex::new(None));

impl ScreenNumber {
    fn lock(&self) -> MutexGuard<'_, Option<u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 公開を始める。失敗したら前の番号を残す。
    fn start(&self, imp: &dyn BlePeripheral, on_event: OnEvent) -> Result<u64, BlePeripheralError> {
        let number = imp.start(on_event)?;
        let mut current = self.lock();
        // 番号は増え続けるので、並行の開始で後から届いた古い番号では上書きしない。
        *current = (*current).max(Some(number));
        Ok(number)
    }

    /// 画面が始めた公開だけを止める。ロックを持たずに結果を待つ。
    fn stop(&self, imp: &dyn BlePeripheral) -> Result<StopOutcome, BlePeripheralError> {
        let number = *self.lock();
        let Some(number) = number else {
            return Ok(StopOutcome::NotRunning);
        };
        let outcome = imp.stop_if(number)?;
        if outcome != StopOutcome::Requested {
            self.lock().take_if(|n| *n == number);
        }
        Ok(outcome)
    }
}

/// 要求を観測して処理し、結果を画面へ返す。
fn drive(
    state: &BlePeripheralState,
    sender: &CompletionSender<BlePeripheralState>,
    imp: &dyn BlePeripheral,
    screen: &ScreenNumber,
) {
    let Some(view) = take_action(state) else {
        return;
    };
    let generation = view.generation;
    // 受信側（ProxyApp）がドロップ済みの送信失敗は無視してよい。
    let _ = sender.send(Box::new(mark_in_flight));
    match view.action {
        PeripheralAction::Start => {
            let on_event = make_on_event(sender.clone(), generation);
            let result = to_start_result(screen.start(imp, on_event));
            let _ = sender.send(Box::new(move |s: &mut BlePeripheralState| {
                finish_start(s, generation, result);
            }));
        }
        PeripheralAction::Stop => {
            let result = to_stop_result(screen.stop(imp));
            let _ = sender.send(Box::new(move |s: &mut BlePeripheralState| {
                finish_stop(s, generation, result);
            }));
        }
    }
}

/// OS 別の [`BlePeripheral`] 実装（プロセスに 1 つ。画面の effect・`shutdown` と同じ実体）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える。
pub fn platform_ble_peripheral() -> Arc<dyn BlePeripheral> {
    register_teardown();
    Arc::clone(shared())
}

/// プロセスに 1 つの実装（`shutdown` が公開と同じ実体に届くようにする）。
fn shared() -> &'static Arc<dyn BlePeripheral> {
    static IMPL: OnceLock<Arc<dyn BlePeripheral>> = OnceLock::new();
    IMPL.get_or_init(|| {
        #[cfg(target_os = "macos")]
        return crate::apple::implementation();
        #[cfg(target_os = "ios")]
        return crate::ios::implementation();
        #[cfg(target_os = "windows")]
        return crate::windows::implementation();
        #[cfg(target_os = "android")]
        return crate::android::implementation();
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_os = "android"
        )))]
        return Arc::new(UnsupportedBlePeripheral);
    })
}

/// `registry.rs` から `ble_peripheral` 画面用に配線される effect ドライバ。
pub fn ble_peripheral_effect(
    state: &BlePeripheralState,
    sender: &CompletionSender<BlePeripheralState>,
) {
    register_teardown();
    if take_action(state).is_none() {
        return;
    }
    drive(state, sender, shared().as_ref(), &SCREEN);
}

/// アプリ終了時に公開を止めて資源を解放する（終了処理の登録表（`fandhe_runtime::teardown`）から呼ばれる）。
/// 終了経路なので結果は見ない。
pub fn shutdown() {
    let _ = shared().stop();
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）で、画面が始めた公開だけを止める。
/// 失敗したら番号が残り、次の停止か開始で回収し直す。
fn release_screen() {
    let _ = SCREEN.stop(shared().as_ref());
}

/// 終了処理・画面の破棄・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("ble-peripheral")
        .on_exit(crate::shutdown)
        .on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }
    use fandhe_core::screens::ble_peripheral as screen;
    use screen::PeripheralPhase;

    /// 番号を振り、今の公開の番号と `OnEvent` を持つ偽実装。`stop_result` があれば、止めずにそれを返す。
    #[derive(Default)]
    struct Fake {
        slot: SessionSlot,
        running: Mutex<u64>,
        stop_calls: Mutex<u32>,
        start_error: Option<BlePeripheralError>,
        stop_result: Mutex<Option<Result<StopOutcome, BlePeripheralError>>>,
    }

    impl Fake {
        fn running(&self) -> u64 {
            *self.running.lock().unwrap()
        }
        fn stop_any(&self, only: Option<u64>) -> Result<StopOutcome, BlePeripheralError> {
            *self.stop_calls.lock().unwrap() += 1;
            self.slot.stop(only, |number| {
                if let Some(result) = *self.stop_result.lock().unwrap() {
                    return result;
                }
                let mut running = self.running.lock().unwrap();
                if *running == 0 || (number != 0 && number != *running) {
                    return Ok(StopOutcome::NotRunning);
                }
                *running = 0;
                Ok(StopOutcome::Stopped)
            })
        }
    }

    impl BlePeripheral for Fake {
        fn start(&self, on_event: OnEvent) -> Result<u64, BlePeripheralError> {
            self.slot.start(on_event, |number| {
                self.start_error.map_or(Ok(()), Err)?;
                *self.running.lock().unwrap() = number;
                Ok(())
            })
        }
        fn stop_if(&self, number: u64) -> Result<StopOutcome, BlePeripheralError> {
            self.stop_any(Some(number))
        }
        fn stop(&self) -> Result<StopOutcome, BlePeripheralError> {
            self.stop_any(None)
        }
    }

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<BlePeripheralState>>;

    fn channel() -> (CompletionSender<BlePeripheralState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn drain(s: &mut BlePeripheralState, rx: &Rx) {
        while let Ok(apply) = rx.try_recv() {
            apply(s);
        }
    }

    /// 1 回ドライバを回し、届いた完了をすべて適用する。
    fn step(
        s: &mut BlePeripheralState,
        sender: &CompletionSender<BlePeripheralState>,
        rx: &Rx,
        imp: &dyn BlePeripheral,
        screen_number: &ScreenNumber,
    ) {
        drive(s, sender, imp, screen_number);
        drain(s, rx);
    }

    fn emit(f: &Fake, event: PeripheralEvent) {
        f.slot.deliver(f.running(), event);
    }

    #[test]
    fn start_dispatches_once_then_waits() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert_eq!(s.phase, PeripheralPhase::Waiting);
        // 完了後に回しても二重に渡さない。
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert_eq!(f.running(), 1);
    }

    #[test]
    fn events_reach_the_screen() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        emit(&f, PeripheralEvent::Advertising);
        drain(&mut s, &rx);
        assert_eq!(s.phase, PeripheralPhase::Advertising);
        assert_eq!(s.local_name, advertised_name());
        emit(&f, PeripheralEvent::Ended(EndReason::PermissionDenied));
        drain(&mut s, &rx);
        assert_eq!(s.phase, PeripheralPhase::Idle);
        assert_eq!(s.error, screen::PERMISSION_DENIED_ERROR);
        // 未解放の資源が残りうるので、終了の通知では番号を忘れない。
        assert_eq!(*screen_number.lock(), Some(1));
    }

    #[test]
    fn event_emitted_during_start_is_applied_after_accept() {
        struct EarlyEnd;
        impl BlePeripheral for EarlyEnd {
            fn start(&self, on_event: OnEvent) -> Result<u64, BlePeripheralError> {
                on_event(PeripheralEvent::Ended(EndReason::BluetoothOff));
                Ok(1)
            }
            fn stop_if(&self, _: u64) -> Result<StopOutcome, BlePeripheralError> {
                Ok(StopOutcome::NotRunning)
            }
            fn stop(&self) -> Result<StopOutcome, BlePeripheralError> {
                Ok(StopOutcome::NotRunning)
            }
        }
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &EarlyEnd, &screen_number);
        assert_eq!(s.phase, PeripheralPhase::Idle);
        assert_eq!(s.error, screen::BLUETOOTH_OFF_ERROR);
    }

    #[test]
    fn advertising_then_reads_during_start_are_counted_after_accept() {
        struct EarlyReads;
        impl BlePeripheral for EarlyReads {
            fn start(&self, on_event: OnEvent) -> Result<u64, BlePeripheralError> {
                on_event(PeripheralEvent::Advertising);
                for _ in 0..3 {
                    on_event(PeripheralEvent::Read);
                }
                Ok(1)
            }
            fn stop_if(&self, _: u64) -> Result<StopOutcome, BlePeripheralError> {
                Ok(StopOutcome::NotRunning)
            }
            fn stop(&self) -> Result<StopOutcome, BlePeripheralError> {
                Ok(StopOutcome::NotRunning)
            }
        }
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &EarlyReads, &screen_number);
        assert_eq!(s.phase, PeripheralPhase::Advertising);
        assert_eq!(s.reads, 3);
    }

    #[test]
    fn reads_are_batched_into_one_completion() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        emit(&f, PeripheralEvent::Advertising);
        drain(&mut s, &rx);
        for _ in 0..5 {
            emit(&f, PeripheralEvent::Read);
        }
        let mut completions = Vec::new();
        while let Ok(apply) = rx.try_recv() {
            completions.push(apply);
        }
        assert_eq!(completions.len(), 1);
        for apply in completions {
            apply(&mut s);
        }
        assert_eq!(s.reads, 5);
        // 取り切った後の読み取りは再び 1 件送られる。
        emit(&f, PeripheralEvent::Read);
        drain(&mut s, &rx);
        assert_eq!(s.reads, 6);
    }

    #[test]
    fn stale_session_events_are_dropped() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        let old = f.slot.lock().current.clone().unwrap().1;
        screen::request_stop(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        // 古い公開の通知先から届いた事象は新しい公開に反映されない。
        old(PeripheralEvent::Advertising);
        drain(&mut s, &rx);
        assert_eq!(s.phase, PeripheralPhase::Waiting);
        emit(&f, PeripheralEvent::Advertising);
        drain(&mut s, &rx);
        assert_eq!(s.phase, PeripheralPhase::Advertising);
    }

    #[test]
    fn stop_calls_stop_once_and_reports_stopped() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        screen::request_stop(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert_eq!(*f.stop_calls.lock().unwrap(), 1);
        assert_eq!(s.phase, PeripheralPhase::Idle);
        assert_eq!(s.notice, screen::STOPPED_NOTICE);
    }

    #[test]
    fn unsupported_and_failure_never_advertise() {
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let f = Fake {
            start_error: Some(BlePeripheralError::Unsupported),
            ..Fake::default()
        };
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert_eq!(s.phase, PeripheralPhase::Idle);
        assert_eq!(s.notice, screen::UNSUPPORTED_NOTICE);

        let f = Fake {
            start_error: Some(BlePeripheralError::Internal("ble_peripheral start")),
            ..Fake::default()
        };
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert_eq!(s.phase, PeripheralPhase::Idle);
        assert_eq!(s.error, screen::START_FAILED_ERROR);
    }

    #[test]
    fn unsupported_implementation_reports_unsupported() {
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(
            &mut s,
            &sender,
            &rx,
            &UnsupportedBlePeripheral,
            &screen_number,
        );
        assert_eq!(s.phase, PeripheralPhase::Idle);
        assert_eq!(s.notice, screen::UNSUPPORTED_NOTICE);
    }

    /// 届いた事象を `log` へ積む通知先。
    fn logging(log: &Arc<Mutex<Vec<PeripheralEvent>>>) -> OnEvent {
        let log = Arc::clone(log);
        Arc::new(move |e| log.lock().unwrap().push(e))
    }

    #[test]
    fn session_slot_drops_stale_stopped_and_after_end() {
        let slot = SessionSlot::new();
        let log = Arc::default();
        let first = slot.start(logging(&log), |_| Ok::<_, ()>(())).unwrap();
        slot.deliver(first + 1, PeripheralEvent::Advertising);
        assert!(log.lock().unwrap().is_empty());
        slot.deliver(first, PeripheralEvent::Advertising);
        slot.deliver(first, PeripheralEvent::Ended(EndReason::Failed));
        // Ended で空になり、以後は捨てる。
        slot.deliver(first, PeripheralEvent::Read);
        assert_eq!(log.lock().unwrap().len(), 2);

        // 積めなかった開始・失敗した停止・違う番号の停止は通知先を残し、成功した停止は外す。
        let second = slot.start(logging(&log), |_| Ok::<_, ()>(())).unwrap();
        assert_eq!(slot.start(Arc::new(|_| {}), |_| Err(())), Err(()));
        assert_eq!(slot.stop(None, |_| Err(())), Err(()));
        let _ = slot.stop(Some(first), |_| Ok::<_, ()>(StopOutcome::NotRunning));
        slot.deliver(second, PeripheralEvent::Read);
        assert_eq!(log.lock().unwrap().len(), 3);
        let _ = slot.stop(None, |_| Ok::<_, ()>(StopOutcome::Stopped));
        slot.deliver(second, PeripheralEvent::Read);
        assert_eq!(log.lock().unwrap().len(), 3);
    }

    /// 並行の開始でも番号の順に積まれ、最後の番号の通知先だけが残る。ずれると、新しい公開が古い公開に
    /// 置き換えられ、`stop_if` が止める相手を取り違える。
    #[test]
    fn concurrent_starts_are_queued_in_number_order() {
        let slot = SessionSlot::new();
        let queue = Mutex::new(Vec::new());
        let delivered = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|s| {
            for thread in 0..8 {
                let (slot, queue, delivered) = (&slot, &queue, &delivered);
                s.spawn(move || {
                    for i in 0..200 {
                        let id = (thread, i);
                        let seen = Arc::clone(delivered);
                        let on_event: OnEvent = Arc::new(move |_| seen.lock().unwrap().push(id));
                        let _ = slot.start(on_event, |number| {
                            std::thread::yield_now();
                            queue.lock().unwrap().push((number, id));
                            Ok::<_, ()>(())
                        });
                    }
                });
            }
        });
        let queue = queue.into_inner().unwrap();
        assert_eq!(queue.len(), 1600);
        assert!(queue.is_sorted_by(|a, b| a.0 < b.0));
        for (number, _) in &queue {
            slot.deliver(*number, PeripheralEvent::Read);
        }
        assert_eq!(*delivered.lock().unwrap(), [queue[1599].1]);
    }

    /// 画面の停止と破棄は、後から公開の入口が始めた公開を止めない（#1741）。
    #[test]
    fn screen_stops_only_its_own_advertising() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        let other = f.start(Arc::new(|_| {})).unwrap();
        assert!(matches!(
            screen_number.stop(&f),
            Ok(StopOutcome::NotRunning)
        ));
        assert_eq!(f.running(), other);
        // 振っていない番号 0 は「誰のでも」にならない。
        assert!(matches!(f.stop_if(0), Ok(StopOutcome::NotRunning)));
        assert_eq!(f.running(), other);

        // 画面が始めた公開は止まる。
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert!(matches!(screen_number.stop(&f), Ok(StopOutcome::Stopped)));
        assert_eq!(f.running(), 0);
    }

    /// 停止の失敗・依頼だけの停止では番号を忘れず、画面から停止をやり直せる。
    #[test]
    fn failed_stop_can_be_retried() {
        let f = Fake::default();
        let (sender, rx) = channel();
        let screen_number = ScreenNumber(Mutex::new(None));
        let mut s = BlePeripheralState::default();
        screen::request_start(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        for result in [
            Err(BlePeripheralError::Internal("ble_peripheral stop")),
            Ok(StopOutcome::Requested),
        ] {
            *f.stop_result.lock().unwrap() = Some(result);
            screen::request_stop(&mut s);
            step(&mut s, &sender, &rx, &f, &screen_number);
            assert_eq!(s.phase, PeripheralPhase::StopFailed);
            assert_eq!(*screen_number.lock(), Some(1));
        }
        *f.stop_result.lock().unwrap() = None;
        screen::request_stop(&mut s);
        step(&mut s, &sender, &rx, &f, &screen_number);
        assert_eq!(s.notice, screen::STOPPED_NOTICE);
        assert_eq!(f.running(), 0);
    }

    /// 画面の破棄の登録が、画面の番号まで届く。
    #[test]
    fn screen_drop_releases_the_screen_number() {
        register_teardown();
        *SCREEN.lock() = Some(u64::MAX);
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(*SCREEN.lock(), None);
    }

    #[test]
    fn advertised_name_is_os_chosen_on_windows_and_android() {
        if cfg!(any(target_os = "windows", target_os = "android")) {
            assert_eq!(advertised_name(), OS_CHOSEN_NAME_LABEL);
        } else {
            assert_eq!(advertised_name(), LOCAL_NAME);
        }
    }

    #[test]
    fn shutdown_reaches_shared_impl_without_panic() {
        // 共有実装に届くこと自体（パニックしない）だけを確かめる。実際の停止は #776 の目視で扱う。
        shutdown();
    }
}

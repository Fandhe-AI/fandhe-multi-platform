//! Phase 11 の拡充ループ（親 #87）型サンプル「通話 UI 統合」（Issue #276）の effect ドライバ。
//! `fandhe_core::screens::call_ui_show`（端末依存ゼロ）の要求を `take_command` で観測し、
//! `crate::contract::CallUi` で疑似着信を出し / 取り消し、届いた通知を `CompletionSender` 経由で
//! 注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約、`app::EffectFn` 参照）。
//! 契約の SSOT は `fandhe_device::call_ui`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_call_ui`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（iOS: `ios`（#277）、Android: `android`（#278。再生成時は
//! `reset_pending_tracking` を登録表（`fandhe_runtime::teardown`）が呼ぶ））。それ以外は `UnsupportedCallUi` 固定で、
//! ダミーの成功実装へは倒さない。
//!
//! # 並行性と期限
//!
//! `call_id` は本ドライバがプロセス全体で単調増加に発番する（画面の世代は Activity 再生成で 0 に戻る
//! ため id に使わない）。call_id の照合と段階の更新は 1 つの `Mutex` の内側で行い、sink（OS スレッドから
//! 呼ばれる）も同じロックを取る。`report_incoming` / `end` は**ロックを外して**呼ぶ（実装が同期で
//! sink を呼んでもデッドロックしない）。通知は sink → `CompletionSender` の 1 経路だけで画面へ届く。
//! 期限は単調時計（`Instant`）で測り、`Reporting` / `AwaitingPermission` / `Ringing` の間だけ
//! `request_repaint_after` で次の判定を予約する。期限切れは状態を確定してから `end` を呼び、期限後の
//! `Ringing` / `Answered` は成功にしない。
//!
//! # Android の通知の許可待ち（Issue #287）
//!
//! `android.rs` が sink を通さず `permission_requested` / `permission_granted` を直に呼ぶ（OS 側の
//! `SLOT` のロックの内側で、取得順は sink と同じ）。許可待ちの間は [`REPORT_DEADLINE`] を止めて
//! `PERMISSION_DEADLINE` で測り、許可を受けたら [`REPORT_DEADLINE`] を数え直す。契約は
//! `crate::contract::CallUi` の「Android の通知の許可待ち」節。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::contract::UnsupportedCallUi;
use crate::contract::{
    CallUi, CallUiEvent, CallUiFailure, CallUiSink, EndReason, REPORT_DEADLINE, RING_TIMEOUT,
};
use fandhe_core::screens::call_ui_show::{
    CallCommand, CallEnd, CallFailure, CallUiShowState, CallUpdate, REPORT_TIMEOUT, apply_update,
    mark_command_taken, take_command,
};

use fandhe_runtime::CompletionSender;

/// プロセスに 1 つだけ持つ実装（`end` が `report_incoming` と同じ実体に届くようにする）。
pub fn platform_call_ui() -> &'static Arc<dyn CallUi> {
    register_teardown();
    static UI: OnceLock<Arc<dyn CallUi>> = OnceLock::new();
    UI.get_or_init(|| {
        #[cfg(target_os = "ios")]
        {
            crate::ios::implementation()
        }
        #[cfg(target_os = "android")]
        {
            crate::android::implementation()
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            Arc::new(UnsupportedCallUi)
        }
    })
}

/// Android の通知の許可ダイアログの結果を待つ上限（仮置き。#275 の実機確認で見直しうる）。
/// 起点は [`permission_requested`] を受けた時点。公開しない（契約の「許可待ち」節）。
const PERMISSION_DEADLINE: Duration = Duration::from_secs(60);

/// 通話の段階。`Instant` は段階に入った時刻（期限の起点）。
#[derive(Clone, Copy)]
enum Stage {
    Reporting(Instant),
    /// Android の通知の許可待ち。`REPORT_DEADLINE` を止め、`PERMISSION_DEADLINE` で測る。
    /// 受け付けるのは `permission_granted` と `Failed` だけ（画面の段階は `Reporting` のまま）。
    AwaitingPermission(Instant),
    Ringing(Instant),
    Active,
}

/// 進行中の通話 1 件。
struct Slot {
    call_id: u64,
    /// 要求時の画面の世代。画面へ返す通知に付ける。
    generation: u64,
    stage: Stage,
}

#[derive(Default)]
struct Inner {
    /// 処理済みの要求世代（`mark_command_taken` の反映前に二重処理しない）。
    handled: u64,
    current: Option<Slot>,
}

/// 単調時計。テストが差し替えて時間を進める（固定の sleep を使わない）。
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// ドライバの可変状態。テストが並列で干渉しないよう static から切り出して引数で渡す。
struct Session {
    inner: Arc<Mutex<Inner>>,
    clock: Clock,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            clock: Arc::new(Instant::now),
        }
    }
}

impl Session {
    /// 記録を捨てて進行中の通話を外す（[`reset_pending_tracking`] の本体）。外した `call_id` を返す。
    fn reset(&self) -> Option<u64> {
        let mut g = lock(&self.inner);
        g.handled = 0;
        g.current.take().map(|slot| slot.call_id)
    }

    /// 許可ダイアログを出した合図。`REPORT_DEADLINE` の内に届いた現在の `call_id` だけを許可待ちへ移す。
    fn permission_requested(&self, call_id: u64, report_deadline: Duration) {
        let now = (self.clock)();
        let mut g = lock(&self.inner);
        if let Some(slot) = g.current.as_mut().filter(|s| s.call_id == call_id)
            && let Stage::Reporting(t) = slot.stage
            && now.saturating_duration_since(t) < report_deadline
        {
            slot.stage = Stage::AwaitingPermission(now);
        }
    }

    /// 許可された合図。`PERMISSION_DEADLINE` の内なら許可待ちを抜け、`REPORT_DEADLINE` を数え直して
    /// `true` を返す。期限後・id 不一致の合図は捨てて `false`（期限切れは drive が
    /// `Failed { PermissionDenied }` で確定する）。
    fn permission_granted(&self, call_id: u64, permission_deadline: Duration) -> bool {
        let now = (self.clock)();
        let mut g = lock(&self.inner);
        if let Some(slot) = g.current.as_mut().filter(|s| s.call_id == call_id)
            && let Stage::AwaitingPermission(t) = slot.stage
            && now.saturating_duration_since(t) < permission_deadline
        {
            slot.stage = Stage::Reporting(now);
            return true;
        }
        false
    }
}

static SESSION: OnceLock<Session> = OnceLock::new();
static NEXT_CALL_ID: AtomicU64 = AtomicU64::new(1);

fn lock(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Android の通知の許可ダイアログを出した合図（`android.rs` が `SLOT` のロックの内側で、現在の
/// `call_id` のときだけ呼ぶ）。sink は通さない。期限の判定をやり直すため描画を起こす。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn permission_requested(call_id: u64) {
    if let Some(s) = SESSION.get() {
        s.permission_requested(call_id, REPORT_DEADLINE);
        fandhe_runtime::request_repaint();
    }
}

/// Android の通知が許可された合図（呼び方は [`permission_requested`] と同じ）。受け付けたら `true`。
/// `false`（期限後・記録なし）なら OS 側は着信を出さずに閉じる（期限後の許可で着信を出さない）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn permission_granted(call_id: u64) -> bool {
    let Some(s) = SESSION.get() else {
        return false;
    };
    let accepted = s.permission_granted(call_id, PERMISSION_DEADLINE);
    fandhe_runtime::request_repaint();
    accepted
}

/// Activity 再生成時（`android_main` の再実行）と画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）に、
/// ドライバの記録を捨てて画面の通話を終わらせる。画面状態は generation 0 に戻るため、残すと次の
/// 「着信を模擬する」が処理済みとして飲み込まれる。OS 側の着信も残さない（契約表 9）。終わらせるのは
/// 画面が出した `call_id` だけで、公開入口の通話は止めない（`docs/architecture/capability-crate-contract.md` 3.5 節）。
pub fn reset_pending_tracking() {
    if let Some(call_id) = SESSION.get().and_then(Session::reset) {
        platform_call_ui().end(call_id);
    }
}

fn to_failure(f: CallUiFailure) -> CallFailure {
    match f {
        CallUiFailure::Unsupported => CallFailure::Unsupported,
        CallUiFailure::PermissionDenied => CallFailure::PermissionDenied,
        CallUiFailure::Disallowed => CallFailure::Disallowed,
        // OS の生コードは画面へ出さない（security.md A09）。
        CallUiFailure::Failed => CallFailure::Failed("着信の表示".to_string()),
    }
}

fn to_end(r: EndReason) -> CallEnd {
    match r {
        EndReason::Declined => CallEnd::Declined,
        EndReason::RemoteEnded => CallEnd::RemoteEnded,
        EndReason::LocalEnded => CallEnd::LocalEnded,
        EndReason::Unanswered => CallEnd::Unanswered,
    }
}

fn send_update(
    sender: &CompletionSender<CallUiShowState>,
    generation: u64,
    update: CallUpdate,
) -> bool {
    sender
        .send(Box::new(move |s: &mut CallUiShowState| {
            apply_update(s, generation, update);
        }))
        .is_ok()
}

/// call_id 照合つきの sink を作る。段階に合わない通知・期限後の `Ringing` / `Answered` は反映しない。
fn make_sink(
    inner: Arc<Mutex<Inner>>,
    sender: CompletionSender<CallUiShowState>,
    clock: Clock,
    call_id: u64,
    report_deadline: Duration,
    ring_timeout: Duration,
) -> CallUiSink {
    Arc::new(move |ev: CallUiEvent| -> bool {
        let now = clock();
        let mut g = lock(&inner);
        let Some(slot) = g.current.as_mut().filter(|s| s.call_id == call_id) else {
            return true;
        };
        let generation = slot.generation;
        match (ev, slot.stage) {
            (CallUiEvent::Ringing { call_id: id }, Stage::Reporting(t))
                if id == call_id && now.saturating_duration_since(t) < report_deadline =>
            {
                slot.stage = Stage::Ringing(now);
                send_update(&sender, generation, CallUpdate::Ringing)
            }
            (CallUiEvent::Answered { call_id: id }, Stage::Ringing(t))
                if id == call_id && now.saturating_duration_since(t) < ring_timeout =>
            {
                slot.stage = Stage::Active;
                send_update(&sender, generation, CallUpdate::Answered)
            }
            (
                CallUiEvent::Ended {
                    call_id: id,
                    reason,
                },
                Stage::Ringing(_) | Stage::Active,
            ) if id == call_id => {
                g.current = None;
                send_update(&sender, generation, CallUpdate::Ended(to_end(reason)))
            }
            (
                CallUiEvent::Failed {
                    call_id: id,
                    failure,
                },
                _,
            ) if id == call_id => {
                g.current = None;
                send_update(&sender, generation, CallUpdate::Failed(to_failure(failure)))
            }
            // 段階に合わない通知・期限後の通知は捨てる（期限切れは drive が確定する）。
            _ => true,
        }
    })
}

/// 1 フレームぶんの処理。要求の発送と期限判定を行い、OS 呼び出しはロックの外で行う。
fn drive(
    state: &CallUiShowState,
    sender: &CompletionSender<CallUiShowState>,
    ui: &Arc<dyn CallUi>,
    session: &Session,
    report_deadline: Duration,
    permission_deadline: Duration,
    ring_timeout: Duration,
) {
    let now = (session.clock)();
    let mut to_end: Vec<u64> = Vec::new();
    let mut to_report: Option<(u64, CallUiSink)> = None;

    {
        let mut g = lock(&session.inner);
        if let Some((command, generation)) = take_command(state)
            && g.handled != generation
        {
            g.handled = generation;
            let _ = sender.send(Box::new(move |s: &mut CallUiShowState| {
                mark_command_taken(s, generation)
            }));
            // 残っている通話は先に終わらせる（OS 側の着信を残さない）。
            if let Some(old) = g.current.take() {
                to_end.push(old.call_id);
            }
            if command == CallCommand::Report {
                let call_id = NEXT_CALL_ID.fetch_add(1, Ordering::SeqCst);
                g.current = Some(Slot {
                    call_id,
                    generation,
                    stage: Stage::Reporting(now),
                });
                let sink = make_sink(
                    session.inner.clone(),
                    sender.clone(),
                    session.clock.clone(),
                    call_id,
                    report_deadline,
                    ring_timeout,
                );
                to_report = Some((call_id, sink));
            }
        }
        // 期限判定。確定（current = None と画面への通知）してから end を呼ぶ。
        if to_report.is_none() {
            let verdict = g.current.as_ref().and_then(|slot| match slot.stage {
                Stage::Reporting(t) => Some((t, report_deadline)),
                Stage::AwaitingPermission(t) => Some((t, permission_deadline)),
                Stage::Ringing(t) => Some((t, ring_timeout)),
                Stage::Active => None,
            });
            if let Some((t, limit)) = verdict {
                let elapsed = now.saturating_duration_since(t);
                if elapsed >= limit {
                    if let Some(slot) = g.current.take() {
                        let update = match slot.stage {
                            Stage::Reporting(_) => {
                                CallUpdate::Failed(CallFailure::Failed(REPORT_TIMEOUT.to_string()))
                            }
                            Stage::AwaitingPermission(_) => {
                                CallUpdate::Failed(CallFailure::PermissionDenied)
                            }
                            Stage::Ringing(_) | Stage::Active => {
                                CallUpdate::Ended(CallEnd::Unanswered)
                            }
                        };
                        send_update(sender, slot.generation, update);
                        to_end.push(slot.call_id);
                    }
                } else {
                    sender.request_repaint_after(limit - elapsed);
                }
            }
        }
    }

    for id in to_end {
        ui.end(id);
    }
    if let Some((call_id, sink)) = to_report
        && let Err(f) = ui.report_incoming(call_id, sink)
    {
        let mut g = lock(&session.inner);
        if g.current.as_ref().is_some_and(|s| s.call_id == call_id)
            && let Some(slot) = g.current.take()
        {
            send_update(sender, slot.generation, CallUpdate::Failed(to_failure(f)));
        }
    }
}

/// `registry.rs` の `effect` 区画から `call_ui_show` 画面用に配線される effect ドライバ。
pub fn call_ui_show_effect(state: &CallUiShowState, sender: &CompletionSender<CallUiShowState>) {
    register_teardown();
    drive(
        state,
        sender,
        platform_call_ui(),
        SESSION.get_or_init(Session::default),
        REPORT_DEADLINE,
        PERMISSION_DEADLINE,
        RING_TIMEOUT,
    );
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("call-ui")
        .on_screen_drop(crate::reset_pending_tracking);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe_core::screens::call_ui_show::{CallPhase, end_call, report};
    use std::sync::mpsc;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    const LONG: Duration = Duration::from_secs(60);

    struct Fake {
        result: Mutex<Option<CallUiFailure>>,
        /// `report_incoming` の中で同期に送る通知。
        sync_ringing: bool,
        sink: Mutex<Option<(u64, CallUiSink)>>,
        reports: Mutex<Vec<u64>>,
        ends: Mutex<Vec<u64>>,
    }

    impl Fake {
        fn new(result: Option<CallUiFailure>, sync_ringing: bool) -> Arc<Self> {
            Arc::new(Self {
                result: Mutex::new(result),
                sync_ringing,
                sink: Mutex::new(None),
                reports: Mutex::new(Vec::new()),
                ends: Mutex::new(Vec::new()),
            })
        }
        fn sink(&self) -> (u64, CallUiSink) {
            self.sink.lock().unwrap().clone().expect("sink")
        }
        fn send(&self, f: impl Fn(u64) -> CallUiEvent) {
            let (id, sink) = self.sink();
            sink(f(id));
        }
    }

    impl CallUi for Fake {
        fn report_incoming(&self, call_id: u64, sink: CallUiSink) -> Result<(), CallUiFailure> {
            self.reports.lock().unwrap().push(call_id);
            if let Some(f) = self.result.lock().unwrap().take() {
                return Err(f);
            }
            *self.sink.lock().unwrap() = Some((call_id, sink.clone()));
            if self.sync_ringing {
                sink(CallUiEvent::Ringing { call_id });
            }
            Ok(())
        }
        fn end(&self, call_id: u64) {
            self.ends.lock().unwrap().push(call_id);
        }
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<CallUiShowState>>;

    fn channel() -> (CompletionSender<CallUiShowState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn pump(state: &mut CallUiShowState, rx: &Rx) {
        while let Ok(c) = rx.try_recv() {
            c(state);
        }
    }

    struct H {
        fake: Arc<Fake>,
        ui: Arc<dyn CallUi>,
        session: Session,
        /// 差し替えた単調時計の現在値（`advance` で進める）。
        now: Arc<Mutex<Instant>>,
        sender: CompletionSender<CallUiShowState>,
        rx: Rx,
        state: CallUiShowState,
    }

    impl H {
        fn new(fake: &Arc<Fake>) -> Self {
            let (sender, rx) = channel();
            let now = Arc::new(Mutex::new(Instant::now()));
            let clock_now = now.clone();
            Self {
                fake: fake.clone(),
                ui: fake.clone(),
                session: Session {
                    inner: Arc::default(),
                    clock: Arc::new(move || *clock_now.lock().unwrap()),
                },
                now,
                sender,
                rx,
                state: CallUiShowState::default(),
            }
        }
        fn advance(&self, d: Duration) {
            *self.now.lock().unwrap() += d;
        }
        /// 本番の期限（`REPORT_DEADLINE` / `PERMISSION_DEADLINE` / `RING_TIMEOUT`）で 1 フレーム回す。
        fn tick(&mut self) {
            drive(
                &self.state,
                &self.sender,
                &self.ui,
                &self.session,
                REPORT_DEADLINE,
                PERMISSION_DEADLINE,
                RING_TIMEOUT,
            );
            pump(&mut self.state, &self.rx);
        }
        /// 本番の期限で要求を出し、許可ダイアログを出した合図まで進める。call_id を返す。
        fn report_awaiting_permission(&mut self) -> u64 {
            report(&mut self.state);
            self.tick();
            let (id, _) = self.fake.sink();
            self.session.permission_requested(id, REPORT_DEADLINE);
            id
        }
        fn granted(&self, id: u64) -> bool {
            self.session.permission_granted(id, PERMISSION_DEADLINE)
        }
        fn send(&mut self, ev: impl Fn(u64) -> CallUiEvent) {
            self.fake.send(ev);
            pump(&mut self.state, &self.rx);
        }
        fn drive_with(&mut self, rd: Duration, rt: Duration) {
            drive(
                &self.state,
                &self.sender,
                &self.ui,
                &self.session,
                rd,
                LONG,
                rt,
            );
            pump(&mut self.state, &self.rx);
        }
        fn drive(&mut self) {
            self.drive_with(LONG, LONG);
        }
        fn report(&mut self) {
            report(&mut self.state);
            self.drive();
        }
    }

    #[test]
    fn sync_errors_are_never_success() {
        for (f, expect) in [
            (
                CallUiFailure::PermissionDenied,
                CallFailure::PermissionDenied,
            ),
            (CallUiFailure::Disallowed, CallFailure::Disallowed),
            (CallUiFailure::Unsupported, CallFailure::Unsupported),
        ] {
            let mut h = H::new(&Fake::new(Some(f), false));
            h.report();
            assert_eq!(h.state.phase, CallPhase::Failed(expect));
        }
    }

    #[test]
    fn double_drive_before_mark_applied_reports_once() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        report(&mut h.state);
        drive(&h.state, &h.sender, &h.ui, &h.session, LONG, LONG, LONG);
        drive(&h.state, &h.sender, &h.ui, &h.session, LONG, LONG, LONG);
        assert_eq!(fake.reports.lock().unwrap().len(), 1);
    }

    #[test]
    fn sync_sink_call_inside_report_does_not_deadlock() {
        let mut h = H::new(&Fake::new(None, true));
        h.report();
        assert_eq!(h.state.phase, CallPhase::Ringing);
    }

    #[test]
    fn answer_then_remote_end_reaches_screen() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        fake.send(|call_id| CallUiEvent::Answered { call_id });
        pump(&mut h.state, &h.rx);
        assert_eq!(h.state.phase, CallPhase::Active);
        fake.send(|call_id| CallUiEvent::Ended {
            call_id,
            reason: EndReason::RemoteEnded,
        });
        pump(&mut h.state, &h.rx);
        assert_eq!(h.state.phase, CallPhase::Ended(CallEnd::RemoteEnded));
    }

    #[test]
    fn decline_is_not_a_failure() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        fake.send(|call_id| CallUiEvent::Ended {
            call_id,
            reason: EndReason::Declined,
        });
        pump(&mut h.state, &h.rx);
        assert_eq!(h.state.phase, CallPhase::Ended(CallEnd::Declined));
    }

    #[test]
    fn cancel_ends_once_and_late_answer_is_dropped() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        let (id, _) = fake.sink();
        end_call(&mut h.state);
        h.drive();
        assert_eq!(*fake.ends.lock().unwrap(), vec![id]);
        fake.send(|call_id| CallUiEvent::Answered { call_id });
        pump(&mut h.state, &h.rx);
        assert_eq!(h.state.phase, CallPhase::Ended(CallEnd::LocalEnded));
    }

    #[test]
    fn old_call_id_does_not_leak_into_new_call() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        let (_, old_sink) = fake.sink();
        let old_id = fake.sink().0;
        end_call(&mut h.state);
        h.drive();
        h.report();
        assert_eq!(h.state.phase, CallPhase::Ringing);
        old_sink(CallUiEvent::Answered { call_id: old_id });
        pump(&mut h.state, &h.rx);
        assert_eq!(h.state.phase, CallPhase::Ringing);
    }

    #[test]
    fn report_deadline_fails_ends_and_rejects_late_ringing() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        report(&mut h.state);
        h.drive_with(Duration::ZERO, LONG); // 発送
        h.drive_with(Duration::ZERO, LONG); // 期限判定
        let CallPhase::Failed(CallFailure::Failed(m)) = h.state.phase.clone() else {
            panic!("{:?}", h.state.phase)
        };
        assert_eq!(m, REPORT_TIMEOUT);
        let (id, _) = fake.sink();
        assert_eq!(*fake.ends.lock().unwrap(), vec![id]);
        fake.send(|call_id| CallUiEvent::Ringing { call_id });
        pump(&mut h.state, &h.rx);
        assert!(matches!(h.state.phase, CallPhase::Failed(_)));
    }

    #[test]
    fn late_ringing_before_drive_is_not_success() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        report(&mut h.state);
        drive(
            &h.state,
            &h.sender,
            &h.ui,
            &h.session,
            Duration::ZERO,
            LONG,
            LONG,
        );
        // 期限を過ぎてから、drive が確定する前に届いた Ringing は成功にしない。
        fake.send(|call_id| CallUiEvent::Ringing { call_id });
        drive(
            &h.state,
            &h.sender,
            &h.ui,
            &h.session,
            Duration::ZERO,
            LONG,
            LONG,
        );
        pump(&mut h.state, &h.rx);
        assert!(matches!(h.state.phase, CallPhase::Failed(_)));
    }

    #[test]
    fn ring_timeout_is_unanswered_and_late_answer_is_dropped() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        h.drive_with(LONG, Duration::ZERO);
        assert_eq!(h.state.phase, CallPhase::Ended(CallEnd::Unanswered));
        assert_eq!(fake.ends.lock().unwrap().len(), 1);
        fake.send(|call_id| CallUiEvent::Answered { call_id });
        pump(&mut h.state, &h.rx);
        assert_eq!(h.state.phase, CallPhase::Ended(CallEnd::Unanswered));
    }

    #[test]
    fn reset_lets_recreated_screen_report_again() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        // Activity 再生成: 画面状態だけ generation 0 に戻る。
        h.state = CallUiShowState::default();
        report(&mut h.state);
        h.drive();
        assert_eq!(
            fake.reports.lock().unwrap().len(),
            1,
            "リセット無しでは飲み込まれる"
        );
        let old = {
            let mut g = lock(&h.session.inner);
            g.handled = 0;
            g.current.take()
        };
        assert!(old.is_some(), "リセット対象の通話がある");
        h.drive();
        assert_eq!(fake.reports.lock().unwrap().len(), 2);
    }

    /// 一覧へ戻って（`ProxyApp` の破棄）同じ画面を開き直すと、最初の「着信を模擬する」から動く（#1741）。
    #[test]
    fn screen_drop_reopens_from_first_report() {
        let fake = Fake::new(None, true);
        let mut h = H::new(&fake);
        h.report();
        let id = fake.sink().0;
        assert_eq!(h.session.reset(), Some(id), "画面の通話だけを終わらせる");
        h.state = CallUiShowState::default();
        h.report();
        assert_eq!(fake.reports.lock().unwrap().len(), 2);
        assert_eq!(h.state.phase, CallPhase::Ringing);
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が [`SESSION`] の記録を初期値へ戻す。
    /// 通話は持たせない（OS 実装を呼ばない）。[`SESSION`] を触るのはこの試験だけ。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        lock(&SESSION.get_or_init(Session::default).inner).handled = 2;
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(lock(&SESSION.get().unwrap().inner).handled, 0);
    }

    #[test]
    fn sink_returns_false_when_receiver_dropped() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        report(&mut h.state);
        drive(&h.state, &h.sender, &h.ui, &h.session, LONG, LONG, LONG);
        let H { fake, rx, .. } = h;
        drop(rx);
        let (id, sink) = fake.sink();
        assert!(!sink(CallUiEvent::Ringing { call_id: id }));
    }

    // ---- Android の通知の許可待ち（Issue #287） ----

    #[test]
    fn permission_wait_stops_report_deadline() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        h.report_awaiting_permission();
        h.advance(REPORT_DEADLINE * 3);
        h.tick();
        assert_eq!(h.state.phase, CallPhase::Reporting);
        assert!(fake.ends.lock().unwrap().is_empty());
        // 許可待ちの間の Ringing・Answered・Ended は捨てる（受け付けるのは許可と Failed だけ）。
        h.send(|call_id| CallUiEvent::Ringing { call_id });
        h.send(|call_id| CallUiEvent::Answered { call_id });
        h.send(|call_id| CallUiEvent::Ended {
            call_id,
            reason: EndReason::RemoteEnded,
        });
        assert_eq!(h.state.phase, CallPhase::Reporting);
        assert!(lock(&h.session.inner).current.is_some());
    }

    #[test]
    fn grant_restarts_report_deadline() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        h.advance(REPORT_DEADLINE / 2);
        let id = h.report_awaiting_permission();
        h.advance(PERMISSION_DEADLINE / 2);
        assert!(h.granted(id), "期限内の許可は受け付ける");
        h.advance(REPORT_DEADLINE - Duration::from_millis(1));
        h.tick();
        assert_eq!(h.state.phase, CallPhase::Reporting);
        h.send(|call_id| CallUiEvent::Ringing { call_id });
        assert_eq!(h.state.phase, CallPhase::Ringing);
    }

    #[test]
    fn report_deadline_after_grant_still_fails() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        let id = h.report_awaiting_permission();
        h.granted(id);
        h.advance(REPORT_DEADLINE);
        h.tick();
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::Failed(REPORT_TIMEOUT.to_string()))
        );
        assert_eq!(*fake.ends.lock().unwrap(), vec![id]);
    }

    #[test]
    fn permission_deadline_fails_as_denied_and_late_grant_is_dropped() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        let id = h.report_awaiting_permission();
        h.advance(PERMISSION_DEADLINE - Duration::from_millis(1));
        h.tick();
        assert_eq!(h.state.phase, CallPhase::Reporting);
        h.advance(Duration::from_millis(1));
        h.tick();
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::PermissionDenied)
        );
        assert_eq!(*fake.ends.lock().unwrap(), vec![id]);
        assert!(!h.granted(id), "期限後の許可は受け付けない");
        h.send(|call_id| CallUiEvent::Ringing { call_id });
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::PermissionDenied)
        );
    }

    #[test]
    fn grant_after_permission_deadline_before_drive_is_dropped() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        let id = h.report_awaiting_permission();
        h.advance(PERMISSION_DEADLINE);
        // drive が確定する前に届いた期限後の許可・Ringing は成功にしない。OS 側は false を見て閉じる。
        assert!(!h.granted(id));
        h.send(|call_id| CallUiEvent::Ringing { call_id });
        h.tick();
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::PermissionDenied)
        );
    }

    #[test]
    fn denial_during_permission_wait_is_permission_denied() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        h.report_awaiting_permission();
        h.send(|call_id| CallUiEvent::Failed {
            call_id,
            failure: CallUiFailure::PermissionDenied,
        });
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::PermissionDenied)
        );
    }

    /// 許可待ちの間の取消（画面の段階は `Reporting` なので、取消は Activity の再生成による破棄）。
    #[test]
    fn reset_during_permission_wait_drops_late_grant() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        let id = h.report_awaiting_permission();
        assert_eq!(h.session.reset(), Some(id));
        assert!(!h.granted(id));
        h.send(|call_id| CallUiEvent::Ringing { call_id });
        assert!(lock(&h.session.inner).current.is_none());
        assert_eq!(
            h.state.phase,
            CallPhase::Reporting,
            "Ringing は画面へ届かない"
        );
    }

    #[test]
    fn stale_call_id_permission_signals_are_dropped() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        let old = h.report_awaiting_permission();
        // Activity 再生成で古い要求を外し、新しい画面から次の要求を出す。
        h.session.reset();
        h.state = CallUiShowState::default();
        report(&mut h.state);
        h.tick();
        let (new, _) = fake.sink();
        assert_ne!(old, new);
        // 古い id の合図で新しい要求の期限は止まらない。
        h.session.permission_requested(old, REPORT_DEADLINE);
        h.advance(REPORT_DEADLINE);
        h.tick();
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::Failed(REPORT_TIMEOUT.to_string()))
        );
        // 許可待ちの要求へ古い id の許可が届いても数え直さない。
        let newer = h.report_awaiting_permission();
        assert!(!h.granted(old));
        h.advance(PERMISSION_DEADLINE);
        h.tick();
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::PermissionDenied)
        );
        assert_eq!(fake.ends.lock().unwrap().last(), Some(&newer));
    }

    #[test]
    fn permission_requested_after_report_deadline_is_dropped() {
        let fake = Fake::new(None, false);
        let mut h = H::new(&fake);
        report(&mut h.state);
        h.tick();
        let (id, _) = fake.sink();
        h.advance(REPORT_DEADLINE);
        h.session.permission_requested(id, REPORT_DEADLINE);
        h.tick();
        assert_eq!(
            h.state.phase,
            CallPhase::Failed(CallFailure::Failed(REPORT_TIMEOUT.to_string()))
        );
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn unsupported_os_never_reports_success() {
        let sink: CallUiSink = Arc::new(|_| true);
        assert_eq!(
            platform_call_ui().report_incoming(1, sink),
            Err(CallUiFailure::Unsupported)
        );
    }
}

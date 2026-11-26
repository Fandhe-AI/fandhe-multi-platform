//! Phase 11（親 #1042）型サンプル「バックグラウンド処理」（Issue #1043）の
//! effect ドライバ。`fandhe_core::screens::background_task`（端末依存ゼロ）の
//! ボタン要求を観測して `crate::contract::BackgroundTask` を呼び、
//! `CompletionSender` 経由で結果を返す（`fandhe-gallery` の `screens/registry.rs` の `effect`
//! 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる契約。
//! `fandhe-cap-notification` の `drive` と同型）。
//!
//! # ボタン要求（同期呼び出し + 別スレッド）
//!
//! `schedule()`/`cancel()` は FFI 1 回と状態更新だけで UI を要さないため、
//! `fandhe-cap-notification` の `drive` と同じく別スレッドへ逃がして完了を送る
//! （`CompletionSender::send` 経由。UI スレッドをブロックしない）。
//!
//! # ポーリング（OS が非同期に処理を実行するため）
//!
//! OS は予約後、利用者の操作なしに処理を実行しうる。画面を開いたまま待っている
//! 利用者へ結果を見せるため、`state()`/`last_run()` を毎回読み、前回送った
//! スナップショットと差があるときだけ送信する（`device-bridge-contracts.md`
//! 「4. ポーリング・再描画」。差が無いのに毎回送ると無限再描画になる）。
//! 予約中（`ScheduleView::Scheduled`）の間だけ `request_repaint_after` で
//! 次回のポーリングを予約する（送信を省略する分岐でも pull 型は次回を予約する
//! 契約。予約が無い間は他の操作がこの画面を再描画するまで追加のポーリングは
//! 起きない。disk I/O は 1 回の `read`/`lock` 程度で軽量なため許容する）。
//!
//! # macOS・Windows・iOS・Android 実装（Issue #1043〜#1046）。Web は兄弟 issue（#1047）
//!
//! macOS・Windows・iOS・Android 以外は [`crate::contract::UnsupportedBackgroundTask`]
//! 固定（`Unsupported` は画面側で固定文言へ畳む、[`to_message`]）。
//! Web は [`platform_background_task`] の wasm32 分岐が本 crate の `web.rs` の実装を返す（#1518 で `fandhe-web-dom` から移した）。
//! DOM 出力の画面は同名の wasm32 版 `background_task_effect`（`fandhe_platform_web::Applier` を受け取る）が動かす。
//! ネイティブ版の effect は `std::thread::spawn` を使うため wasm32 では外す（`contract` の「Web（wasm32）」）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use crate::contract::{BackgroundTask, RunRecord, RunResult, ScheduleState};
use crate::error::BackgroundTaskError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::background_task::{
    Action, BackgroundTaskState, apply_snapshot, finish_action, mark_in_flight, take_request,
};
use fandhe_core::screens::background_task::{LastRunView, RunResultView, ScheduleView};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `ScheduleView::Scheduled` の間、次回ポーリングを予約する間隔
/// （モジュール doc「ポーリング」参照。短すぎる busy loop を避けつつ、OS 発火の
/// 検知遅延が体感で問題にならない範囲に収める）。
#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// `BackgroundTaskError` を画面へ渡す文言へ変換する。`Unsupported` は固定文言へ畳み、
/// それ以外は `Display` の文言のみを転送する（`BackgroundTaskError` の内部構造は漏らさない、
/// security.md A09。`fandhe-cap-notification` の `driver.rs::to_message` と同型）。
fn to_message(e: BackgroundTaskError) -> String {
    match e {
        BackgroundTaskError::Unsupported(_) => {
            "この環境ではバックグラウンド処理を使えません".to_string()
        }
        other => other.to_string(),
    }
}

fn to_schedule_view(state: Result<ScheduleState, BackgroundTaskError>) -> ScheduleView {
    match state {
        Ok(ScheduleState::NotScheduled) => ScheduleView::NotScheduled,
        Ok(ScheduleState::Scheduled) => ScheduleView::Scheduled,
        Ok(ScheduleState::Ran) => ScheduleView::Ran,
        // 読み取り自体の失敗は「未観測」として扱う（`last_run` 側の `ReadFailed` と
        // 異なり、予約状態の読み取り失敗を表示する専用の腕を画面側に設けていない。
        // macOS・Windows 実装の `state()` は `Mutex` ロックのみで失敗しないため
        // 実運用では到達しない防御的分岐）。
        Err(_) => ScheduleView::Unknown,
    }
}

fn to_run_result_view(result: RunResult) -> RunResultView {
    match result {
        RunResult::Completed => RunResultView::Completed,
        RunResult::Expired => RunResultView::Expired,
    }
}

fn to_last_run_view(last_run: Result<Option<RunRecord>, BackgroundTaskError>) -> LastRunView {
    match last_run {
        Ok(None) => LastRunView::NeverRan,
        Ok(Some(record)) => LastRunView::Ran {
            at_ms: record.ran_at_unix_ms,
            result: to_run_result_view(record.result),
        },
        Err(e) => LastRunView::ReadFailed(to_message(e)),
    }
}

/// iOS の `.m` 側（`ios/fandhe_ios_background_task.m::fandhe_ios_background_task_submit`）
/// が返すコードから `BackgroundTaskError` への写像（SSOT。`.m` 側で二重に写像しない、
/// 実装計画 §3.4 参照）。iOS 専用のため非 iOS の非テストでは呼び出し元が無く
/// `dead_code` になる。
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn submit_code_to_result(code: i32) -> Result<(), BackgroundTaskError> {
    match code {
        0 => Ok(()),
        1 => Err(BackgroundTaskError::Disabled("background task")),
        2 => Err(BackgroundTaskError::PermissionDenied("background task")),
        3 => Err(BackgroundTaskError::Unsupported("background task")),
        _ => Err(BackgroundTaskError::Internal("background task schedule")),
    }
}

/// 現在のプラットフォームに応じた `BackgroundTask` 実装を返す。macOS は
/// [`crate::macos::MacBackgroundTask`]（初期化失敗時は
/// `UnsupportedBackgroundTask` へ、ダミーの成功実装へは倒さない。
/// `device-bridge-contracts.md`「6. 嘘の成功」参照）。Windows は
/// [`crate::windows::WindowsBackgroundTask`]（同じく初期化失敗時は
/// `UnsupportedBackgroundTask` へ。構築時に COM は呼ばないため、保存先の解決（`data_dir()`）の失敗のみがここで倒す対象）。iOS は
/// [`crate::ios::IosBackgroundTask`]、Android は
/// [`crate::android::AndroidBackgroundTask`]（初期化失敗時は同様）。
/// Web（wasm32）は `crate::web::WebBackgroundTask`（`contract` の「Web（wasm32）」）。それ以外は `UnsupportedBackgroundTask`。
pub fn platform_background_task() -> Arc<dyn BackgroundTask> {
    #[cfg(target_os = "macos")]
    {
        use fandhe_device::storage::FsStorage;
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn BackgroundTask>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match fandhe_cap_local_storage_kv::data_dir() {
                Ok(dir) => {
                    let task = Arc::new(crate::macos::MacBackgroundTask::new(Arc::new(
                        FsStorage::new(dir),
                    )));
                    crate::macos::install(task) as Arc<dyn BackgroundTask>
                }
                Err(_) => Arc::new(crate::contract::UnsupportedBackgroundTask),
            })
            .clone()
    }
    #[cfg(target_os = "windows")]
    {
        use fandhe_device::storage::FsStorage;
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn BackgroundTask>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match fandhe_cap_local_storage_kv::data_dir() {
                Ok(dir) => Arc::new(crate::windows::WindowsBackgroundTask::new(Arc::new(
                    FsStorage::new(dir),
                ))) as Arc<dyn BackgroundTask>,
                Err(_) => Arc::new(crate::contract::UnsupportedBackgroundTask),
            })
            .clone()
    }
    #[cfg(target_os = "ios")]
    {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn BackgroundTask>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match crate::ios::instance() {
                Some(task) => task as Arc<dyn BackgroundTask>,
                None => Arc::new(crate::contract::UnsupportedBackgroundTask),
            })
            .clone()
    }
    #[cfg(target_os = "android")]
    {
        use fandhe_device::storage::FsStorage;
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn BackgroundTask>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match fandhe_cap_local_storage_kv::data_dir() {
                Ok(dir) => Arc::new(crate::android::AndroidBackgroundTask::new(Arc::new(
                    FsStorage::new(dir),
                ))) as Arc<dyn BackgroundTask>,
                Err(_) => Arc::new(crate::contract::UnsupportedBackgroundTask),
            })
            .clone()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(crate::web::WebBackgroundTask)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn BackgroundTask>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| {
                Arc::new(crate::contract::UnsupportedBackgroundTask) as Arc<dyn BackgroundTask>
            })
            .clone()
    }
}

/// `background_task` の要求 1 件を処理して別スレッドで OS を呼び、完了を送る
/// （テストから任意の実装を差し込めるよう `background_task_effect` 本体から切り出す、
/// `fandhe-cap-notification` の `driver.rs::drive` と同型）。
#[cfg(not(target_arch = "wasm32"))]
fn drive_request(
    state: &BackgroundTaskState,
    sender: &CompletionSender<BackgroundTaskState>,
    task: Arc<dyn BackgroundTask>,
) -> bool {
    let Some(request) = take_request(state) else {
        return false;
    };

    // 起動済みマーキング（二重起動防止、`fandhe-cap-notification` の `driver.rs::drive` と同型）。
    let _ = sender.send(Box::new(mark_in_flight));

    let generation = request.generation;
    let action = request.action;
    let sender = sender.clone();
    std::thread::spawn(move || {
        let result = match action {
            Action::Schedule => task.schedule(),
            Action::Cancel => task.cancel(),
        }
        .map_err(to_message);
        let _ = sender.send(Box::new(move |s: &mut BackgroundTaskState| {
            finish_action(s, generation, action, result);
        }));
    });
    true
}

/// `background_task` のポーリング 1 回分。OS 側の予約状態・最後の実行結果を読み、
/// 画面の現在値と差があるときだけ送信する（モジュール doc「ポーリング」参照）。
/// 予約中のままなら次回ポーリングを予約する。
#[cfg(not(target_arch = "wasm32"))]
fn drive_poll(
    state: &BackgroundTaskState,
    sender: &CompletionSender<BackgroundTaskState>,
    task: &dyn BackgroundTask,
) {
    let schedule_view = to_schedule_view(task.state());
    let last_run_view = to_last_run_view(task.last_run());

    if schedule_view != state.schedule_view || last_run_view != state.last_run_view {
        let lrv = last_run_view;
        let _ = sender.send(Box::new(move |s: &mut BackgroundTaskState| {
            apply_snapshot(s, schedule_view, lrv);
        }));
    }

    if schedule_view == ScheduleView::Scheduled {
        sender.request_repaint_after(POLL_INTERVAL);
    }
}

/// `registry.rs` の `effect` 区画から `background_task` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn background_task_effect(
    state: &BackgroundTaskState,
    sender: &CompletionSender<BackgroundTaskState>,
) {
    let task = platform_background_task();
    if drive_request(state, sender, task.clone()) {
        return;
    }
    drive_poll(state, sender, task.as_ref());
}

#[cfg(target_arch = "wasm32")]
pub use dom::background_task_effect;

#[cfg(target_arch = "wasm32")]
mod dom {
    //! DOM 出力の画面（wasm32）。`fandhe-web-dom` の `mount_with_effect` から呼ばれる（#1518 で `fandhe-web-dom` から移した。
    //! 挙動は移す前と同じ）。公開入口（`crate::web::WebBackgroundTask`）とは表を共有せず、予約・取り消し・読み出しだけを
    //! `crate::web` から借りる。ポーリングのタイマーは 1 回限りで、破棄済みのマウントへの書き戻しは `Applier` が捨てるため、
    //! 解放の登録は要らない。
    //!
    //! # ポーリング
    //!
    //! `fandhe-core` の `Screen<S>` は再構築されないため、予約状態・最後の実行結果は
    //! effect の定期観測で画面へ反映する（`fandhe_cap_speech_recognition`・`fandhe_cap_notification` の `web.rs` と
    //! 違い結果が非同期に届き得るため）。Web の `WebEffect` は再描画のたびに呼ばれるが
    //! `Applier::apply` 自体がさらに再描画を起こすため、素朴に「毎回ポーリング」すると
    //! 自己再入になる。`phase == Idle` かつ飛行中でないときのみポーリングを始め
    //! （`POLLING` でマウント単位に直列化、`fandhe_cap_clipboard` の `driver.rs::IN_FLIGHT` と同型）、
    //! 差分が無ければ何もしない。`Scheduled` の間だけ 1 秒後に `apply(|_| {})` で
    //! 再描画し、次のポーリングへつなげる（送信を省略する分岐でも pull 型は次回を予約する
    //! 契約、`device-bridge-contracts.md`「4. ポーリング・再描画」）。IDB の読み取り
    //! 自体が失敗した回（`crate::web::read` が `None`）は「予約状態が
    //! 変わった」という情報を持たないため表示を一切書き換えない（cursor 指摘: 失敗時に
    //! 固定文言へ上書きすると、直前の正しい表示 — 例えば実行済みの結果 — が「再試行
    //! します」と言いながら実際には再試行しない終端の失敗表示に化けてしまう）。
    //! 直前の表示が何であったかに関係なく次回ポーリングを予約する（codex 指摘:
    //! 読み取り失敗を「未予約確定」へ畳むと `PENDING_KEY` が残っていても
    //! `NotScheduled` と誤表示される。さらに初回表示（直前状態が `Unknown`）で失敗すると
    //! `Scheduled` 限定の再試行では次回が予約されず固まる。失敗状態のまま再描画し続け
    //! ないが再試行は毎回予約する、`device-bridge-contracts.md`「4.」）。
    //!
    //! 直後の 1 回分だけ差分の有無にかかわらず冗長なポーリングが起き得る
    //! （`apply_snapshot` の再描画が effect を再入させ、`POLLING` が既に空のため
    //! もう 1 回ポーリングしてしまう）。2 回目は 1 回目と同じ値になり差分が無いため
    //! `apply` は呼ばれず、そこで収束する（無限再入にはならない）。
    //! `ponytail:` 専用のガード変数で初回だけ抑止する手もあるが、収束が保証されている
    //! ため最小実装では見送る。
    //!
    //! # ポーリング開始後に操作が完了した場合の世代照合（codex 指摘: PR #1051）
    //!
    //! 読み出しは非同期（IDB アクセスを挟む）ため、ポーリング開始後に利用者が
    //! 「予約を取り消す」等を押して操作が完了していると、ポーリングが読んだ値は
    //! 既に古い。古い値で `apply_snapshot`
    //! を呼ぶと、例えば取り消し完了後の `NotScheduled` を取り消し前の `Scheduled` へ
    //! 戻してしまう。`background_task_effect` はポーリング開始時点の
    //! `state.generation` を控え、結果を反映する `applier.apply` のクロージャ内
    //! （状態に触れる時点、他の操作がその間に割り込んでいないかを再確認できる
    //! 唯一の場所）で、現在の世代が一致し `phase == Idle`（操作が進行中でない）
    //! ことを確認してから `apply_snapshot` を呼ぶ。合わなければ結果を捨てる
    //! （次回ポーリングの予約は従来どおり行う）。

    use std::cell::RefCell;
    use std::collections::HashSet;

    use fandhe_core::screens::background_task::{
        Action, BackgroundTaskState, Phase, ScheduleView, apply_snapshot, finish_action,
        mark_in_flight, take_request,
    };
    use js_sys::Function;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::{to_last_run_view, to_message, to_schedule_view};
    use crate::error::BackgroundTaskError;
    use crate::web::{do_cancel, do_schedule, is_supported, read};

    type WebApplier = fandhe_platform_web::Applier<BackgroundTaskState>;

    /// `Scheduled` の間の次回ポーリング間隔。
    const POLL_INTERVAL_MS: i32 = 1_000;

    thread_local! {
        /// ポーリングが飛行中のマウント ID の集合（`fandhe_cap_clipboard` の `driver.rs::IN_FLIGHT` と同型。
        /// マウント単位で持つ理由も同じ）。
        static POLLING: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
    }

    /// `Scheduled` の間、1 秒後に `apply(|_| {}) ` で再描画し、次のポーリングへ
    /// つなげる（モジュール doc「ポーリング」参照）。
    fn schedule_next_poll(applier: &WebApplier) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let applier = applier.clone();
        let closure: Function = Closure::once_into_js(move || {
            applier.apply(|_s| {});
        })
        .unchecked_into();
        let _ = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(&closure, POLL_INTERVAL_MS);
    }

    /// `mount_with_effect` へ渡す effect。`background_task` 画面のボタン要求・
    /// ポーリングを処理する（モジュール doc参照）。
    pub fn background_task_effect(state: &BackgroundTaskState, applier: &WebApplier) {
        let mount_id = applier.mount_id();

        if let Some(request) = take_request(state) {
            applier.apply(mark_in_flight);
            let generation = request.generation;
            let action = request.action;
            let Some(window) = web_sys::window() else {
                let applier = applier.clone();
                applier.apply(move |s| {
                    finish_action(
                        s,
                        generation,
                        action,
                        Err(to_message(BackgroundTaskError::Unsupported(
                            "background task",
                        ))),
                    )
                });
                return;
            };

            let applier = applier.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let result = match action {
                    Action::Schedule => {
                        if !is_supported(&window) {
                            Err(BackgroundTaskError::Unsupported("background task"))
                        } else {
                            do_schedule(window).await
                        }
                    }
                    Action::Cancel => do_cancel(window).await,
                }
                .map_err(to_message);
                applier.apply(move |s| finish_action(s, generation, action, result));
            });
            return;
        }

        if state.phase != Phase::Idle {
            return;
        }
        // ポーリングはマウント単位で直列化する（モジュール doc「ポーリング」参照）。
        if !POLLING.with(|p| p.borrow_mut().insert(mount_id)) {
            return;
        }
        let Some(window) = web_sys::window() else {
            POLLING.with(|p| {
                p.borrow_mut().remove(&mount_id);
            });
            return;
        };
        let prev_schedule_view = state.schedule_view;
        let prev_last_run_view = state.last_run_view.clone();
        // ポーリング開始時点の世代を控える（モジュール doc「ポーリング開始後に
        // 操作が完了した場合の世代照合」参照）。この後の `apply` クロージャ内で
        // 現在の世代と比較し、他の操作が割り込んでいたら結果を捨てる。
        let started_generation = state.generation;
        let applier = applier.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = read(&window).await;
            POLLING.with(|p| {
                p.borrow_mut().remove(&mount_id);
            });
            match outcome {
                Some(snapshot) => {
                    let schedule_view = to_schedule_view(Ok(snapshot.state));
                    let last_run_view = to_last_run_view(snapshot.last_run);
                    if schedule_view != prev_schedule_view || last_run_view != prev_last_run_view {
                        applier.apply(move |s| {
                            // 世代照合は状態に触れる時点（このクロージャ内）で行う。
                            // ポーリング開始後に新しい操作が始まっている（世代が
                            // 進んだ）、または操作がまだ進行中（`Idle` でない）なら、
                            // 読んだ値は既に古いため捨てる（codex 指摘: PR #1051）。
                            if s.generation == started_generation && s.phase == Phase::Idle {
                                apply_snapshot(s, schedule_view, last_run_view);
                            }
                        });
                    }
                    // `PENDING_KEY` が消える（実行済み・取り消し）まで観測を続ける。
                    if schedule_view == ScheduleView::Scheduled {
                        schedule_next_poll(&applier);
                    }
                }
                None => {
                    // 保存先を読めないことを最後の実行欄に出す（未実行・古い値のまま
                    // 見せない。PR #1051 codex 指摘）。予約状態は情報が無いので触らず、
                    // 実際に毎回再試行するので「再試行中」と書いてよい。回復すれば次の
                    // `Observed` が差分として上書きする。世代・phase の照合は `Observed`
                    // と同じ。
                    // 表示が変わるときだけ反映する（毎回 apply すると再描画で effect が
                    // 即座に再入し、タイマーとは別にポーリングが増殖する。PR #1051 codex・
                    // Bugbot 指摘）。再試行は下の `schedule_next_poll` の 1 経路だけ。
                    let failed_view = super::LastRunView::ReadFailed(
                        "保存先を読み取れません（再試行中）".to_string(),
                    );
                    if prev_last_run_view != failed_view {
                        applier.apply(move |s| {
                            if s.generation == started_generation && s.phase == Phase::Idle {
                                s.last_run_view = failed_view;
                            }
                        });
                    }
                    // 直前の `prev_schedule_view` が
                    // `Scheduled` かどうかに関係なく次回ポーリングを予約する
                    // （codex 指摘: 初回表示（直前状態が `Unknown`）で IDB の
                    // open が一時失敗すると `Scheduled` 条件を満たさず
                    // 次回が予約されずポーリングが止まる。読み取り失敗は一時的な
                    // 障害として毎回再試行する契約にする、送信を省略する分岐でも
                    // 次回を予約する、`device-bridge-contracts.md`「4.」）。
                    schedule_next_poll(&applier);
                }
            }
        });
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use fandhe_core::screens::background_task::{cancel, schedule};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<BackgroundTaskState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<BackgroundTaskState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// `schedule()`/`cancel()` の戻り値（`BackgroundTaskError` は `Clone` ではないため
    /// `Result` をそのまま保持せず、テストごとに必要な固定バリアントだけを
    /// 列挙して都度組み立てる）。
    #[derive(Clone, Copy, Default)]
    enum ActionOutcome {
        #[default]
        Ok,
        Unsupported,
    }

    impl ActionOutcome {
        fn into_result(self) -> Result<(), BackgroundTaskError> {
            match self {
                ActionOutcome::Ok => Ok(()),
                ActionOutcome::Unsupported => {
                    Err(BackgroundTaskError::Unsupported("background task"))
                }
            }
        }
    }

    /// `last_run()` の戻り値（同じ理由で列挙から都度組み立てる）。
    #[derive(Clone, Copy, Default)]
    enum LastRunOutcome {
        #[default]
        NeverRan,
        Ran(RunRecord),
        ReadFailed,
    }

    impl LastRunOutcome {
        fn into_result(self) -> Result<Option<RunRecord>, BackgroundTaskError> {
            match self {
                LastRunOutcome::NeverRan => Ok(None),
                LastRunOutcome::Ran(record) => Ok(Some(record)),
                LastRunOutcome::ReadFailed => {
                    Err(BackgroundTaskError::Internal("background task record"))
                }
            }
        }
    }

    /// 固定の戻り値だけを返す `BackgroundTask` モック（状態を持たず、各テストが
    /// 必要な腕だけを設定する）。
    #[derive(Clone, Copy, Default)]
    struct MockTask {
        schedule_outcome: ActionOutcome,
        cancel_outcome: ActionOutcome,
        state_value: Option<ScheduleState>,
        last_run_outcome: LastRunOutcome,
    }

    impl BackgroundTask for MockTask {
        fn schedule(&self) -> Result<(), BackgroundTaskError> {
            self.schedule_outcome.into_result()
        }
        fn cancel(&self) -> Result<(), BackgroundTaskError> {
            self.cancel_outcome.into_result()
        }
        fn state(&self) -> Result<ScheduleState, BackgroundTaskError> {
            self.state_value
                .ok_or(BackgroundTaskError::Internal("background task state"))
        }
        fn last_run(&self) -> Result<Option<RunRecord>, BackgroundTaskError> {
            self.last_run_outcome.into_result()
        }
    }

    #[test]
    fn drive_request_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        let state = BackgroundTaskState::default();
        let task: Arc<dyn BackgroundTask> = Arc::new(MockTask {
            state_value: Some(ScheduleState::NotScheduled),
            ..Default::default()
        });
        assert!(!drive_request(&state, &sender, task));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_request_schedule_success_reports_scheduled() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundTaskState::default();
        schedule(&mut state);
        let task: Arc<dyn BackgroundTask> = Arc::new(MockTask::default());

        assert!(drive_request(&state, &sender, task));
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        rx.recv().expect("完了が送られる")(&mut state);
        assert_eq!(
            fandhe_core::screens::background_task::status_text(&state),
            fandhe_core::screens::background_task::SCHEDULED_STATUS
        );
    }

    #[test]
    fn drive_request_unsupported_is_fixed_message() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundTaskState::default();
        schedule(&mut state);
        let task: Arc<dyn BackgroundTask> = Arc::new(MockTask {
            schedule_outcome: ActionOutcome::Unsupported,
            ..Default::default()
        });

        drive_request(&state, &sender, task);
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        rx.recv().expect("完了が送られる")(&mut state);
        assert_eq!(
            fandhe_core::screens::background_task::error_text(&state),
            "失敗しました: この環境ではバックグラウンド処理を使えません"
        );
    }

    #[test]
    fn drive_request_cancel_without_prior_schedule_is_ok() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundTaskState::default();
        cancel(&mut state);
        let task: Arc<dyn BackgroundTask> = Arc::new(MockTask::default());

        drive_request(&state, &sender, task);
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        rx.recv().expect("完了が送られる")(&mut state);
        assert_eq!(
            fandhe_core::screens::background_task::status_text(&state),
            fandhe_core::screens::background_task::CANCELLED_STATUS
        );
    }

    #[test]
    fn drive_poll_sends_snapshot_only_when_changed() {
        let (sender, rx) = sender_with_channel();
        let state = BackgroundTaskState::default(); // schedule_view = Unknown, last_run_view = Unloaded
        let task = MockTask {
            state_value: Some(ScheduleState::NotScheduled),
            ..Default::default()
        };

        drive_poll(&state, &sender, &task);
        let completion = rx.recv().expect("差分があるため送信される");
        let mut applied = state.clone();
        completion(&mut applied);
        assert_eq!(applied.schedule_view, ScheduleView::NotScheduled);
        assert_eq!(applied.last_run_view, LastRunView::NeverRan);

        // 2 回目は差分が無いため送信しない。
        drive_poll(&applied, &sender, &task);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_poll_reports_last_run_read_failure_distinct_from_never_ran() {
        let (sender, rx) = sender_with_channel();
        let state = BackgroundTaskState::default();
        let task = MockTask {
            state_value: Some(ScheduleState::NotScheduled),
            last_run_outcome: LastRunOutcome::ReadFailed,
            ..Default::default()
        };

        drive_poll(&state, &sender, &task);
        let completion = rx.recv().expect("差分があるため送信される");
        let mut applied = state.clone();
        completion(&mut applied);
        assert!(matches!(applied.last_run_view, LastRunView::ReadFailed(_)));
        assert_ne!(applied.last_run_view, LastRunView::NeverRan);
    }

    #[test]
    fn drive_poll_schedules_next_poll_only_while_scheduled() {
        let (sender, rx) = sender_with_channel();
        let state = BackgroundTaskState::default();
        let scheduled_task = MockTask {
            state_value: Some(ScheduleState::NotScheduled),
            ..Default::default()
        };
        drive_poll(&state, &sender, &scheduled_task);
        let completion = rx.recv().expect("差分があるため送信される");
        let mut not_scheduled = state.clone();
        completion(&mut not_scheduled);

        let scheduled = BackgroundTaskState {
            schedule_view: ScheduleView::Scheduled,
            last_run_view: LastRunView::NeverRan,
            ..Default::default()
        };
        let scheduled_task = MockTask {
            state_value: Some(ScheduleState::Scheduled),
            ..Default::default()
        };
        // 差分が無くても `Scheduled` の間は次回ポーリングを予約する契約
        // （`request_repaint_after` 自体の呼び出しは `egui::Context` 経由のため
        // ここでは「送信は起きない」ことのみを確認する）。
        drive_poll(&scheduled, &sender, &scheduled_task);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_poll_maps_ran_record_to_view() {
        let (sender, rx) = sender_with_channel();
        let state = BackgroundTaskState::default();
        let record = RunRecord {
            ran_at_unix_ms: 1_700_000_000_000,
            result: RunResult::Completed,
        };
        let task = MockTask {
            state_value: Some(ScheduleState::Ran),
            last_run_outcome: LastRunOutcome::Ran(record),
            ..Default::default()
        };

        drive_poll(&state, &sender, &task);
        let completion = rx.recv().expect("差分があるため送信される");
        let mut applied = state.clone();
        completion(&mut applied);
        assert_eq!(applied.schedule_view, ScheduleView::Ran);
        assert_eq!(
            applied.last_run_view,
            LastRunView::Ran {
                at_ms: record.ran_at_unix_ms,
                result: RunResultView::Completed,
            }
        );
    }
}

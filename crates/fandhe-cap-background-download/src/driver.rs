//! Phase 11 の拡充ループ（親 #100、Issue #390）型サンプル「バックグラウンドダウンロード」の
//! effect ドライバ。`fandhe_core::screens::background_download`（端末依存ゼロ）のボタン要求を観測して
//! `crate::contract::BackgroundDownload` を呼び、`CompletionSender` 経由で結果を返す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる契約。`fandhe-cap-background-task` の `driver.rs` と同型）。
//!
//! # OS 実装の差し込み口
//!
//! [`implementation`] は全対象 OS の最終形。macOS は `apple_background_download`（本 issue）、iOS・Android・
//! Windows は各 `*_background_download.rs` の実装が返る。
//! Web は [`platform_background_download`] の wasm32 分岐が本 crate の `web.rs` の実装を返す（#1518 で `fandhe-web-dom` から移した）。
//! DOM 出力の画面は同名の wasm32 版 `background_download_effect`（`fandhe_platform_web::Applier` を受け取る）が動かす。
//! ネイティブ版の effect は `std::thread::spawn` を使うため wasm32 では外す（`contract` の「Web（wasm32）」）。
//!
//! # ポーリング
//!
//! 転送は OS が進めるため、`status()` を毎回読み、前回送った状態と差があるときだけ送る
//! （契約表 4。差が無いのに送ると無限再描画になる）。転送中と要求処理中は、送信を省いた分岐でも
//! `request_repaint_after` で次回を予約する。完了・取り消し・失敗の後は予約しない。

use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use crate::contract::{BackgroundDownload, DownloadStatus};
use crate::error::BackgroundDownloadError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::background_download::{
    Action, BackgroundDownloadState, Phase, apply_snapshot, finish_action, mark_in_flight,
    take_request,
};
use fandhe_core::screens::background_download::{DownloadView, UNSUPPORTED};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// ダウンロード元。既定はローカルの確認用サーバー（`serve-brotli.mjs` で
/// `fixtures/http_fetch` を 8787 で配る）。外部 URL は既定値に入れない。ビルド時の
/// `FANDHE_DOWNLOAD_URL` で差し替えられる（`http_fetch` と同じ方式）。信頼の境界は実行時の
/// `check_url`（`start` の冒頭）で守る。
#[cfg(not(target_arch = "wasm32"))]
const DOWNLOAD_URL: &str = match option_env!("FANDHE_DOWNLOAD_URL") {
    Some(url) => url,
    None => "http://127.0.0.1:8787/items.json",
};

/// 転送中・要求処理中に次回ポーリングを予約する間隔。
#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// `Unsupported` は固定文言へ畳み、それ以外は `Display` だけを渡す（A09）。
fn to_message(e: BackgroundDownloadError) -> String {
    match e {
        BackgroundDownloadError::Unsupported(_) => UNSUPPORTED.to_string(),
        other => other.to_string(),
    }
}

fn to_view(status: Result<DownloadStatus, BackgroundDownloadError>) -> DownloadView {
    match status {
        Ok(DownloadStatus::Idle) => DownloadView::Idle,
        Ok(DownloadStatus::Running { received, total }) => {
            DownloadView::Running { received, total }
        }
        Ok(DownloadStatus::Completed { bytes }) => DownloadView::Completed { bytes },
        Ok(DownloadStatus::Cancelled) => DownloadView::Cancelled,
        Ok(DownloadStatus::Failed(m)) => DownloadView::Failed(m),
        // 非対応は開始時に固定文言で出るので、開いた直後は未観測のままにする。
        Err(BackgroundDownloadError::Unsupported(_)) => DownloadView::Unknown,
        // 読み出しの失敗は未開始と区別する。
        Err(e) => DownloadView::ReadFailed(to_message(e)),
    }
}

/// 現在の OS 向け実装。初期化に失敗したらダミーの成功ではなく `Unsupported` に倒す。
pub fn platform_background_download() -> Arc<dyn BackgroundDownload> {
    static INSTANCE: OnceLock<Arc<dyn BackgroundDownload>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                match crate::apple::instance() {
                    Some(d) => d,
                    None => Arc::new(crate::contract::UnsupportedBackgroundDownload),
                }
            }
            #[cfg(target_os = "ios")]
            {
                crate::ios::implementation()
            }
            #[cfg(target_os = "android")]
            {
                crate::android::implementation()
            }
            #[cfg(target_os = "windows")]
            {
                crate::windows::implementation()
            }
            #[cfg(target_arch = "wasm32")]
            {
                Arc::new(crate::web::WebBackgroundDownload)
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "windows",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(crate::contract::UnsupportedBackgroundDownload)
            }
        })
        .clone()
}

/// 要求 1 件を処理して別スレッドで OS を呼び、完了を送る。要求が無ければ `false`。
///
/// `enumerating` が真の間は開始要求を渡さない（`false`）。`phase` が `Requested` のまま残るので
/// ボタンは出ず、`drive_poll` が列挙の完了までポーリングを続ける。起動時に走行中の転送を再接続する
/// 前に開始すると、既存の転送を置き換えてしまうため。開始の前には `status()` を SSOT として見て、
/// 転送中なら `start` を呼ばない。完了は `finish_action` と最新の転送状態を 1 つの closure で反映し、
/// 古い `view` が 1 フレーム描画されて二重開始できてしまう窓を作らない。
#[cfg(not(target_arch = "wasm32"))]
fn drive_request(
    state: &BackgroundDownloadState,
    sender: &CompletionSender<BackgroundDownloadState>,
    dl: Arc<dyn BackgroundDownload>,
    url: &'static str,
    enumerating: bool,
) -> bool {
    if enumerating && matches!(state.phase, Phase::Requested(Action::Start)) {
        return false;
    }
    let Some(request) = take_request(state) else {
        return false;
    };
    let _ = sender.send(Box::new(mark_in_flight));
    let generation = request.generation;
    let action = request.action;
    let sender = sender.clone();
    std::thread::spawn(move || {
        let result = match action {
            Action::Start if matches!(dl.status(), Ok(DownloadStatus::Running { .. })) => Ok(()),
            Action::Start => dl.start(url),
            Action::Cancel => dl.cancel(),
        }
        .map_err(to_message);
        let view = to_view(dl.status());
        let _ = sender.send(Box::new(move |s: &mut BackgroundDownloadState| {
            finish_action(s, generation, result);
            apply_snapshot(s, view);
        }));
    });
    true
}

/// 列挙待ちか。モジュールが存在する macOS（とテスト）でのみ Apple 側の判定を参照し、他 OS は常に false。
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn enumeration_pending() -> bool {
    // OS ごとの判定を cfg で足し合わせる（if で早期 return する形は、片方の OS だけが残ると clippy の needless_bool になる）。
    let mut pending = false;
    #[cfg(any(target_os = "macos", test))]
    {
        pending = pending || crate::apple::enumeration_pending();
    }
    #[cfg(any(target_os = "windows", test))]
    {
        pending = pending || crate::windows::enumeration_pending();
    }
    pending
}

/// 列挙待ちか（再接続モジュールが無い OS では常に false）。
#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32",
    test
)))]
fn enumeration_pending() -> bool {
    false
}

/// ポーリング 1 回分。差があるときだけ送り、転送中・処理中は次回を予約する。
#[cfg(not(target_arch = "wasm32"))]
fn drive_poll(
    state: &BackgroundDownloadState,
    sender: &CompletionSender<BackgroundDownloadState>,
    dl: &dyn BackgroundDownload,
) {
    let view = to_view(dl.status());
    // macOS は起動時の再接続（非同期）が終わるまで続ける。OS コールバックから再描画を起こせないため。
    let keep_polling = matches!(view, DownloadView::Running { .. })
        || state.phase != Phase::Idle
        || enumeration_pending();
    if view != state.view {
        let _ = sender.send(Box::new(move |s: &mut BackgroundDownloadState| {
            apply_snapshot(s, view);
        }));
    }
    if keep_polling {
        sender.request_repaint_after(POLL_INTERVAL);
    }
}

/// `registry.rs` の `effect` 区画から配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn background_download_effect(
    state: &BackgroundDownloadState,
    sender: &CompletionSender<BackgroundDownloadState>,
) {
    let dl = platform_background_download();
    #[cfg(target_os = "macos")]
    {
        // OS コールバック（列挙後の完了・失敗の引き受け）から egui を起こす経路。
        let wake = sender.clone();
        crate::apple::set_wake(move || {
            wake.request_repaint_after(Duration::ZERO);
        });
    }
    if drive_request(
        state,
        sender,
        dl.clone(),
        DOWNLOAD_URL,
        enumeration_pending(),
    ) {
        // 次フレームで進行を観測する。
        sender.request_repaint_after(POLL_INTERVAL);
        return;
    }
    drive_poll(state, sender, dl.as_ref());
}

/// ポーリングの結果を DOM へどう反映するか（[`apply_poll`] の戻り値）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, PartialEq, Eq)]
enum PollPatch {
    /// 状態が変わらない（世代違い・処理中・同じ値）。DOM に触れない。
    Same,
    /// 文だけが変わる。`p` を書き換える。
    Text,
    /// 転送中かどうかが変わり、「ダウンロード開始」が出入りする。全再構築して effect に観測させる。
    Rebuild,
}

/// ポーリングで読んだ転送状態を画面へ写す。読み出しを始めたときの世代と違う・処理中なら捨てる。
#[cfg(any(target_arch = "wasm32", test))]
fn apply_poll(
    s: &mut fandhe_core::screens::background_download::BackgroundDownloadState,
    generation: u64,
    view: DownloadView,
) -> PollPatch {
    use fandhe_core::screens::background_download::{Phase, apply_snapshot};
    if s.generation != generation || s.phase != Phase::Idle || s.view == view {
        return PollPatch::Same;
    }
    let running = |v: &DownloadView| matches!(v, DownloadView::Running { .. });
    let patch = if running(&s.view) == running(&view) {
        PollPatch::Text
    } else {
        PollPatch::Rebuild
    };
    apply_snapshot(s, view);
    patch
}

/// マウントごとの読み出しの関門。effect が最後に見た状態と、読み出し中かどうかを持つ。
/// タイマーは effect を通らずに読み出しを起こすため、操作中の判定もここで行う（#844）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Default)]
struct PollGate {
    /// 最後に見た状態が `Idle` ならその世代。操作中（`Requested`・`InFlight`）は `None`。
    idle_generation: Option<u64>,
    /// 読み出しが飛行中か。
    polling: bool,
}

#[cfg(any(target_arch = "wasm32", test))]
impl PollGate {
    /// effect が状態を見るたびに呼ぶ。phase と世代は全再構築を伴う更新でだけ変わるため、これで追える。
    fn observe(&mut self, s: &fandhe_core::screens::background_download::BackgroundDownloadState) {
        use fandhe_core::screens::background_download::Phase;
        self.idle_generation = (s.phase == Phase::Idle).then_some(s.generation);
    }

    /// 読み出しを始めてよければ起点の世代を返す。操作中・飛行中は始めない。
    fn begin(&mut self) -> Option<u64> {
        if self.polling {
            return None;
        }
        let generation = self.idle_generation?;
        self.polling = true;
        Some(generation)
    }

    /// 読み出しの終わり。起点の後に操作が挟まった（結果は捨てられる）なら `true` を返す。
    /// 飛行中に操作が済むと effect の読み出しは始まれないため、呼び出し側が読み直す。
    fn end(&mut self, started: u64) -> bool {
        self.polling = false;
        self.idle_generation != Some(started)
    }
}

/// DOM 出力の画面の `p`（説明・状態・失敗の 3 行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(
    s: &fandhe_core::screens::background_download::BackgroundDownloadState,
) -> Vec<String> {
    use fandhe_core::screens::background_download::{DESCRIPTION, format_status};
    vec![
        DESCRIPTION.to_string(),
        format_status(&s.view),
        s.error.clone(),
    ]
}

#[cfg(target_arch = "wasm32")]
pub use dom::background_download_effect;

#[cfg(target_arch = "wasm32")]
mod dom {
    //! DOM 出力の画面（wasm32）。`fandhe-web-dom` の `mount_with_effect` から呼ばれる（#1518 で `fandhe-web-dom` から移した。
    //! 挙動は移す前と同じ）。公開入口（`crate::web::WebBackgroundDownload`）とは表を共有せず、開始・取り消し・読み出しだけを
    //! `crate::web` から借りる。進行中の転送があれば開始しない（公開入口は置き換える）。
    //!
    //! マウントごとに読み出しの関門（`GATES`）と保留中のタイマー（`TIMERS`）を持ち、マウントの破棄で
    //! `fandhe_platform_web::on_mount_release` から [`release_mount`] が解く。タイマーと `Closure` は表から取り出してから
    //! 借用の外で `clearTimeout`・drop する。

    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_core::screens::background_download::{
        Action, BackgroundDownloadState, apply_snapshot, finish_action, mark_in_flight,
        take_request,
    };
    use fandhe_device::http::check_url;
    use fandhe_platform_web::{Applier, is_live, on_mount_release};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use web_sys::Window;

    use super::{PollGate, PollPatch, apply_poll, paragraphs, to_message, to_view};
    use crate::contract::DownloadStatus;
    use crate::error::BackgroundDownloadError;
    use crate::web::{do_cancel, do_start, do_status, is_supported, resolve_url};

    /// 取得先。`FANDHE_DOWNLOAD_URL`（ビルド時）で差し替える。既定は同一オリジンの
    /// `items.json`（`build-wasm-dom.sh` が dist へ置く 40 B の fixture）。外部 URL は入れない。
    const DOWNLOAD_URL: &str = match option_env!("FANDHE_DOWNLOAD_URL") {
        Some(u) => u,
        None => "items.json",
    };
    const POLL_INTERVAL_MS: i32 = 500;

    /// 保留中タイマーの `(handle, closure)`。
    type Timer = (i32, Closure<dyn FnMut()>);

    thread_local! {
        /// マウントごとの読み出しの関門（effect が最後に見た状態と飛行中か）。
        static GATES: RefCell<HashMap<u64, PollGate>> = RefCell::new(HashMap::new());
        /// マウントごとの保留中タイマー（破棄時に `clearTimeout` してから closure を drop する）。
        static TIMERS: RefCell<HashMap<u64, Timer>> =
            RefCell::new(HashMap::new());
    }

    /// 画面の開始。取得先は実行時にも検証する（ビルド時の差し替え値を含む、A02・A03）。
    /// 破棄済みマウントの操作は副作用を起こさず戻る（AGENTS.md の順序規約）。
    async fn start(w: Window, mount_id: u64) -> Result<(), BackgroundDownloadError> {
        if !is_supported(&w) {
            return Err(BackgroundDownloadError::Unsupported("background download"));
        }
        let abs = resolve_url(&w, DOWNLOAD_URL)
            .ok_or(BackgroundDownloadError::Internal("background download"))?;
        check_url(&abs)?;
        do_start(w, abs, move || is_live(mount_id), false).await
    }

    /// 保留中のタイマーを 1 本に保つ（古いものは止めてから closure を drop する）。
    fn schedule_next_poll(applier: &Applier<BackgroundDownloadState>) {
        let id = applier.mount_id();
        let Some(w) = web_sys::window() else { return };
        if !is_live(id) {
            return;
        }
        // 全再構築すると「取り消し」の click が成立しないため、effect を介さず読み出しを直接起こす（#844）。
        let a = applier.clone();
        let cb = Closure::wrap(Box::new(move || poll(&a)) as Box<dyn FnMut()>);
        let handle = w
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                POLL_INTERVAL_MS,
            )
            .unwrap_or(0);
        let old = TIMERS.with(|t| t.borrow_mut().insert(id, (handle, cb)));
        if let Some((h, _)) = old {
            w.clear_timeout_with_handle(h);
        }
    }

    /// マウント破棄時（`on_mount_release` から）にタイマーと飛行中記録を解放する。
    fn release_mount(mount_id: u64) {
        GATES.with(|g| {
            g.borrow_mut().remove(&mount_id);
        });
        if let Some((h, _cb)) = TIMERS.with(|t| t.borrow_mut().remove(&mount_id))
            && let Some(w) = web_sys::window()
        {
            w.clear_timeout_with_handle(h);
        }
    }

    /// `mount_with_effect` へ渡す effect（要求の処理とポーリング、`background_task_effect` と同型）。
    pub fn background_download_effect(
        state: &BackgroundDownloadState,
        applier: &Applier<BackgroundDownloadState>,
    ) {
        on_mount_release("background-download", release_mount);
        let mount_id = applier.mount_id();
        GATES.with(|g| g.borrow_mut().entry(mount_id).or_default().observe(state));

        if let Some(request) = take_request(state) {
            applier.apply(mark_in_flight);
            let (generation, action) = (request.generation, request.action);
            let applier = applier.clone();
            let Some(w) = web_sys::window() else {
                applier.apply(move |s| {
                    finish_action(
                        s,
                        generation,
                        Err(to_message(BackgroundDownloadError::Unsupported(""))),
                    )
                });
                return;
            };
            wasm_bindgen_futures::spawn_local(async move {
                let result = match action {
                    Action::Start => start(w.clone(), mount_id).await,
                    Action::Cancel => do_cancel(w.clone(), move || is_live(mount_id)).await,
                };
                // 完了の確定と直後の状態を 1 回の apply で反映する（古い view が 1 フレーム
                // 出て二重開始できる窓を作らない）。
                let view = to_view(do_status(&w).await);
                applier.apply(move |s| {
                    finish_action(s, generation, result.map_err(to_message));
                    apply_snapshot(s, view);
                });
            });
            return;
        }

        poll(applier);
    }

    /// 転送状態を 1 回読み、変わっていれば画面へ写す。転送中と読み出し失敗は次回を予約する（契約表 4）。
    /// 文だけが変わるときは全再構築せず `p` を書き換える（#844）。
    fn poll(applier: &Applier<BackgroundDownloadState>) {
        let mount_id = applier.mount_id();
        if !is_live(mount_id) {
            return;
        }
        let Some(w) = web_sys::window() else { return };
        let Some(started_generation) =
            GATES.with(|g| g.borrow_mut().get_mut(&mount_id).and_then(PollGate::begin))
        else {
            return;
        };
        let applier = applier.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let status = do_status(&w).await;
            let stale = GATES.with(|g| {
                g.borrow_mut()
                    .get_mut(&mount_id)
                    .is_some_and(|gate| gate.end(started_generation))
            });
            let keep_polling = matches!(
                status,
                Ok(DownloadStatus::Running { .. })
                    | Err(BackgroundDownloadError::Internal(_))
                    | Err(BackgroundDownloadError::Http(_))
            );
            let view = to_view(status);
            let patch = std::rc::Rc::new(std::cell::Cell::new(PollPatch::Same));
            let set = std::rc::Rc::clone(&patch);
            applier.apply_in_place(
                move |s| set.set(apply_poll(s, started_generation, view)),
                move |root, s| match patch.replace(PollPatch::Same) {
                    PollPatch::Same => true,
                    PollPatch::Text => fandhe_platform_web::patch_paragraphs(root, &paragraphs(s)),
                    PollPatch::Rebuild => false,
                },
            );
            if stale {
                poll(&applier);
            } else if keep_polling {
                schedule_next_poll(&applier);
            }
        });
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// 転送中の進捗の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    /// 転送中かどうかが変わる反映は全再構築へ倒し、世代違いは捨てる。
    #[test]
    fn progress_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::background_download::{
            BackgroundDownloadState, apply_snapshot, current_screen,
        };
        let running = |received| DownloadView::Running {
            received,
            total: Some(100),
        };
        let mut before = BackgroundDownloadState::default();
        apply_snapshot(&mut before, running(10));
        let g = before.generation;
        let mut after = before.clone();
        assert_eq!(apply_poll(&mut after, g, running(40)), PollPatch::Text);
        let texts = paragraphs(&after);
        let shown = render_headless(&current_screen(&before), &before);
        let mut patched = vec![shown[0].clone()];
        patched.extend(texts.iter().cloned());
        patched.extend(shown.into_iter().skip(1 + texts.len()));
        assert_eq!(render_headless(&current_screen(&after), &after), patched);

        assert_eq!(apply_poll(&mut after, g, running(40)), PollPatch::Same);
        assert_eq!(
            apply_poll(&mut after, g + 1, DownloadView::Idle),
            PollPatch::Same
        );
        assert_eq!(
            apply_poll(&mut after, g, DownloadView::Idle),
            PollPatch::Rebuild
        );
        assert_eq!(after.view, DownloadView::Idle);
    }

    /// 保留タイマー → 開始 → 古い終端状態が遅れて届く順でも、転送中の表示を上書きせず読み出しが続く（#844）。
    /// 操作中はタイマーからも読み出しを始めず、操作が挟まった読み出しの後は読み直す。
    #[test]
    fn timer_poll_waits_for_action_and_resumes() {
        use fandhe_core::screens::background_download::{
            BackgroundDownloadState, apply_snapshot, finish_action, mark_in_flight,
        };
        let running = DownloadView::Running {
            received: 0,
            total: Some(100),
        };
        // 読み出し失敗で次回を予約した状態から「開始」を押す（effect が Requested・InFlight を見る）。
        let mut s = BackgroundDownloadState::default();
        apply_snapshot(&mut s, DownloadView::ReadFailed("x".into()));
        let mut gate = PollGate::default();
        gate.observe(&s);
        start(&mut s);
        gate.observe(&s);
        mark_in_flight(&mut s);
        gate.observe(&s);
        // 保留タイマーが発火する（読めば操作前の終端状態が返る）。
        let timer = gate.begin();
        // 開始と直後の状態の反映が先に済み、effect が読み出しを試みる。
        let g = s.generation;
        finish_action(&mut s, g, Ok(()));
        apply_snapshot(&mut s, running.clone());
        gate.observe(&s);
        let after_action = gate.begin();
        // タイマーの読み出しが遅れて終わる。
        if let Some(started) = timer {
            gate.end(started);
            apply_poll(&mut s, started, DownloadView::Idle);
        }
        assert_eq!(s.view, running);
        assert!(after_action.is_some() || gate.begin().is_some());

        // 読み出しの飛行中に操作が済むと effect は始まれない。終わった読み出しが読み直しを求める。
        let mut gate = PollGate::default();
        gate.observe(&s);
        let started = gate.begin().expect("Idle なら始まる");
        s.view = DownloadView::ReadFailed("x".into());
        start(&mut s);
        gate.observe(&s);
        mark_in_flight(&mut s);
        gate.observe(&s);
        let g = s.generation;
        finish_action(&mut s, g, Ok(()));
        gate.observe(&s);
        assert_eq!(gate.begin(), None);
        assert!(gate.end(started));
        assert_eq!(gate.begin(), Some(g));
    }
    use fandhe_core::screens::background_download::{cancel, start};
    use fandhe_device::http::check_url;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    fn sender_with_channel() -> (
        CompletionSender<BackgroundDownloadState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<BackgroundDownloadState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        use fandhe_runtime::RepaintWaker;
        struct NoopWaker;
        impl RepaintWaker for NoopWaker {
            fn wake(&self) {}
            fn wake_after(&self, _delay: std::time::Duration) {}
        }
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    /// 結果を固定で返すモック。`unsupported` のとき 3 メソッドとも `Unsupported`。
    #[derive(Default)]
    struct Mock {
        unsupported: bool,
        status: Mutex<Option<DownloadStatus>>,
    }

    impl BackgroundDownload for Mock {
        fn start(&self, _url: &str) -> Result<(), BackgroundDownloadError> {
            if self.unsupported {
                Err(BackgroundDownloadError::Unsupported("background download"))
            } else {
                Ok(())
            }
        }
        fn cancel(&self) -> Result<(), BackgroundDownloadError> {
            self.start("")
        }
        fn status(&self) -> Result<DownloadStatus, BackgroundDownloadError> {
            self.status
                .lock()
                .expect("lock")
                .clone()
                .ok_or(BackgroundDownloadError::Internal(
                    "background download status",
                ))
        }
    }

    /// `start` の呼び出し回数を数えるモック。
    #[derive(Default)]
    struct Counting {
        starts: std::sync::atomic::AtomicUsize,
        status: Mutex<Option<DownloadStatus>>,
    }

    impl BackgroundDownload for Counting {
        fn start(&self, _url: &str) -> Result<(), BackgroundDownloadError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn cancel(&self) -> Result<(), BackgroundDownloadError> {
            Ok(())
        }
        fn status(&self) -> Result<DownloadStatus, BackgroundDownloadError> {
            if self.starts.load(Ordering::SeqCst) > 0 {
                return Ok(DownloadStatus::Running {
                    received: 0,
                    total: Some(10),
                });
            }
            Ok(self
                .status
                .lock()
                .expect("lock")
                .clone()
                .unwrap_or(DownloadStatus::Idle))
        }
    }

    #[test]
    fn start_is_held_while_enumerating() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundDownloadState::default();
        start(&mut state);
        let dl = Arc::new(Counting::default());
        assert!(!drive_request(&state, &sender, dl.clone(), "u", true));
        assert!(rx.try_recv().is_err());
        assert_eq!(state.phase, Phase::Requested(Action::Start));
        assert_eq!(dl.starts.load(Ordering::SeqCst), 0);
        // 取り消しは列挙待ちでも通る。
        let mut state = BackgroundDownloadState::default();
        cancel(&mut state);
        assert!(drive_request(&state, &sender, dl, "u", true));
    }

    #[test]
    fn running_download_is_not_restarted() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundDownloadState::default();
        start(&mut state);
        let dl = Arc::new(Counting {
            status: Mutex::new(Some(DownloadStatus::Running {
                received: 1,
                total: None,
            })),
            ..Default::default()
        });
        assert!(drive_request(&state, &sender, dl.clone(), "u", false));
        rx.recv().expect("in flight")(&mut state);
        rx.recv().expect("finish")(&mut state);
        assert_eq!(dl.starts.load(Ordering::SeqCst), 0);
        assert_eq!(state.error, "");
    }

    #[test]
    fn finish_sets_idle_phase_and_fresh_view_together() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundDownloadState::default();
        start(&mut state);
        // start 後だけ Running になるモック（start 前の status は Idle）。
        let dl = Arc::new(Counting::default());
        assert!(drive_request(&state, &sender, dl.clone(), "u", false));
        rx.recv().expect("in flight")(&mut state);
        rx.recv().expect("finish")(&mut state);
        assert_eq!(dl.starts.load(Ordering::SeqCst), 1);
        assert_eq!(state.phase, Phase::Idle);
        assert_eq!(
            state.view,
            DownloadView::Running {
                received: 0,
                total: Some(10)
            }
        );
    }

    #[test]
    fn default_url_passes_check_url() {
        assert!(check_url(DOWNLOAD_URL).is_ok());
    }

    #[test]
    fn drive_request_is_noop_without_request() {
        let (sender, rx) = sender_with_channel();
        let state = BackgroundDownloadState::default();
        assert!(!drive_request(
            &state,
            &sender,
            Arc::new(Mock::default()),
            "u",
            false
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn unsupported_start_becomes_fixed_error_not_success() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundDownloadState::default();
        start(&mut state);
        let dl = Arc::new(Mock {
            unsupported: true,
            ..Default::default()
        });
        assert!(drive_request(&state, &sender, dl, "u", false));
        rx.recv().expect("in flight")(&mut state);
        rx.recv().expect("finish")(&mut state);
        assert_eq!(state.error, format!("失敗しました: {UNSUPPORTED}"));
        assert_eq!(state.phase, Phase::Idle);
    }

    #[test]
    fn cancel_success_clears_error() {
        let (sender, rx) = sender_with_channel();
        let mut state = BackgroundDownloadState::default();
        cancel(&mut state);
        assert!(drive_request(
            &state,
            &sender,
            Arc::new(Mock::default()),
            "u",
            false
        ));
        rx.recv().expect("in flight")(&mut state);
        rx.recv().expect("finish")(&mut state);
        assert_eq!(state.error, "");
    }

    #[test]
    fn status_error_is_read_failed_not_idle() {
        assert!(matches!(
            to_view(Err(BackgroundDownloadError::Internal("x"))),
            DownloadView::ReadFailed(_)
        ));
        assert_eq!(
            to_view(Err(BackgroundDownloadError::Unsupported("x"))),
            DownloadView::Unknown
        );
    }

    #[test]
    fn poll_sends_only_on_change() {
        let (sender, rx) = sender_with_channel();
        let dl = Mock {
            status: Mutex::new(Some(DownloadStatus::Completed { bytes: 40 })),
            ..Default::default()
        };
        let mut state = BackgroundDownloadState::default();
        drive_poll(&state, &sender, &dl);
        rx.recv().expect("差分あり")(&mut state);
        assert_eq!(state.view, DownloadView::Completed { bytes: 40 });
        drive_poll(&state, &sender, &dl);
        assert!(rx.try_recv().is_err());
    }
}

//! Phase 11 型サンプル「動画の撮影」（親 #169、Issue #821）の effect ドライバ。
//! `fandhe_core::screens::video_capture_show`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::VideoCapturer` に撮影 UI の表示を依頼して、
//! OS 層から届く結果を `CompletionSender` 経由で画面へ返す（`fandhe-gallery` の `screens/registry.rs` の
//! `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//! 契約（結果の三値・数値表・守る範囲）の SSOT は `crate::contract`。
//!
//! # OS 別の分担（dispatch・bridge・本ファイルは #821 で最終形。後続の子はここを触らない）
//!
//! - iOS: `ios`（#822。`UIImagePickerController`）
//! - Android: `android`（#823。`ACTION_VIDEO_CAPTURE`）
//! - Web: `web`（#824、#1515 で `fandhe-web-dom` から移した）。`raw_platform` の wasm32 の腕が Web の実装を返し
//!   （外のアプリは [`platform_video_capture`] と [`take_capture_result`] をそのまま使う）、DOM 出力の画面用の同名の wasm32 版
//!   `video_capture_show_effect`（`fandhe_platform_web::Applier` を受け取る）が `web.rs` を使う。画面は bridge を使わない。ネイティブ版の
//!   effect は撮影パネルの経路とワーカーを使うため wasm32 では外す（`contract` の「Web（wasm32）」）
//! - macOS: `macos`（#1071。AppKit の撮影パネル + `AVCaptureMovieFileOutput`）
//! - Windows: `windows`（#1150。WinRT `MediaCapture` + アプリが組む撮影パネル）。
//!   Linux は対象外で `UnsupportedVideoCapturer` 固定（ダミーの成功実装へは倒さない）
//!
//! # 撮影パネル（Windows）の経路
//!
//! パネルの状態は OS を正にする。ワーカーが [`set_panel`] で bridge へ書いた状態を、`drive` が
//! 画面へ写す（`set_panel` の completion）。ボタンが立てた命令は `drive` が `forward`
//! （本番は `windows::panel_command`）で現在の要求 id とともにワーカーへ渡し、
//! 渡した後に命令を消す。消える前の次フレームで同じ命令が再転送されうるため、ワーカーが状態と
//! 照合して重複を捨てる。trait `VideoCapturer` は変えない（契約変更を避ける）
//!
//! # OS 層が呼ぶ受け口
//!
//! - [`try_begin_present`]: 撮影 UI を出す直前に呼ぶ。`false` なら出さない（古い要求・中断済み・
//!   提示済み）。`true` を返した要求だけが成功値（撮れた・取り消し）を返せる
//! - [`complete_from_os`]: 結果を 1 回だけ送る唯一の受け口。古い要求 id・重複は捨てられる
//!
//! # 期限を持たない理由
//!
//! 撮影は利用者の操作時間に依存するため、Rust 側で期限・タイマーを置かない（OS を正とする）。
//! OS から完了通知が届かない場合、画面は撮影中のままになる（`crate::contract` の
//! 守らない範囲）。
//!
//! # スレッド
//!
//! drive は UI スレッド（毎フレーム）、`try_begin_present` と `complete_from_os` は OS 層の
//! スレッドから呼ばれる。判定・`RequestSlot::deliver`・`active` の更新は同じロックの内側で行う。
//!
//! # 秘密値（契約表 8）
//!
//! 動画の中身・パス・OS のエラー文はログに出さない。失敗は理由の種別だけを持つ。

use std::sync::{Arc, Mutex, OnceLock};

use crate::contract::{
    MAX_DURATION_SECS, PanelOp, PanelState, VideoCaptureFailure, VideoCaptureOutcome, VideoCapturer,
};
use fandhe_core::screens::video_capture_show::VideoCaptureShowState;
use fandhe_core::screens::video_capture_show::{
    ClipOrigin, CoreFailure, CoreOutcome, PanelCommand, PanelPhase, Phase, ShownClip,
    clear_panel_command, finish_capture, mark_running, set_panel as set_screen_panel,
    take_panel_command, take_request,
};

use fandhe_runtime::CompletionSender;
use fandhe_runtime::request_slot::{POLL_INTERVAL, RequestSlot, poll_and_finish};

/// OS 層から届いて検査を終えた結果。
type Outcome = Result<VideoCaptureOutcome, VideoCaptureFailure>;

/// 現在のプラットフォームに応じた `VideoCapturer` 実装を返す（dispatch の最終形）。
///
/// 画面の状態型に依存しない入口で、フレームワークの外のアプリも契約を直接呼べる。
/// `capture(request_id, ..)` は渡した id で要求を bridge へ登録してから OS へ渡すため、撮影 UI が出る。
/// 結果は [`take_capture_result`] で 1 回だけ取り出す（取り出すまで次の要求は `Internal` で断る）。
pub fn platform_video_capture() -> Arc<dyn VideoCapturer> {
    register_teardown();
    Arc::new(Registering(raw_platform()))
}

/// 撮影の結果を取り出す。`request_id` が現在の要求で、結果が届いていれば 1 回だけ `Some`。
pub fn take_capture_result(
    request_id: u64,
) -> Option<Result<VideoCaptureOutcome, VideoCaptureFailure>> {
    register_teardown();
    bridge().slot.take_ready(request_id)
}

/// Windows の撮影パネルの状態（表示中の要求 `request_id` のときだけ `Some`）。
/// `platform_video_capture()` を直接使うアプリが、自前のパネルへ状態を写すための口。
/// 戻り値は本 crate の [`PanelState`] で、画面の状態型（`fandhe_core::screens`）に依存しない。
pub fn capture_panel(request_id: u64) -> Option<PanelState> {
    register_teardown();
    bridge()
        .panel()
        .filter(|(id, _)| *id == request_id)
        .and_then(|(_, p)| p)
}

/// 撮影パネルの命令（録画の開始・停止・取り消し）を `request_id` の要求へ渡す。Windows 以外は何もしない。
/// 命令は本 crate の [`PanelOp`] で、画面の状態型に依存しない。
pub fn send_panel_command(request_id: u64, command: PanelOp) {
    register_teardown();
    forward_panel_command(request_id, command);
}

/// 外部アプリ向け。呼び出し側の id を bridge へ登録してから内側の実装へ渡す。
struct Registering(Arc<dyn VideoCapturer>);

impl VideoCapturer for Registering {
    fn capture(&self, request_id: u64, max_duration_secs: u32) -> Result<(), VideoCaptureFailure> {
        // JNI の long で負数になる id は Android の `RequestTracker.NONE`（-1）と衝突し結果が捨てられるため、登録前に断る。
        if i64::try_from(request_id).is_err() {
            return Err(VideoCaptureFailure::Internal);
        }
        let b = bridge();
        if !b.try_begin_with(request_id) {
            return Err(VideoCaptureFailure::Internal);
        }
        let r = self.0.capture(request_id, max_duration_secs);
        if r.is_err() {
            // 同期失敗は Err で返すので、失敗を結果として残さず登録ごと取り消す（再試行を塞がない）。
            b.cancel(request_id);
        }
        r
    }
}

/// OS 実装そのもの（要求の登録は呼び出し側が行う）。
fn raw_platform() -> Arc<dyn VideoCapturer> {
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::web::implementation()
    }
    // Linux は対象外。
    #[cfg(not(any(
        target_os = "ios",
        target_os = "android",
        target_os = "macos",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    {
        Arc::new(crate::contract::UnsupportedVideoCapturer)
    }
}

/// 進行中の要求。
struct Active {
    request_id: u64,
    /// OS が撮影 UI を出し始めたことを `try_begin_present` で記録済みか。
    presenting: bool,
    /// OS 層が書いた撮影パネルの状態（Windows）。OS を正にして、画面へは `drive` が [`PanelPhase`] へ写して渡す。
    panel: Option<PanelState>,
}

/// 要求の追跡と表示開始の記録。テストが並列で干渉しないよう static から切り出して
/// 引数で渡す（`poll_and_finish` が `'static` を要るためスロットは leak）。
struct Bridge {
    slot: &'static RequestSlot<Outcome>,
    active: Mutex<Option<Active>>,
    /// 画面側の発送が登録した要求の id。slot に残る要求が画面自身のものか公開入口のものかの区別に使う。
    /// 取るときは必ず `active` のロックを先に取る（逆順にしない）。
    screen_request: Mutex<Option<u64>>,
}

/// 画面側の発送の結果。
enum ScreenBegin {
    /// 空きだったので登録した。この id で OS へ渡す。
    Begun(u64),
    /// 画面自身が発送済みの要求（結果の画面反映待ちを含む）が残っている。二重に発送しない。
    Ours,
    /// 公開入口の要求・結果が残っている。置き換えない。
    Busy,
}

impl Bridge {
    fn new() -> Self {
        Self {
            slot: Box::leak(Box::new(RequestSlot::new())),
            active: Mutex::new(None),
            screen_request: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Active>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 発送済み（OS 呼び出し中、または結果が画面へ未反映）の要求があるか。
    #[cfg(test)]
    fn has_pending(&self) -> bool {
        self.lock().is_some() || self.slot.snapshot().is_some()
    }

    /// 空きの確認と登録を同じロックで行う（外部アプリの直接呼び出し用）。占有中なら `false`。
    /// 呼び出し側の id は採番を追い越さない（`RequestSlot::begin_with` が進める）。
    fn try_begin_with(&self, request_id: u64) -> bool {
        let mut active = self.lock();
        if active.is_some() || self.slot.snapshot().is_some() {
            return false;
        }
        self.slot.begin_with(request_id);
        *self
            .screen_request
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *active = Some(Active {
            request_id,
            presenting: false,
            panel: None,
        });
        true
    }

    /// 同期失敗した要求の登録を、結果を残さず取り消す。
    fn cancel(&self, request_id: u64) {
        let mut active = self.lock();
        if active.as_ref().is_some_and(|a| a.request_id == request_id) {
            *active = None;
        }
        self.slot.clear(request_id);
    }

    /// 画面側の発送。空きの確認と登録を `active` のロックの内側で 1 回で行う（`try_begin_with` と同じ排他）。
    /// OS へ渡す前に呼び、即時の完了も照合できるようにする。
    fn try_begin_screen(&self) -> ScreenBegin {
        let mut active = self.lock();
        let mut screen = self
            .screen_request
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pending = self.slot.snapshot();
        if active.is_some() || pending.is_some() {
            return match pending {
                Some((id, _)) if *screen == Some(id) => ScreenBegin::Ours,
                _ => ScreenBegin::Busy,
            };
        }
        let request_id = self.slot.begin();
        *screen = Some(request_id);
        *active = Some(Active {
            request_id,
            presenting: false,
            panel: None,
        });
        ScreenBegin::Begun(request_id)
    }

    #[cfg(test)]
    fn begin(&self) -> u64 {
        match self.try_begin_screen() {
            ScreenBegin::Begun(id) => id,
            _ => panic!("テストは空きの bridge で呼ぶ"),
        }
    }

    /// 表示開始の記録。現在の要求で、未提示のときだけ `true`。
    #[allow(dead_code)] // iOS・Android 以外のビルドでは単体テストだけが呼ぶ。
    fn try_begin_present(&self, request_id: u64) -> bool {
        let mut active = self.lock();
        let Some(a) = active.as_mut().filter(|a| a.request_id == request_id) else {
            return false;
        };
        if a.presenting {
            return false;
        }
        a.presenting = true;
        true
    }

    /// 撮影パネルの状態を書く。現在の要求で、表示開始を記録済みのときだけ書く（古い id・表示前は捨てる）。
    #[allow(dead_code)] // Windows 以外のビルドでは単体テストだけが呼ぶ。
    fn set_panel(&self, request_id: u64, panel: Option<PanelState>) {
        let mut active = self.lock();
        if let Some(a) = active
            .as_mut()
            .filter(|a| a.request_id == request_id && a.presenting)
        {
            a.panel = panel;
        }
    }

    /// 表示中の要求 id と、その撮影パネルの状態。
    fn panel(&self) -> Option<(u64, Option<PanelState>)> {
        let active = self.lock();
        active
            .as_ref()
            .filter(|a| a.presenting)
            .map(|a| (a.request_id, a.panel))
    }

    /// OS 層からの唯一の結果の受け口。古い id・確定済みの完了は捨てる。
    fn complete_from_os(&self, request_id: u64, result: Outcome) {
        let mut active = self.lock();
        let Some(a) = active.as_ref().filter(|a| a.request_id == request_id) else {
            return;
        };
        // 表示開始を記録していない要求の成功値は嘘の成功になるため成功にしない。
        let result = match result {
            Ok(_) if !a.presenting => Err(VideoCaptureFailure::Internal),
            r => r,
        };
        self.slot.deliver(request_id, result);
        *active = None;
    }

    /// 画面の分の要求（[`Self::screen_request`]）だけを捨てる。公開入口の要求と結果は残す（画面の破棄で失わせない）。
    /// 撮影中なら `forward` で取り消しを渡してカメラを閉じさせ、遅れて届く完了は id 不一致で捨てられる。
    fn release_screen(&self, forward: fn(u64, PanelOp)) {
        let mut active = self.lock();
        let mut screen = self
            .screen_request
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(mine) = screen.take() else {
            return;
        };
        if active.as_ref().is_some_and(|a| a.request_id == mine) {
            forward(mine, PanelOp::Cancel);
            *active = None;
        }
        self.slot.clear(mine);
    }

    fn reset(&self) {
        let mut active = self.lock();
        *active = None;
        *self
            .screen_request
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.slot.reset();
    }
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

fn bridge() -> &'static Bridge {
    BRIDGE.get_or_init(Bridge::new)
}

/// OS 層が撮影 UI を出す直前に呼ぶ。`false` なら出さない（モジュール doc 参照）。
// OS 実装（iOS・Android・macOS・Windows・Web）だけが呼ぶ。
#[allow(dead_code)]
pub(crate) fn try_begin_present(request_id: u64) -> bool {
    bridge().try_begin_present(request_id)
}

/// OS 層が結果を 1 回だけ送る受け口（モジュール doc 参照）。
// iOS・Android 以外のビルドでは未使用（スタブ段階では #822・#823 が呼ぶ）。
#[allow(dead_code)]
pub(crate) fn complete_from_os(request_id: u64, result: Outcome) {
    bridge().complete_from_os(request_id, result);
}

/// OS 層が撮影パネルの状態を書く受け口（Windows。モジュール doc 参照）。
#[allow(dead_code)]
pub(crate) fn set_panel(request_id: u64, panel: Option<PanelState>) {
    bridge().set_panel(request_id, panel);
}

/// 本 crate の [`PanelState`] を画面の [`PanelPhase`] へ写す（網羅 `match`。バリアントの増減でコンパイルが止まる）。
/// 画面の型との写像は本モジュールの内側だけに置く（`consumer-app-structure.md` §8.1）。
fn panel_phase_from_state(state: PanelState) -> PanelPhase {
    match state {
        PanelState::Ready => PanelPhase::Ready,
        PanelState::Recording => PanelPhase::Recording,
        PanelState::Busy => PanelPhase::Busy,
    }
}

/// 画面の [`PanelCommand`] を本 crate の [`PanelOp`] へ写す（網羅 `match`）。
fn panel_op_from_command(command: PanelCommand) -> PanelOp {
    match command {
        PanelCommand::Start => PanelOp::Start,
        PanelCommand::Stop => PanelOp::Stop,
        PanelCommand::Cancel => PanelOp::Cancel,
    }
}

/// 画面の作り直し時に保留中の要求を破棄する。画面状態は `default()`（世代 0）に戻るため、
/// 保留が残ると次の要求が発送されず飲み込まれる。旧要求の遅延完了は id 不一致で捨てられる。
// Android の再生成経路（登録表（`fandhe_runtime::teardown`））から呼ばれる。
pub fn reset_pending_tracking() {
    if let Some(b) = BRIDGE.get() {
        b.reset();
    }
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）で画面の分の要求だけを捨てる。残すと取り出す画面の無い
/// 結果が slot を埋め、開き直した画面の最初の要求が発送されない。全部を捨てる [`reset_pending_tracking`] は再生成用。
/// Web の画面は bridge を使わず、マウントの解放が受け持つ。
fn release_screen() {
    if let Some(b) = BRIDGE.get() {
        b.release_screen(forward_panel_command);
    }
}

/// OS 層の失敗を画面の失敗種別へ写す。動画・OS の文言は渡さない。
fn to_core_failure(f: VideoCaptureFailure) -> CoreFailure {
    match f {
        VideoCaptureFailure::Unsupported => CoreFailure::Unsupported,
        VideoCaptureFailure::PermissionDenied => CoreFailure::PermissionDenied,
        VideoCaptureFailure::NoCameraApp => CoreFailure::NoCameraApp,
        VideoCaptureFailure::NotForeground => CoreFailure::NotForeground,
        VideoCaptureFailure::Interrupted => CoreFailure::Interrupted,
        VideoCaptureFailure::Empty => CoreFailure::Empty,
        VideoCaptureFailure::Unreadable => CoreFailure::Unreadable,
        VideoCaptureFailure::Internal => CoreFailure::Internal,
    }
}

/// 登録済みの要求を OS へ渡す。同期失敗はその場で確定する。
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn start_request(bridge: &Bridge, imp: &dyn VideoCapturer, request_id: u64) {
    if let Err(f) = imp.capture(request_id, MAX_DURATION_SECS) {
        bridge.complete_from_os(request_id, Err(f));
    }
}

/// 1 フレームぶんの処理。要求の発送・完了の画面反映を行う。wasm32 の画面は bridge を使わないため呼ばない。
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn drive(
    state: &VideoCaptureShowState,
    sender: &CompletionSender<VideoCaptureShowState>,
    imp: &Arc<dyn VideoCapturer>,
    bridge: &Bridge,
    forward: fn(u64, PanelOp),
) {
    if let Some(generation) = take_request(state) {
        match bridge.try_begin_screen() {
            // 画面自身の発送済み（`mark_running` の適用待ち）。二重に発送しない。
            ScreenBegin::Ours => {}
            ScreenBegin::Begun(request_id) => {
                let _ = sender.send(Box::new(mark_running));
                start_request(bridge, &**imp, request_id);
                sender.request_repaint_after(POLL_INTERVAL);
            }
            // 公開入口の要求・結果が残っているうちは置き換えず、画面へ busy の失敗を返す
            // （`Requested` のまま止まらないよう `Running` を経て確定する）。
            ScreenBegin::Busy => {
                let _ = sender.send(Box::new(move |s: &mut VideoCaptureShowState| {
                    // 同じ世代で積まれた先行の適用後に再要求されていたら、新しい要求を壊さない。
                    if s.generation != generation {
                        return;
                    }
                    mark_running(s);
                    finish_capture(s, generation, Err(CoreFailure::Internal));
                }));
                sender.request_repaint_after(POLL_INTERVAL);
            }
        }
        return;
    }
    if state.phase != Phase::Running {
        return;
    }
    let generation = state.generation;
    if let Some((g, cmd)) = take_panel_command(state) {
        // 現在の表示中の要求へ渡し、渡した命令を画面から消す。
        if let Some((id, _)) = bridge.panel() {
            forward(id, panel_op_from_command(cmd));
        }
        let _ = sender.send(Box::new(move |s: &mut VideoCaptureShowState| {
            clear_panel_command(s, g, cmd)
        }));
    }
    if let Some(panel) = bridge.panel().map(|(_, p)| p.map(panel_phase_from_state))
        && panel != state.panel
    {
        let _ = sender.send(Box::new(move |s: &mut VideoCaptureShowState| {
            set_screen_panel(s, generation, panel);
        }));
    }
    let slot = bridge.slot;
    let Some((pending_id, _)) = slot.snapshot() else {
        return;
    };
    poll_and_finish(
        slot,
        sender,
        |_| {},
        move |s: &mut VideoCaptureShowState, outcome: Outcome| {
            let applied = apply_outcome(s, generation, outcome, ClipOrigin::Recorded);
            // 反映できない完了（世代違い）は捨てる。残すと `slot` に完了が残ったままになり、
            // `try_begin_screen` が `Busy` を返し続けて以降の画面要求が発送されない。
            if !applied {
                slot.clear(pending_id);
            }
            applied
        },
    );
}

/// 完了を画面状態へ反映する。反映できなければ `false`（呼び出し側がスロットを片付ける）。
/// `origin` は iOS・Android・デスクトップが `Recorded`（OS・アプリの撮影 UI 経由）、Web が `Received`
/// （デスクトップのブラウザは `capture` を無視して既存のファイルを選ばせるため）。
fn apply_outcome(
    s: &mut VideoCaptureShowState,
    generation: u64,
    outcome: Outcome,
    origin: ClipOrigin,
) -> bool {
    let result = match outcome {
        Ok(VideoCaptureOutcome::Cancelled) => Ok(CoreOutcome::Cancelled),
        Ok(VideoCaptureOutcome::Captured(c)) => Ok(CoreOutcome::Captured(ShownClip {
            size_bytes: c.size_bytes(),
            duration_ms: c.duration_ms(),
            width: c.width(),
            height: c.height(),
            origin,
        })),
        Err(f) => Err(to_core_failure(f)),
    };
    finish_capture(s, generation, result)
}

/// `registry.rs` の `effect` 区画から `video_capture_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn video_capture_show_effect(
    state: &VideoCaptureShowState,
    sender: &CompletionSender<VideoCaptureShowState>,
) {
    register_teardown();
    static IMPL: OnceLock<Arc<dyn VideoCapturer>> = OnceLock::new();
    drive(
        state,
        sender,
        IMPL.get_or_init(raw_platform),
        bridge(),
        forward_panel_command,
    );
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect（`demo.rs` が渡す。#1515）。
/// 要求があれば撮影中へ進めて input を開き、確定を `finish_capture` で反映する。開けなければ `Unsupported`。
/// 開く・読む・検査は `web.rs`（画面の状態型に依存しない）、`ShownClip` への写しと状態遷移はここが持つ（§8.1）。
#[cfg(target_arch = "wasm32")]
pub fn video_capture_show_effect(
    state: &VideoCaptureShowState,
    applier: &fandhe_platform_web::Applier<VideoCaptureShowState>,
) {
    register_teardown();
    let Some(generation) = take_request(state) else {
        return;
    };
    applier.apply(mark_running);
    let done_applier = applier.clone();
    let opened = crate::web::capture_for_mount(applier.mount_id(), move |outcome| {
        done_applier.apply(move |s| {
            apply_outcome(s, generation, outcome, ClipOrigin::Received);
        });
    });
    if let Err(f) = opened {
        applier.apply(move |s| {
            apply_outcome(s, generation, Err(f), ClipOrigin::Received);
        });
    }
}

/// 撮影パネルの命令を OS 層へ渡す本番の転送先。Windows 以外にパネルは無い。
fn forward_panel_command(request_id: u64, command: PanelOp) {
    #[cfg(target_os = "windows")]
    crate::windows::panel_command(request_id, command);
    #[cfg(not(target_os = "windows"))]
    let _ = (request_id, command);
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("video-capture").on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{UnsupportedVideoCapturer, VideoClip};
    use fandhe_core::screens::video_capture_show::{
        MAX_DURATION_SECS as CORE_MAX_SECS, error_text, request_capture, status_text,
    };
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<VideoCaptureShowState>>;

    fn channel() -> (CompletionSender<VideoCaptureShowState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 起床しないだけの口（受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn new_bridge() -> &'static Bridge {
        Box::leak(Box::new(Bridge::new()))
    }

    fn no_forward(_: u64, _: PanelOp) {}

    static FORWARDED: Mutex<Vec<(u64, PanelOp)>> = Mutex::new(Vec::new());

    fn record_forward(id: u64, cmd: PanelOp) {
        FORWARDED.lock().unwrap().push((id, cmd));
    }

    fn clip() -> VideoClip {
        VideoClip::from_os(4096, Some(2500), 1920, 1080, 90).unwrap()
    }

    #[derive(Clone)]
    enum Mode {
        /// 同期で失敗を返す。
        Fail(VideoCaptureFailure),
        /// 何も起きない（OS が応答しない）。
        Silent,
        /// 表示を始め、動画を送る。
        PresentThenCapture,
        /// 表示を始め、取り消しを送る。
        PresentThenCancel,
        /// 表示を始めずに動画を送る（契約違反の OS）。
        CaptureWithoutPresent,
        /// 表示を始めずに取り消しを送る（契約違反の OS）。
        CancelWithoutPresent,
        /// 表示を始めて権限拒否を送る。
        PermissionDenied,
        /// 表示を始めずに中断を送る。
        Interrupt,
    }

    struct Fake {
        mode: Mode,
        calls: AtomicUsize,
        last_max: AtomicU32,
        bridge: &'static Bridge,
    }

    impl VideoCapturer for Fake {
        fn capture(
            &self,
            request_id: u64,
            max_duration_secs: u32,
        ) -> Result<(), VideoCaptureFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.last_max.store(max_duration_secs, Ordering::SeqCst);
            let b = self.bridge;
            match self.mode.clone() {
                Mode::Fail(f) => return Err(f),
                Mode::Silent => {}
                Mode::PresentThenCapture => {
                    std::thread::spawn(move || {
                        if b.try_begin_present(request_id) {
                            b.complete_from_os(
                                request_id,
                                Ok(VideoCaptureOutcome::Captured(clip())),
                            );
                        }
                    });
                }
                Mode::PresentThenCancel => {
                    std::thread::spawn(move || {
                        if b.try_begin_present(request_id) {
                            b.complete_from_os(request_id, Ok(VideoCaptureOutcome::Cancelled));
                        }
                    });
                }
                Mode::CaptureWithoutPresent => {
                    b.complete_from_os(request_id, Ok(VideoCaptureOutcome::Captured(clip())));
                }
                Mode::CancelWithoutPresent => {
                    b.complete_from_os(request_id, Ok(VideoCaptureOutcome::Cancelled));
                }
                Mode::PermissionDenied => {
                    std::thread::spawn(move || {
                        if b.try_begin_present(request_id) {
                            b.complete_from_os(
                                request_id,
                                Err(VideoCaptureFailure::PermissionDenied),
                            );
                        }
                    });
                }
                Mode::Interrupt => {
                    b.complete_from_os(request_id, Err(VideoCaptureFailure::Interrupted));
                }
            }
            Ok(())
        }
    }

    fn fake(mode: Mode, bridge: &'static Bridge) -> Arc<Fake> {
        Arc::new(Fake {
            mode,
            calls: AtomicUsize::new(0),
            last_max: AtomicU32::new(0),
            bridge,
        })
    }

    /// フレームを回して届いた完了を適用する。`Idle` に戻るか 5 秒で打ち切る。
    fn pump(
        state: &mut VideoCaptureShowState,
        sender: &CompletionSender<VideoCaptureShowState>,
        rx: &Rx,
        imp: &Arc<dyn VideoCapturer>,
        bridge: &Bridge,
    ) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            drive(state, sender, imp, bridge, no_forward);
            while let Ok(c) = rx.try_recv() {
                c(state);
            }
            if state.phase == Phase::Idle || Instant::now() > end {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn run(mode: Mode) -> (VideoCaptureShowState, Arc<Fake>) {
        let bridge = new_bridge();
        let f = fake(mode, bridge);
        let imp: Arc<dyn VideoCapturer> = f.clone();
        let (sender, rx) = channel();
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        (state, f)
    }

    #[test]
    fn no_request_does_nothing() {
        let bridge = new_bridge();
        let imp: Arc<dyn VideoCapturer> = fake(Mode::Silent, bridge);
        let (sender, rx) = channel();
        drive(
            &VideoCaptureShowState::default(),
            &sender,
            &imp,
            bridge,
            no_forward,
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn unsupported_impl_is_unsupported_not_success() {
        let bridge = new_bridge();
        let imp: Arc<dyn VideoCapturer> = Arc::new(UnsupportedVideoCapturer);
        let (sender, rx) = channel();
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Err(CoreFailure::Unsupported)));
    }

    #[test]
    fn fallback_platform_is_unsupported_off_supported_os() {
        #[cfg(not(any(
            target_os = "ios",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        )))]
        assert_eq!(
            raw_platform().capture(1, MAX_DURATION_SECS),
            Err(VideoCaptureFailure::Unsupported)
        );
    }

    #[test]
    fn captured_is_reported_with_metadata() {
        let (s, f) = run(Mode::PresentThenCapture);
        let Some(Ok(CoreOutcome::Captured(c))) = &s.result else {
            panic!("{:?}", s.result);
        };
        assert_eq!(
            (c.size_bytes, c.duration_ms, c.width, c.height, c.origin),
            (4096, Some(2500), 1080, 1920, ClipOrigin::Recorded)
        );
        assert!(status_text(&s).starts_with("撮った動画"));
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn driver_passes_the_shared_max_duration() {
        let (_, f) = run(Mode::PresentThenCancel);
        assert_eq!(f.last_max.load(Ordering::SeqCst), MAX_DURATION_SECS);
        assert_eq!(MAX_DURATION_SECS, CORE_MAX_SECS);
    }

    #[test]
    fn permission_denied_is_a_failure() {
        let (s, _) = run(Mode::PermissionDenied);
        assert_eq!(s.result, Some(Err(CoreFailure::PermissionDenied)));
        assert_ne!(error_text(&s), "");
    }

    #[test]
    fn cancel_is_not_a_failure() {
        let (s, _) = run(Mode::PresentThenCancel);
        assert_eq!(s.result, Some(Ok(CoreOutcome::Cancelled)));
        assert_eq!(error_text(&s), "");
    }

    #[test]
    fn sync_failures_are_reported() {
        for (f, expect) in [
            (
                VideoCaptureFailure::NotForeground,
                CoreFailure::NotForeground,
            ),
            (VideoCaptureFailure::NoCameraApp, CoreFailure::NoCameraApp),
            (VideoCaptureFailure::Unsupported, CoreFailure::Unsupported),
            (VideoCaptureFailure::Internal, CoreFailure::Internal),
        ] {
            let (s, _) = run(Mode::Fail(f));
            assert_eq!(s.result, Some(Err(expect)));
        }
    }

    #[test]
    fn interrupted_is_a_failure() {
        let (s, _) = run(Mode::Interrupt);
        assert_eq!(s.result, Some(Err(CoreFailure::Interrupted)));
    }

    #[test]
    fn success_values_without_present_are_internal() {
        for mode in [Mode::CaptureWithoutPresent, Mode::CancelWithoutPresent] {
            let (s, _) = run(mode);
            assert_eq!(s.result, Some(Err(CoreFailure::Internal)));
        }
    }

    #[test]
    fn registering_rejects_ids_that_are_negative_as_jni_long() {
        let imp: Arc<dyn VideoCapturer> = fake(Mode::Silent, new_bridge());
        let r = Registering(imp);
        assert_eq!(r.capture(u64::MAX, 30), Err(VideoCaptureFailure::Internal));
    }

    #[test]
    fn stale_request_id_is_dropped_and_duplicates_first_wins() {
        let bridge = new_bridge();
        let id = bridge.begin();
        assert!(bridge.try_begin_present(id));
        bridge.complete_from_os(id + 1, Err(VideoCaptureFailure::Empty));
        assert!(matches!(bridge.slot.snapshot(), Some((i, None)) if i == id));
        bridge.complete_from_os(id, Ok(VideoCaptureOutcome::Cancelled));
        bridge.complete_from_os(id, Err(VideoCaptureFailure::Internal));
        assert!(matches!(
            bridge.slot.snapshot(),
            Some((i, Some(Ok(VideoCaptureOutcome::Cancelled)))) if i == id
        ));
        bridge.reset();
        let id2 = bridge.begin();
        assert!(bridge.try_begin_present(id2));
        assert!(!bridge.try_begin_present(id2));
    }

    /// 表示中の要求を作って画面を `Running` まで進める。
    fn presenting_screen(
        bridge: &'static Bridge,
    ) -> (
        VideoCaptureShowState,
        CompletionSender<VideoCaptureShowState>,
        Rx,
        Arc<dyn VideoCapturer>,
        u64,
    ) {
        let imp: Arc<dyn VideoCapturer> = fake(Mode::Silent, bridge);
        let (sender, rx) = channel();
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        drive(&state, &sender, &imp, bridge, no_forward);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        let id = bridge.slot.snapshot().unwrap().0;
        assert!(bridge.try_begin_present(id));
        (state, sender, rx, imp, id)
    }

    #[test]
    fn panel_state_is_mirrored_to_screen_and_stale_or_early_writes_dropped() {
        let bridge = new_bridge();
        let id = bridge.begin();
        // 表示前の書き込みは捨てる
        bridge.set_panel(id, Some(PanelState::Ready));
        assert_eq!(bridge.panel(), None);
        assert!(bridge.try_begin_present(id));
        // 古い id は捨てる
        bridge.set_panel(id + 1, Some(PanelState::Ready));
        assert_eq!(bridge.panel(), Some((id, None)));
        bridge.set_panel(id, Some(PanelState::Ready));

        let bridge = new_bridge();
        let (mut state, sender, rx, imp, id) = presenting_screen(bridge);
        bridge.set_panel(id, Some(PanelState::Recording));
        drive(&state, &sender, &imp, bridge, no_forward);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state.panel, Some(PanelPhase::Recording));
    }

    #[test]
    fn panel_command_is_forwarded_with_current_id_and_cleared() {
        let bridge = new_bridge();
        let (mut state, sender, rx, imp, id) = presenting_screen(bridge);
        bridge.set_panel(id, Some(PanelState::Ready));
        drive(&state, &sender, &imp, bridge, no_forward);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        fandhe_core::screens::video_capture_show::press_start(&mut state);
        assert!(state.panel_command.is_some());
        FORWARDED.lock().unwrap().clear();
        drive(&state, &sender, &imp, bridge, record_forward);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(*FORWARDED.lock().unwrap(), vec![(id, PanelOp::Start)]);
        assert_eq!(state.panel_command, None);
    }

    #[test]
    fn cancel_during_panel_is_cancelled_not_failure() {
        let bridge = new_bridge();
        let (mut state, sender, rx, imp, id) = presenting_screen(bridge);
        bridge.set_panel(id, Some(PanelState::Ready));
        bridge.complete_from_os(id, Ok(VideoCaptureOutcome::Cancelled));
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Ok(CoreOutcome::Cancelled)));
        assert_eq!(state.panel, None);
    }

    #[test]
    fn stale_generation_completion_is_ignored() {
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        mark_running(&mut state);
        assert!(!finish_capture(&mut state, 99, Ok(CoreOutcome::Cancelled)));
        assert_eq!(state.phase, Phase::Running);
    }

    #[test]
    fn double_drive_before_mark_applied_captures_once() {
        let bridge = new_bridge();
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn VideoCapturer> = f.clone();
        let (sender, rx) = channel();
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        drive(&state, &sender, &imp, bridge, no_forward);
        drive(&state, &sender, &imp, bridge, no_forward);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        let mut n = 0;
        while rx.try_recv().is_ok() {
            n += 1;
        }
        assert_eq!(n, 1, "mark_running は 1 件のみ");
    }

    #[test]
    fn mismatched_generation_completion_clears_slot_and_unblocks_dispatch() {
        let bridge = new_bridge();
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn VideoCapturer> = f.clone();
        let (sender, rx) = channel();
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        drive(&state, &sender, &imp, bridge, no_forward);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        let id = bridge.slot.snapshot().unwrap().0;
        assert!(bridge.try_begin_present(id));
        bridge.complete_from_os(id, Ok(VideoCaptureOutcome::Cancelled));
        // 世代がずれた画面（再生成など）へ完了が届く。
        state.generation += 1;
        drive(&state, &sender, &imp, bridge, no_forward);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert!(
            bridge.slot.snapshot().is_none(),
            "不一致でもスロットを片付ける"
        );
        assert!(!bridge.has_pending());
        // 次の要求が発送される。
        let mut fresh = VideoCaptureShowState::default();
        request_capture(&mut fresh);
        drive(&fresh, &sender, &imp, bridge, no_forward);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn try_begin_with_is_exclusive_and_cancel_frees_it() {
        let bridge = new_bridge();
        assert!(bridge.try_begin_with(5));
        assert!(!bridge.try_begin_with(6));
        bridge.cancel(5);
        assert!(!bridge.has_pending());
        assert!(bridge.try_begin_with(7));
        assert_eq!(bridge.slot.snapshot().map(|s| s.0), Some(7));
    }

    /// 公開入口が枠を使用中に画面が発送しても、外部の登録は残り、画面へは busy の失敗が届く。
    #[test]
    fn busy_slot_keeps_external_request_and_fails_screen() {
        let bridge = new_bridge();
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn VideoCapturer> = f.clone();
        let (sender, rx) = channel();
        assert!(bridge.try_begin_with(42));
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Err(CoreFailure::Internal)));
        assert_eq!(f.calls.load(Ordering::SeqCst), 0, "OS へは渡さない");
        assert_eq!(bridge.slot.snapshot().map(|s| s.0), Some(42));
        assert!(bridge.lock().as_ref().is_some_and(|a| a.request_id == 42));
    }

    /// busy の失敗を積んだ後に再要求された新しい世代を、遅れて届いた同世代の 2 つ目の適用が `Running` にしない。
    #[test]
    fn stale_busy_closure_does_not_run_new_generation() {
        let bridge = new_bridge();
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn VideoCapturer> = f.clone();
        let (sender, rx) = channel();
        assert!(bridge.try_begin_with(42));
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        drive(&state, &sender, &imp, bridge, no_forward);
        drive(&state, &sender, &imp, bridge, no_forward);
        let mut closures: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(closures.len(), 2);
        let second = closures.pop().unwrap();
        (closures.pop().unwrap())(&mut state);
        assert_eq!(state.phase, Phase::Idle);
        request_capture(&mut state);
        second(&mut state);
        assert_eq!(state.phase, Phase::Requested);
    }

    #[test]
    fn reset_drops_old_completion_and_allows_next_dispatch() {
        let bridge = new_bridge();
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn VideoCapturer> = f.clone();
        let (sender, rx) = channel();
        let mut state = VideoCaptureShowState::default();
        request_capture(&mut state);
        drive(&state, &sender, &imp, bridge, no_forward);
        let old_id = bridge.slot.snapshot().unwrap().0;
        bridge.reset();
        bridge.complete_from_os(old_id, Ok(VideoCaptureOutcome::Cancelled));
        assert!(bridge.slot.snapshot().is_none());
        let mut fresh = VideoCaptureShowState::default();
        request_capture(&mut fresh);
        while rx.try_recv().is_ok() {}
        drive(&fresh, &sender, &imp, bridge, no_forward);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn interrupted_before_present_is_reported_and_blocks_later_present() {
        let (s, _) = run(Mode::Interrupt);
        assert_eq!(s.result, Some(Err(CoreFailure::Interrupted)));
        // 確定済みの要求は提示できない。
        assert!(!bridge_is_unusable_after_complete());
    }

    fn bridge_is_unusable_after_complete() -> bool {
        let bridge = new_bridge();
        let id = bridge.begin();
        bridge.complete_from_os(id, Err(VideoCaptureFailure::Interrupted));
        bridge.try_begin_present(id)
    }

    /// 画面の型と OS 層の型の写像が 1 対 1 で対応する（片側へ値を足したときの取りこぼし防止）。
    #[test]
    fn panel_type_mapping_is_one_to_one() {
        let states = [PanelState::Ready, PanelState::Recording, PanelState::Busy];
        let phases = [PanelPhase::Ready, PanelPhase::Recording, PanelPhase::Busy];
        for (s, p) in states.into_iter().zip(phases) {
            assert_eq!(panel_phase_from_state(s), p);
        }
        let commands = [
            PanelCommand::Start,
            PanelCommand::Stop,
            PanelCommand::Cancel,
        ];
        let ops = [PanelOp::Start, PanelOp::Stop, PanelOp::Cancel];
        for (c, o) in commands.into_iter().zip(ops) {
            assert_eq!(panel_op_from_command(c), o);
        }
    }

    #[test]
    fn apply_outcome_keeps_origin_and_three_values() {
        let running = || {
            let mut s = VideoCaptureShowState::default();
            fandhe_core::screens::video_capture_show::request_capture(&mut s);
            mark_running(&mut s);
            let g = s.generation;
            (s, g)
        };
        let clip = VideoClip::from_os(10, Some(1000), 2, 3, 0).unwrap();
        let (mut s, g) = running();
        assert!(apply_outcome(
            &mut s,
            g,
            Ok(VideoCaptureOutcome::Captured(clip)),
            ClipOrigin::Received
        ));
        assert!(
            matches!(&s.result, Some(Ok(CoreOutcome::Captured(c))) if c.origin == ClipOrigin::Received && (c.width, c.height) == (2, 3))
        );
        let (mut s, g) = running();
        assert!(apply_outcome(
            &mut s,
            g,
            Ok(VideoCaptureOutcome::Cancelled),
            ClipOrigin::Received
        ));
        assert_eq!(s.result, Some(Ok(CoreOutcome::Cancelled)));
        let (mut s, g) = running();
        assert!(apply_outcome(
            &mut s,
            g,
            Err(VideoCaptureFailure::Unsupported),
            ClipOrigin::Received
        ));
        assert_eq!(s.result, Some(Err(CoreFailure::Unsupported)));
        // 古い世代は反映しない。
        let (mut s, g) = running();
        assert!(!apply_outcome(
            &mut s,
            g + 1,
            Ok(VideoCaptureOutcome::Cancelled),
            ClipOrigin::Received
        ));
        assert_eq!(s.result, None);
    }

    /// 画面の破棄は自分の撮影だけを取り消して外し、公開入口の要求は残す（全部を捨てる `reset` だと公開入口の結果が届かない）。
    #[test]
    fn screen_release_cancels_own_capture_and_keeps_public() {
        static SENT: Mutex<Vec<(u64, PanelOp)>> = Mutex::new(Vec::new());
        fn record(id: u64, cmd: PanelOp) {
            SENT.lock().unwrap().push((id, cmd));
        }
        let bridge = new_bridge();
        let screen = bridge.begin();
        bridge.release_screen(record);
        assert_eq!(*SENT.lock().unwrap(), vec![(screen, PanelOp::Cancel)]);
        assert!(!bridge.has_pending());

        assert!(bridge.try_begin_with(1000));
        bridge.release_screen(record);
        assert!(bridge.try_begin_present(1000));
        bridge.complete_from_os(1000, Ok(VideoCaptureOutcome::Cancelled));
        assert!(matches!(
            bridge.slot.take_ready(1000),
            Some(Ok(VideoCaptureOutcome::Cancelled))
        ));
        assert_eq!(
            SENT.lock().unwrap().len(),
            1,
            "公開入口の撮影は取り消さない"
        );
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が画面の分を空ける（#1741）。[`BRIDGE`] を触るのはこの試験だけ。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        let id = bridge().begin();
        bridge().complete_from_os(id, Err(VideoCaptureFailure::Internal));
        fandhe_runtime::teardown::run_screen_drop();
        assert!(!bridge().has_pending());
    }
}

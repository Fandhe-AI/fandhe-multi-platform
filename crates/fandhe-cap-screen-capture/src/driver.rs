//! Phase 11 の拡充ループ（親 #1135、Issue #1335）: 画面の録画・キャプチャの effect ドライバ。
//! `fandhe_core::screens::screen_capture`（端末依存ゼロ）の要求を観測し、OS の録画エンジン
//! （`crate::contract::ScreenCapturer`）へ依頼して、結果を状態機械へ書き戻す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から呼ばれる、`app::EffectFn` 参照）。
//! 契約（三値・守る範囲）の SSOT は `fandhe_cap_screen_capture` のモジュール doc。
//!
//! # 4 OS は pull 型、それ以外は同期
//!
//! 同意 UI と録画完了が非同期に届くため、macOS / iOS / Android / Windows は `mic_record` と
//! 同じ pull 型（`bridge` = `RequestSlot` の facade、`poll_and_finish` で反映）。
//! Web（wasm32）も同じ slot に結果を届けるが、毎フレームの poll が無いため、画面は届いた知らせで受け取る（下の「Web（wasm32）」）。
//! それ以外（Linux 等）は `UnsupportedScreenCapturer` を同期で呼ぶ `drive` だけ。
//!
//! # OS 別の置き場（後続の子はここの dispatch を触らない）
//!
//! - macOS: 本 crate の `apple.rs` + `apple/fandhe_apple_screen_capture.m`（#1335、実装済み）
//! - iOS: 本 crate の `apple.rs` + `apple/fandhe_apple_screen_capture.m` の ReplayKit 側（#1336、実装済み）
//! - Android: 本 crate の `android.rs` + `ScreenCaptureHelper.java` / `ScreenCaptureService.java`（#1337、実装済み）
//! - Windows: 本 crate の `windows.rs`（Issue #26、`Windows.Graphics.Capture` + `MediaTranscoder`、実装済み）
//! - Web: 本 crate の `web.rs`（`getDisplayMedia` + `MediaRecorder`、#1513 で `fandhe-web-dom` から移した。下の「Web（wasm32）」）
//!
//! # Web（wasm32）
//!
//! `platform_screen_capture()` の wasm32 分岐が Web のエンジン（本 crate の `web.rs`、`getDisplayMedia`）を返し、
//! 公開入口の `begin_capture` / `poll_capture` / `abandon_capture` の wasm32 分岐と、DOM 出力の画面用の同名の wasm32 版
//! `screen_capture_effect`（`fandhe_platform_web::Applier` を受け取る）がそれを使う。両者はネイティブと同じく `bridge` の slot 1 つと
//! 画面共有のストリーム 1 つを共有し、進行中は他方が busy。ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を使うため
//! wasm32 では外す（`contract` の「Web（wasm32）」）。画面の結果は、エンジンが slot へ届けた直後の知らせで受け取って書き戻す。
//!
//! 結果コード表（ネイティブ → `error_from_code`）は `.m` ファイル冒頭と同じ。

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
use std::time::Instant;

use crate::contract::ScreenCapturer;
use crate::error::ScreenCaptureError;
use fandhe_core::screens::screen_capture::{CaptureOutcome, CaptureSummary};
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
use fandhe_core::screens::screen_capture::{
    CapturePhase, MAX_CAPTURE_MS, ScreenCaptureState, finish_capture, mark_recording,
    mark_stopping, take_start_request, take_stop_request, tick,
};
#[cfg(target_arch = "wasm32")]
use fandhe_core::screens::screen_capture::{
    ScreenCaptureState, finish_capture, mark_recording, mark_stopping, take_start_request,
    take_stop_request, tick,
};
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
)))]
use fandhe_core::screens::screen_capture::{
    ScreenCaptureState, finish_capture, mark_recording, take_start_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// ネイティブ → [`ScreenCaptureError`] の写像（SSOT。`.m` / 将来の Java / Web も同じ表）。
///
/// | code | 意味 | 写像 |
/// |---|---|---|
/// | 1 | 権限拒否（TCC） | `PermissionDenied` |
/// | 3 | 二重開始 | `Internal("screen_capture busy")` |
/// | 4 | 同意中に停止（キャンセル） | `Cancelled` |
/// | 5 | ライフサイクル破棄 | `Internal("screen_capture interrupted")` |
/// | 6 | API が無い（macOS 15 未満・iOS の `isAvailable == false`） | `Unsupported` |
/// | 他 | 内部エラー | `Internal("screen_capture")` |
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn error_from_code(code: i32) -> ScreenCaptureError {
    match code {
        1 => ScreenCaptureError::PermissionDenied,
        3 => ScreenCaptureError::Internal("screen_capture"),
        4 => ScreenCaptureError::Cancelled,
        5 => ScreenCaptureError::Internal("screen_capture"),
        6 => ScreenCaptureError::Unsupported,
        _ => ScreenCaptureError::Internal("screen_capture"),
    }
}

/// Windows の `HRESULT` → [`ScreenCaptureError`] の写像。`E_ACCESSDENIED` だけ権限拒否、
/// それ以外は `stage` の固定ラベルで `Internal` に畳む（生の HRESULT は出さない、
/// security.md A09）。Windows 限定モジュールから呼ばれるが、ホストの `cargo test` で
/// 固定するため `cfg` は付けない（`mic_record::error_from_hresult` と同じ方針）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn error_from_hresult(code: i32, stage: &'static str) -> ScreenCaptureError {
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
    if code == E_ACCESSDENIED {
        ScreenCaptureError::PermissionDenied
    } else {
        ScreenCaptureError::Internal(stage)
    }
}

/// 録画対象のサイズ → H.264 エンコーダへ渡す偶数サイズ。0 以下は `Internal`、
/// 奇数は 1 つ切り下げる（4:2:0 は幅・高さが偶数でないと受け付けない）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn even_capture_size(width: i32, height: i32) -> Result<(u32, u32), ScreenCaptureError> {
    let (w, h) = (width & !1, height & !1);
    if w <= 0 || h <= 0 {
        return Err(ScreenCaptureError::Internal("screen_capture"));
    }
    Ok((w as u32, h as u32))
}

/// OS からの結果 → 状態機械へ渡す形。キャンセルと非対応は失敗文言に畳まない
/// （`ScreenCaptureError` の内部構造は画面へ出さない、security.md A09）。
fn to_outcome(
    result: Result<crate::contract::CaptureResult, ScreenCaptureError>,
) -> Result<CaptureOutcome, String> {
    match result {
        Ok(r) => Ok(CaptureOutcome::Captured(CaptureSummary {
            size_bytes: r.size_bytes,
            mime: r.mime,
            duration_ms: r.duration_ms,
        })),
        Err(ScreenCaptureError::Cancelled) => Ok(CaptureOutcome::Cancelled),
        Err(ScreenCaptureError::Unsupported) => Ok(CaptureOutcome::Unsupported),
        Err(other) => Err(other.to_string()),
    }
}

/// OS 側コールバックとの橋渡し（`fandhe-runtime/src/request_slot.rs::RequestSlot` の facade）。
/// 1 回の録画につき `deliver` は 1 回だけ有効（first-wins）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
pub(crate) mod bridge {
    use fandhe_runtime::request_slot::RequestSlot;

    /// OS の生の結果。画面用への写像は取り出す側が行う
    /// （画面経由でも公開入口 [`super::poll_capture`] でも同じ slot を使う）。
    pub(crate) type Outcome =
        Result<crate::contract::CaptureResult, crate::error::ScreenCaptureError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    /// 実際に録画が始まった request_id（`0` は未開始）。同意ダイアログ中は経過時間を
    /// 進めないための合図。
    static STARTED_REQUEST_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// ネイティブが録画を開始した瞬間に呼ぶ（任意スレッド）。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn mark_started(request_id: u64) {
        STARTED_REQUEST_ID.store(request_id, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_started(request_id: u64) -> bool {
        STARTED_REQUEST_ID.load(std::sync::atomic::Ordering::Relaxed) == request_id
    }

    /// 結果を置く。`request_id` 不一致・未登録・既に結果ありは捨てて `false`。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn deliver(
        request_id: u64,
        result: Result<crate::contract::CaptureResult, crate::error::ScreenCaptureError>,
    ) -> bool {
        SLOT.deliver(request_id, result)
    }

    /// 開始失敗を即確定する（スタブの `Unsupported` もこの経路）。
    pub(crate) fn deliver_error(request_id: u64, e: crate::error::ScreenCaptureError) -> bool {
        deliver(request_id, Err(e))
    }

    /// Android の Activity 再生成後に呼ぶ（`mic_record::bridge::reset` と同じ位置づけ）。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn reset() {
        SLOT.reset();
        STARTED_REQUEST_ID.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// OS 別エンジンの dispatch（最終形。後続 OS の子 issue は各 OS のモジュール内だけを直す）。
pub fn platform_screen_capture() -> &'static dyn ScreenCapturer {
    register_teardown();
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        crate::apple::capturer()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::capturer()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::capturer()
    }
    #[cfg(target_arch = "wasm32")]
    {
        &crate::web::WebScreenCapturer
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        &crate::contract::UnsupportedScreenCapturer
    }
}

/// 直近呼び出し時刻（経過時間の実測用。`speech_recognition` と同様に自前で持つ）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
static LAST_TICK: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// 公開入口の slot の登録。進行中の要求と、公開側の未取得の結果があれば `None`（busy）。画面側の届いた未取得の結果は
/// 捨てずに画面の受け取り待ちへ移す（`SlotOwner::begin_parking`、`consumer-app-structure.md` §8.2）。画面は
/// `poll_and_finish_owned` でそのまま受け取り、受け取られない分は画面の次の開始か slot の reset で解放する（残るのは最大 1 件）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
fn begin_public_slot() -> Option<u64> {
    PUBLIC_OWNER.begin_parking(&bridge::SLOT, &SCREEN_OWNER)
}

/// 画面に依存しない公開入口（4 OS と Web）。録画を依頼して要求 id を返す。
/// 結果は [`poll_capture`] で受け取り、止めるときは `platform_screen_capture().stop(id)`。
/// 依頼自体が失敗したら `Err`（コールバックは来ない）。保留は 1 件だけで、進行中の依頼（画面経由を含む）と、
/// 自分の結果が届いて未取得の間に新しい依頼を出すと `Internal("busy")` で拒否する（置き換えない。画面経由の依頼と slot を共有する）。
/// 画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移して始める（`SlotOwner::begin_parking`）。
/// 結果は [`poll_capture`] で取り出すか、不要なら [`abandon_capture`] で捨てる（どちらもしないと、再生成まで busy のまま）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
pub fn begin_capture(max_duration: std::time::Duration) -> Result<u64, ScreenCaptureError> {
    register_teardown();
    // 進行中の依頼と公開側の未取得の結果は置き換えず拒否する（失敗時の clear で既存依頼を壊さない）。画面側の未取得の結果は受け取り待ちへ移す。
    let Some(request_id) = begin_public_slot() else {
        return Err(ScreenCaptureError::Internal("busy"));
    };
    match platform_screen_capture().start(request_id, max_duration) {
        Ok(()) => Ok(request_id),
        Err(e) => {
            bridge::SLOT.clear(request_id);
            Err(e)
        }
    }
}

/// [`begin_capture`] の結果を取り出す。未着なら `None`（次フレーム以降に再度呼ぶ）。
/// 取り出すと保留は解放される。`request_id` が現在の依頼でなければ `None`。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
pub fn poll_capture(
    request_id: u64,
) -> Option<Result<crate::contract::CaptureResult, ScreenCaptureError>> {
    register_teardown();
    let (id, ready) = bridge::SLOT.snapshot()?;
    if id != request_id {
        return None;
    }
    let result = ready?;
    bridge::SLOT.clear(id);
    PUBLIC_OWNER.release(id);
    Some(result)
}

/// [`begin_capture`] の結果が届いているのに取り出さない（受け手が不要になった）とき、その結果を捨てて保留を解放する。
/// 結果が届いている `request_id` なら `true`。未着（録画中）・別の id なら何もせず `false`
/// （録画中のものは `platform_screen_capture().stop(id)` で止め、届いた結果をこの関数で捨てる）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
pub fn abandon_capture(request_id: u64) -> bool {
    register_teardown();
    match bridge::SLOT.snapshot() {
        Some((id, Some(_))) if id == request_id => {
            bridge::SLOT.clear(id);
            PUBLIC_OWNER.release(id);
            true
        }
        _ => false,
    }
}

/// 公開入口 [`begin_capture`] が追う自分の分の要求。結果が届いて [`poll_capture`] が取り出すまで、
/// 画面側がその結果を置き換えない（画面側の未取得の結果は、公開入口の開始で画面の受け取り待ちへ移す）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
static PUBLIC_OWNER: fandhe_runtime::request_slot::SlotOwner =
    fandhe_runtime::request_slot::SlotOwner::new();

/// 画面用 effect が追う自分の分の要求（公開入口 [`begin_capture`] と slot を共有するため）。
/// 停止・経過時間の対象 id もこちらを使い、公開入口の録画を巻き込まない。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
static SCREEN_OWNER: fandhe_runtime::request_slot::SlotOwner =
    fandhe_runtime::request_slot::SlotOwner::new();

/// 公開入口などの先行が進行中で、画面の依頼を受けられないときの表示。
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32",
        test
    )),
    allow(dead_code)
)]
const BUSY_MESSAGE: &str = "他の画面録画が処理中です。完了後にもう一度お試しください";

/// 依頼が失われた（再生成・別の依頼への置き換え）ときの表示。
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32",
        test
    )),
    allow(dead_code)
)]
const LOST_MESSAGE: &str = "画面録画が中断されました。もう一度お試しください";

/// 4 OS 経路の effect ドライバ本体。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn drive_callback(state: &ScreenCaptureState, sender: &CompletionSender<ScreenCaptureState>) {
    if let Some(request) = take_start_request(state) {
        let _ = sender.send(Box::new(mark_recording));
        let generation = request.generation;
        // 先行（公開入口の録画など）を置き換えず、画面には失敗として返す（黙って捨てない）。
        let Some(request_id) = SCREEN_OWNER.begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER]) else {
            let _ = sender.send(Box::new(move |s: &mut ScreenCaptureState| {
                finish_capture(s, generation, Err(BUSY_MESSAGE.to_string()));
            }));
            return;
        };
        let max = std::time::Duration::from_millis(MAX_CAPTURE_MS);
        if let Err(e) = platform_screen_capture().start(request_id, max) {
            // 依頼自体が失敗した（コールバックは二度と来ない）。
            bridge::deliver_error(request_id, e);
        }
        return;
    }

    if take_stop_request(state).is_some() {
        let _ = sender.send(Box::new(mark_stopping));
        // 停止依頼が届かなくても（既に終了済み等）自動停止か既存の結果配送が追随する。
        let request_id = SCREEN_OWNER.current();
        if request_id != 0 {
            let _ = platform_screen_capture().stop(request_id);
        }
        return;
    }

    // 経過秒数は画面側の時刻で進める。同意ダイアログ中（未開始）は進めない。
    let mine = SCREEN_OWNER.current();
    let started = mine != 0 && bridge::has_started(mine);
    let dt_ms = fandhe_runtime::tick::measure_dt_ms(
        &LAST_TICK,
        state.phase == CapturePhase::Recording && started,
    );
    if dt_ms > 0 {
        let _ = sender.send(Box::new(move |s: &mut ScreenCaptureState| tick(s, dt_ms)));
    }

    if state.phase != CapturePhase::Recording && state.phase != CapturePhase::Stopping {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &SCREEN_OWNER,
        sender,
        |_request_id| {},
        move |s: &mut ScreenCaptureState, raw| {
            // 反映できる状態か確かめてから確定し、反映できたときだけ `true`（clear させる）。
            if s.phase != CapturePhase::Idle {
                finish_capture(s, generation, to_outcome(raw));
                true
            } else {
                false
            }
        },
        move |s: &mut ScreenCaptureState| {
            finish_capture(s, generation, Err(LOST_MESSAGE.to_string()));
        },
    );
}

/// 4 OS と Web 以外向け: 同期呼び出し。常に `Unsupported`。
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
)))]
fn drive(
    state: &ScreenCaptureState,
    sender: &CompletionSender<ScreenCaptureState>,
    capturer: &dyn crate::contract::ScreenCapturer,
) {
    let Some(request) = take_start_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_recording));
    let max = std::time::Duration::from_millis(request.max_duration_ms);
    let err = capturer
        .start(0, max)
        .and_then(|()| capturer.stop(0))
        .err()
        .unwrap_or(ScreenCaptureError::Internal("screen_capture"));
    let result = to_outcome(Err(err));
    let generation = request.generation;
    let _ = sender.send(Box::new(move |s: &mut ScreenCaptureState| {
        finish_capture(s, generation, result);
    }));
}

/// `registry.rs` の `effect` 区画から配線される effect ドライバ（4 OS 版）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
pub fn screen_capture_effect(
    state: &ScreenCaptureState,
    sender: &CompletionSender<ScreenCaptureState>,
) {
    register_teardown();
    drive_callback(state, sender);
}

/// `registry.rs` の `effect` 区画から配線される effect ドライバ（4 OS と Web 以外。常に非対応）。
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
)))]
pub fn screen_capture_effect(
    state: &ScreenCaptureState,
    sender: &CompletionSender<ScreenCaptureState>,
) {
    register_teardown();
    drive(state, sender, &crate::contract::UnsupportedScreenCapturer);
}

/// Web のエンジンが返した失敗 → 画面の表示。操作の直後でない・busy・中断は画面の文言にし、それ以外はネイティブと同じ（[`to_outcome`]）。
#[cfg(any(target_arch = "wasm32", test))]
fn web_screen_outcome(
    raw: Result<crate::contract::CaptureResult, ScreenCaptureError>,
) -> Result<CaptureOutcome, String> {
    match raw {
        Err(ScreenCaptureError::Internal(crate::web::NEEDS_GESTURE)) => {
            Err(fandhe_core::screens::screen_capture::NEEDS_USER_GESTURE_TEXT.to_string())
        }
        Err(ScreenCaptureError::Internal("busy")) => Err(BUSY_MESSAGE.to_string()),
        Err(ScreenCaptureError::Internal(crate::web::INTERRUPTED)) => Err(LOST_MESSAGE.to_string()),
        other => to_outcome(other),
    }
}

/// 画面の要求の結果を slot から受け取って書き戻す（Web は毎フレームの poll が無いため、エンジンの知らせで呼ぶ）。
/// マウントが破棄済みでも slot と印は空ける（書き戻しは `Applier` が捨てる）。
#[cfg(target_arch = "wasm32")]
fn settle_screen(
    applier: &fandhe_platform_web::Applier<ScreenCaptureState>,
    request_id: u64,
    generation: u64,
) {
    let Some(Some(raw)) = bridge::SLOT.snapshot_of(request_id) else {
        return;
    };
    bridge::SLOT.clear(request_id);
    SCREEN_OWNER.release(request_id);
    let result = web_screen_outcome(raw);
    applier.apply(move |s| finish_capture(s, generation, result));
}

/// マウントの破棄（`fandhe_platform_web::on_mount_release`）。そのマウントの要求だけを止めて捨て、slot を空ける。
#[cfg(target_arch = "wasm32")]
fn release_screen_mount(mount: u64) {
    DISPATCHED.with(|d| d.borrow_mut().remove(&mount));
    if let Some(request_id) = crate::web::release_mount(mount) {
        bridge::SLOT.clear(request_id);
        SCREEN_OWNER.release(request_id);
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// マウントごとに最後に始めた画面の要求の世代。DOM の effect はマイクロタスクへ遅らせて走るため、同じ世代を観測し直しても
    /// 二度始めない。マウントの破棄で外す。
    static DISPATCHED: std::cell::RefCell<std::collections::HashMap<u64, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 公開入口と slot を共有し（`SCREEN_OWNER`）、結果はエンジンの知らせで受け取る。経過の表示はエンジンの 1 秒ごとの知らせで進める。
/// マウント破棄でそのマウントの要求を止める（`on_mount_release`）。
#[cfg(target_arch = "wasm32")]
pub fn screen_capture_effect(
    state: &ScreenCaptureState,
    applier: &fandhe_platform_web::Applier<ScreenCaptureState>,
) {
    register_teardown();
    use crate::web::{self, Event, Owner};

    fandhe_platform_web::on_mount_release("screen-capture", release_screen_mount);
    let mount = applier.mount_id();

    if let Some(request) = take_start_request(state) {
        let generation = request.generation;
        if DISPATCHED.with(|d| d.borrow_mut().insert(mount, generation)) == Some(generation) {
            return;
        }
        applier.apply(mark_recording);
        // 先行（公開入口の録画など）を置き換えず、画面には失敗として返す（黙って捨てない）。
        let Some(request_id) = SCREEN_OWNER.begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER]) else {
            applier.apply(move |s| finish_capture(s, generation, Err(BUSY_MESSAGE.to_string())));
            return;
        };
        let a = applier.clone();
        let notify = move |e: Event| match e {
            // 全再構築すると「停止」の click が成立しないため、文だけを書き換える（#844）。
            // 録画中のままのときだけ。上限で止めの要求が立ったら全再構築し、effect に観測させる。
            Event::Elapsed(ms) => a.apply_in_place(
                move |s| {
                    let dt = ms.saturating_sub(s.elapsed_ms);
                    tick(s, dt);
                },
                |root, s| {
                    s.phase == fandhe_core::screens::screen_capture::CapturePhase::Recording
                        && fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                },
            ),
            Event::Settled => settle_screen(&a, request_id, generation),
        };
        let max = std::time::Duration::from_millis(request.max_duration_ms);
        let owner = Owner::Mount { mount, generation };
        if let Err(e) = web::start(request_id, max, owner, std::rc::Rc::new(notify)) {
            // 依頼自体が失敗した（知らせは来ない）。
            bridge::deliver_error(request_id, e);
            settle_screen(applier, request_id, generation);
        }
        return;
    }

    if let Some(request) = take_stop_request(state) {
        applier.apply(mark_stopping);
        let owner = Owner::Mount {
            mount,
            generation: request.generation,
        };
        if let Some(request_id) = web::current(owner) {
            let _ = platform_screen_capture().stop(request_id);
        }
    }
}

/// 登録表（`fandhe_runtime::teardown`）から呼ばれる（[`bridge::reset`] 参照）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）で、画面が始めた録画だけを止めて slot と持ち主を空ける。
/// 残すと、離れた後も上限まで録画が続く。公開入口の録画は持ち主が違うので触らない。
/// Web の画面はマウントの解放が受け持つ。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn release_screen() {
    release_screen_with(|request_id| {
        let _ = platform_screen_capture().stop(request_id);
    });
}

/// [`release_screen`] の本体（試験で停止の依頼先を差し替える）。進行中（同意の確認中・開始待ち・録画中）なら、slot を空ける前に
/// OS へ停止を依頼する。slot が画面の要求で埋まっている間は公開入口が始まらず、OS も id で照合するため、
/// 停止は画面の録画にだけ届く。OS は同じ順で停止と次の開始を受ける。錠は握らずに OS を呼ぶ（OS が同期で結果を返しうる）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn release_screen_with(stop: impl FnOnce(u64)) {
    let request_id = SCREEN_OWNER.current();
    if request_id == 0 {
        return;
    }
    if bridge::SLOT.is_pending(request_id) {
        stop(request_id);
    }
    bridge::SLOT.clear(request_id);
    SCREEN_OWNER.release(request_id);
}

/// 画面の破棄・終了処理・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("screen-capture");
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    let t = t.on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

/// DOM 出力の画面の `p`（状態・失敗の 2 行）に出す文。録画中の経過の反映は全再構築せずこれだけを書き換える（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::screen_capture::ScreenCaptureState) -> Vec<String> {
    use fandhe_core::screens::screen_capture::{error_text, status_text};
    vec![status_text(s), error_text(s)]
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::build_capture_result;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    /// 静的 `bridge::SLOT` を触るテストを直列化する（並列実行で request id を上書きし合わない）。
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    static SLOT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn begin_capture_rejects_while_in_flight_and_keeps_existing() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let id = bridge::SLOT.try_begin().expect("空き");
        assert!(begin_capture(std::time::Duration::from_secs(1)).is_err());
        assert!(bridge::deliver(id, Err(ScreenCaptureError::Cancelled)));
        assert!(matches!(
            poll_capture(id),
            Some(Err(ScreenCaptureError::Cancelled))
        ));
        bridge::reset();
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn screen_request_does_not_replace_public_capture_and_owner_is_separate() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        // 公開入口の録画が進行中のとき、画面の登録は拒否され、公開側の id はそのまま。
        let public = bridge::SLOT.try_begin().expect("空き");
        assert!(
            SCREEN_OWNER
                .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
                .is_none()
        );
        assert!(bridge::SLOT.snapshot().is_some_and(|(id, _)| id == public));
        // 画面の停止・経過時間の対象は公開側の id を指さない。
        assert_ne!(SCREEN_OWNER.current(), public);
        bridge::reset();
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn unconsumed_public_result_is_not_replaced_by_screen_or_next_public() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let id = begin_public_slot().expect("空き");
        // OS の結果が届いて、公開側がまだ取り出していない。
        assert!(bridge::deliver(id, Err(ScreenCaptureError::Cancelled)));
        assert!(
            SCREEN_OWNER
                .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
                .is_none()
        );
        assert!(begin_public_slot().is_none());
        // 取り出して clear した後は登録できる。
        bridge::SLOT.clear(id);
        assert!(begin_public_slot().is_some());
        bridge::reset();
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn abandoned_public_result_is_recovered_and_poll_releases_owner() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let id = begin_public_slot().expect("空き");
        // 録画中は捨てられない。
        assert!(!abandon_capture(id));
        assert!(bridge::deliver(id, Err(ScreenCaptureError::Cancelled)));
        // 放棄された結果は回収でき、画面側からも公開側からも再び依頼できる。
        assert!(abandon_capture(id));
        assert_eq!(PUBLIC_OWNER.current(), 0);
        let id2 = SCREEN_OWNER
            .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
            .expect("回収後は空き");
        // 取り出した場合も印が外れる。
        bridge::reset();
        let id3 = begin_public_slot().expect("空き");
        assert!(bridge::deliver(id3, Err(ScreenCaptureError::Cancelled)));
        assert!(poll_capture(id3).is_some());
        assert_eq!(PUBLIC_OWNER.current(), 0);
        let _ = id2;
        bridge::reset();
    }

    #[test]
    fn hresult_access_denied_is_permission_denied() {
        assert!(matches!(
            error_from_hresult(0x8007_0005_u32 as i32, "x"),
            ScreenCaptureError::PermissionDenied
        ));
        assert!(matches!(
            error_from_hresult(0x8000_4005_u32 as i32, "stage"),
            ScreenCaptureError::Internal("stage")
        ));
    }

    #[test]
    fn even_size_rounds_down_and_rejects_empty() {
        assert_eq!(even_capture_size(1921, 1081).unwrap(), (1920, 1080));
        assert!(even_capture_size(1, 1080).is_err());
        assert!(even_capture_size(0, 0).is_err());
        assert!(even_capture_size(-2, 100).is_err());
    }

    #[test]
    fn error_from_code_maps_table() {
        assert!(matches!(
            error_from_code(1),
            ScreenCaptureError::PermissionDenied
        ));
        assert!(matches!(
            error_from_code(3),
            ScreenCaptureError::Internal(_)
        ));
        assert!(matches!(error_from_code(4), ScreenCaptureError::Cancelled));
        assert!(matches!(
            error_from_code(5),
            ScreenCaptureError::Internal(_)
        ));
        assert!(matches!(
            error_from_code(6),
            ScreenCaptureError::Unsupported
        ));
        assert!(matches!(
            error_from_code(2),
            ScreenCaptureError::Internal(_)
        ));
        assert!(matches!(
            error_from_code(999),
            ScreenCaptureError::Internal(_)
        ));
    }

    #[test]
    fn web_screen_outcome_uses_screen_texts() {
        use crate::web::{INTERRUPTED, NEEDS_GESTURE};
        assert_eq!(
            web_screen_outcome(Err(ScreenCaptureError::Internal(NEEDS_GESTURE))),
            Err(fandhe_core::screens::screen_capture::NEEDS_USER_GESTURE_TEXT.to_string())
        );
        assert_eq!(
            web_screen_outcome(Err(ScreenCaptureError::Internal("busy"))),
            Err(BUSY_MESSAGE.to_string())
        );
        assert_eq!(
            web_screen_outcome(Err(ScreenCaptureError::Internal(INTERRUPTED))),
            Err(LOST_MESSAGE.to_string())
        );
        assert_eq!(
            web_screen_outcome(Err(ScreenCaptureError::Cancelled)),
            Ok(CaptureOutcome::Cancelled)
        );
    }

    #[test]
    fn to_outcome_separates_three_values() {
        assert_eq!(
            to_outcome(Err(ScreenCaptureError::Cancelled)),
            Ok(CaptureOutcome::Cancelled)
        );
        assert_eq!(
            to_outcome(Err(ScreenCaptureError::Unsupported)),
            Ok(CaptureOutcome::Unsupported)
        );
        assert!(to_outcome(Err(ScreenCaptureError::PermissionDenied)).is_err());
        // 0 バイトは成功にならない。
        assert!(to_outcome(build_capture_result(0, "video/mp4".into(), 1_000)).is_err());
        assert!(matches!(
            to_outcome(build_capture_result(10, "video/mp4".into(), 1_000)),
            Ok(CaptureOutcome::Captured(_))
        ));
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn stale_request_id_deliver_is_dropped() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let id = bridge::SLOT.begin();
        assert!(!bridge::deliver(
            id + 1,
            build_capture_result(10, "video/mp4".into(), 1_000)
        ));
        assert!(bridge::deliver(
            id,
            build_capture_result(10, "video/mp4".into(), 1_000)
        ));
        // first-wins: 2 回目は捨てる。
        assert!(!bridge::deliver(
            id,
            build_capture_result(10, "video/mp4".into(), 1_000)
        ));
        bridge::reset();
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    #[test]
    fn drive_reports_unsupported() {
        use fandhe_core::screens::screen_capture::{CapturePhase, start_capture};

        let mut state = ScreenCaptureState::default();
        start_capture(&mut state);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive(&state, &sender, &crate::contract::UnsupportedScreenCapturer);
        rx.try_recv().expect("mark_recording")(&mut state);
        assert_eq!(state.phase, CapturePhase::Recording);
        rx.try_recv().expect("finish_capture")(&mut state);
        assert_eq!(state.phase, CapturePhase::Idle);
        assert_eq!(
            state.status,
            fandhe_core::screens::screen_capture::UNSUPPORTED_TEXT
        );
    }

    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    fn clear_slot() {
        bridge::SLOT.reset();
        SCREEN_OWNER.release(SCREEN_OWNER.current());
        PUBLIC_OWNER.release(PUBLIC_OWNER.current());
    }

    /// 画面の破棄は画面の要求だけを外す。開始待ち（同意の確認中）・録画中は OS へ停止を依頼し、
    /// 届いた結果・受け取り待ちの結果は止めずに捨て、公開入口の録画は止めずに残す（#1741）。
    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn screen_release_stops_only_screen_request() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_slot();
        let begin_screen = || {
            SCREEN_OWNER
                .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
                .unwrap()
        };
        let stopped = std::cell::RefCell::new(Vec::new());
        let stop = |id: u64| stopped.borrow_mut().push(id);
        let waiting = begin_screen();
        release_screen_with(stop);
        let recording = begin_screen();
        bridge::mark_started(recording);
        release_screen_with(stop);
        assert_eq!(*stopped.borrow(), vec![waiting, recording]);
        assert!(!bridge::deliver(
            recording,
            Err(ScreenCaptureError::Cancelled)
        ));

        let done = begin_screen();
        assert!(bridge::deliver(done, Err(ScreenCaptureError::Cancelled)));
        let public = begin_public_slot().expect("画面の結果は受け取り待ちへ移る");
        release_screen_with(stop);
        assert!(bridge::SLOT.snapshot_of(done).is_none());
        assert_eq!(SCREEN_OWNER.current(), 0);
        assert_eq!(stopped.borrow().len(), 2, "公開入口の録画は止めない");
        assert!(bridge::deliver(public, Err(ScreenCaptureError::Cancelled)));
        assert!(matches!(
            poll_capture(public),
            Some(Err(ScreenCaptureError::Cancelled))
        ));
        clear_slot();
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が画面の分を空ける（#1741）。
    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn screen_drop_is_registered() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_slot();
        register_teardown();
        let screen = SCREEN_OWNER
            .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
            .unwrap();
        assert!(bridge::deliver(screen, Err(ScreenCaptureError::Cancelled)));
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(SCREEN_OWNER.current(), 0);
        assert!(bridge::SLOT.snapshot().is_none());
    }

    /// 画面の届いた未取得の結果は、公開入口の開始が捨てずに受け取り待ちへ移し、画面の poll がそのまま受け取る（#1383）。
    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn public_begin_parks_unpolled_screen_result_and_screen_poll_receives_it() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_slot();
        let screen = SCREEN_OWNER
            .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
            .unwrap();
        assert!(bridge::deliver(
            screen,
            Err(ScreenCaptureError::Internal("screen"))
        ));
        // 画面が受け取らない結果で公開入口が詰まらない。
        let public = begin_public_slot().expect("画面の未取得の結果で busy にならない");
        assert_ne!(public, screen);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        fandhe_runtime::request_slot::poll_and_finish_owned(
            &bridge::SLOT,
            &SCREEN_OWNER,
            &sender,
            |_| panic!("待機にはならない"),
            |s: &mut u8, o| {
                *s = if matches!(o, Err(ScreenCaptureError::Internal("screen"))) {
                    1
                } else {
                    2
                };
                true
            },
            |s: &mut u8| *s = 9,
        );
        let mut state = 0u8;
        rx.try_recv().expect("結果が送られる")(&mut state);
        assert_eq!(
            state, 1,
            "移された画面の結果をそのまま受け取る（lost にならない）"
        );
        assert_eq!(SCREEN_OWNER.current(), 0);
        assert!(bridge::SLOT.snapshot_of(screen).is_none());
        // 公開入口の要求は進行中のまま残り、結果は公開側の poll が受け取る。
        assert!(bridge::deliver(public, Err(ScreenCaptureError::Cancelled)));
        assert!(poll_capture(public).is_some());
        clear_slot();
    }

    /// 受け取られない受け取り待ちの結果は、画面の次の開始で解放される。公開側の未取得の結果は画面から守る。
    #[cfg(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn parked_screen_result_is_released_by_next_screen_begin() {
        let _g = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_slot();
        let screen = SCREEN_OWNER
            .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
            .unwrap();
        assert!(bridge::deliver(
            screen,
            Err(ScreenCaptureError::Internal("screen"))
        ));
        let public = begin_public_slot().unwrap();
        assert!(bridge::SLOT.snapshot_of(screen).is_some());
        // 進行中の公開入口の要求は画面が置き換えない。
        assert!(
            SCREEN_OWNER
                .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
                .is_none()
        );
        assert!(bridge::deliver(public, Err(ScreenCaptureError::Cancelled)));
        assert!(
            SCREEN_OWNER
                .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
                .is_none(),
            "公開側の未取得の結果は画面から守る"
        );
        assert!(poll_capture(public).is_some());
        let next = SCREEN_OWNER
            .begin_excluding(&bridge::SLOT, &[&PUBLIC_OWNER])
            .unwrap();
        assert_ne!(next, screen);
        assert!(
            bridge::SLOT.snapshot_of(screen).is_none(),
            "画面の次の開始で解放される"
        );
        clear_slot();
    }

    /// 録画中の経過の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    #[test]
    fn elapsed_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::screen_capture::{self as screen, current_screen};
        let mut before = screen::ScreenCaptureState::default();
        screen::start_capture(&mut before);
        screen::mark_recording(&mut before);
        assert_eq!(before.phase, screen::CapturePhase::Recording);
        let mut after = before.clone();
        screen::tick(&mut after, 1_000);
        assert_eq!(after.phase, screen::CapturePhase::Recording);
        let texts = paragraphs(&after);
        assert_ne!(texts, paragraphs(&before));
        let shown = render_headless(&current_screen(&before), &before);
        let mut patched = vec![shown[0].clone()];
        patched.extend(texts.iter().cloned());
        patched.extend(shown.into_iter().skip(1 + texts.len()));
        assert_eq!(render_headless(&current_screen(&after), &after), patched);
    }
}

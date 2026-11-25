//! Phase 11 の拡充ループ型サンプル「システムの色選択ダイアログ」（親 #184、Issue #941 (a)）の
//! effect ドライバ。`fandhe_core::screens::color_picker_pick`（端末依存ゼロ）の要求を観測し、
//! 結果を `CompletionSender` 経由で返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。契約の SSOT は
//! `crate::contract` のモジュール doc。
//!
//! # dispatch（最終形）
//!
//! - macOS・iOS: コールバック型。pull 型 `bridge`（`RequestSlot` の facade）と [`drive_callback`]。
//!   OS 別の `present` は macOS が `macos_color_picker`、iOS が `ios_color_picker`
//! - Windows: `ColorPicker` トレイトを UI スレッドで同期に呼ぶ [`drive`]（`windows_color_picker`、
//!   print と同じ同期モーダル）
//! - Android・Linux: `UnsupportedColorPicker` で `Unsupported` を画面へ出す（成功にしない）
//! - Web（wasm32）は #1515 で `fandhe-web-dom` から本 crate の `web.rs` へ移した。公開入口の
//!   [`begin_color_pick`] / [`poll_color_pick`] / [`discard_color_pick`] の wasm32 分岐と、DOM 出力の画面用の同名の wasm32 版
//!   `color_picker_pick_effect`（`fandhe_platform_web::Applier` を受け取る）が `web.rs` を使う。公開入口と画面は slot を共有しない。
//!   ネイティブ版の effect は wasm32 では外す（`contract` の「Web（wasm32）」）
//!
//! 後続の子（#942・#943）はこのファイルの dispatch・cfg・fallback を触らない。

use crate::error::ColorPickerError;
use fandhe_core::screens::color_picker_pick::{ColorPickerOutcome, ColorPickerState};
use fandhe_device::eye_dropper::PickedColor;

use crate::contract::ColorPicker;
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
use fandhe_core::screens::color_picker_pick::{finish_pick, mark_picking, take_request};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `Result<PickedColor, ColorPickerError>` を画面用の結果へ畳む。権限拒否が来ても成功にせず
/// `Failed` へ畳む（この機能は権限を要さない）。表示文字列は内部識別子のみで色は入らない。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_arch = "wasm32", test)),
    allow(dead_code)
)]
fn to_outcome(result: Result<PickedColor, ColorPickerError>) -> ColorPickerOutcome {
    match result {
        Ok(c) => ColorPickerOutcome::Picked(c.rgb()),
        Err(ColorPickerError::Cancelled) => ColorPickerOutcome::Cancelled,
        Err(ColorPickerError::Unsupported) => ColorPickerOutcome::Unsupported,
        Err(e) => ColorPickerOutcome::Failed(e.to_string()),
    }
}

/// macOS・iOS: OS コールバックとの橋渡し（pull 型、`RequestSlot` の facade）。
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) mod bridge {
    use crate::error::ColorPickerError;
    use fandhe_device::eye_dropper::PickedColor;

    use fandhe_runtime::request_slot::{RequestSlot, SlotOwner};

    /// 契約の結果をそのまま置く（画面用への写像は effect ドライバ側で行い、公開入口 [`super::poll_color_pick`] は生の結果を返す）。
    pub(crate) static SLOT: RequestSlot<Result<PickedColor, ColorPickerError>> = RequestSlot::new();

    /// 提示直前に呼ぶ。戻り値の `request_id` を OS へ渡す。
    /// 画面の effect が登録した要求の印。公開入口の要求を置き換えたり、その結果を取り出したりしないために使う。
    pub(crate) static SCREEN: SlotOwner = SlotOwner::new();

    /// 画面用の登録。公開入口の進行中の要求・未取得の結果があれば `None`（置き換えて落とさない）。
    pub(crate) fn begin() -> Option<u64> {
        SCREEN.begin_keeping_foreign(&SLOT)
    }

    /// OS からの結果を置く。`request_id` 不一致・未登録・既に結果ありは捨てて
    /// `false`（古い世代・二重通知が成功へ化けない）。
    pub(crate) fn deliver(request_id: u64, result: Result<PickedColor, ColorPickerError>) -> bool {
        SLOT.deliver(request_id, result)
    }
}

/// 提示を OS 別の実装へ依頼する。`Err` は同期的な失敗（コールバックは二度と来ない）。
#[cfg(target_os = "macos")]
fn present(request_id: u64) -> Result<(), ColorPickerError> {
    crate::macos::present(request_id)
}

/// 提示を OS 別の実装へ依頼する。
#[cfg(target_os = "ios")]
fn present(request_id: u64) -> Result<(), ColorPickerError> {
    crate::ios::present(request_id)
}

/// macOS・iOS の effect ドライバ本体（`eye_dropper::drive_callback` と同型）。
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn drive_callback(state: &ColorPickerState, sender: &CompletionSender<ColorPickerState>) {
    use fandhe_core::screens::color_picker_pick::{
        PickPhase, finish_pick, mark_picking, take_request,
    };

    if let Some(generation) = take_request(state) {
        let _ = sender.send(Box::new(mark_picking));
        let Some(request_id) = bridge::begin() else {
            // 公開入口の要求が進行中・未取得。置き換えず、画面へ「処理中」の失敗を返す。
            let outcome = to_outcome(Err(ColorPickerError::Internal("color_picker busy")));
            let _ = sender.send(Box::new(move |s: &mut ColorPickerState| {
                finish_pick(s, generation, outcome);
            }));
            return;
        };
        if let Err(e) = present(request_id) {
            bridge::deliver(request_id, Err(e));
        }
        return;
    }

    if state.phase != PickPhase::Picking {
        return;
    }
    let generation = state.generation;
    let mine = bridge::SCREEN.current();
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &bridge::SCREEN,
        sender,
        |_request_id| {},
        move |s: &mut ColorPickerState, result| {
            // `Idle` へ既に戻っていたら反映せず、`RequestSlot` を残す（clear しない）。
            if s.phase != PickPhase::Idle {
                finish_pick(s, generation, to_outcome(result));
                true
            } else {
                // 反映できない完了は捨てる（残すと次の要求が置き換えるまで未取得のまま残る）。
                bridge::SLOT.clear(mine);
                false
            }
        },
        // 自分の要求が失われた。失敗を確定して画面を処理中のまま残さない。
        move |s: &mut ColorPickerState| {
            let outcome = to_outcome(Err(ColorPickerError::Internal("color picker lost")));
            finish_pick(s, generation, outcome);
        },
    );
}

/// macOS・iOS・Web 以外: `ColorPicker` トレイト経由の同期呼び出し（モーダル中は描画が止まる）。
#[cfg(not(any(target_os = "macos", target_os = "ios", target_arch = "wasm32")))]
fn drive(
    state: &ColorPickerState,
    sender: &CompletionSender<ColorPickerState>,
    picker: &dyn ColorPicker,
) {
    let Some(generation) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_picking));
    let outcome = to_outcome(picker.pick());
    let _ = sender.send(Box::new(move |s: &mut ColorPickerState| {
        finish_pick(s, generation, outcome);
    }));
}

/// 現在のプラットフォームの同期の `ColorPicker` 実装を返す（Windows のみ実装、それ以外は `Unsupported` 固定）。
///
/// 画面の状態型に依存しない入口で、フレームワークの外のアプリも契約を直接呼べる。
/// macOS・iOS は OS コールバック型で trait を通らないため `Unsupported` を返す（成功へは倒さない）。
pub fn platform_color_picker() -> Box<dyn ColorPicker> {
    #[cfg(target_os = "windows")]
    return crate::windows::implementation();
    #[cfg(not(target_os = "windows"))]
    Box::new(crate::contract::UnsupportedColorPicker)
}

/// 色選択を OS へ依頼し、結果を [`poll_color_pick`] で受け取るための要求 id を返す（macOS・iOS）。
///
/// 画面の状態型に依存しない非同期の入口で、フレームワークの外のアプリも使える。1 プロセスに 1 要求で、
/// 進行中の要求があるうちは `Internal`（busy）で断る。依頼自体の失敗は `Err`（結果は届かない）。
/// Windows は同期の [`platform_color_picker`] を使う。Android・Linux は `Unsupported`。
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn begin_color_pick() -> Result<u64, ColorPickerError> {
    let request_id = bridge::SLOT
        .try_begin_unless(|_| true)
        .ok_or(ColorPickerError::Internal("color_picker busy"))?;
    if let Err(e) = present(request_id) {
        bridge::SLOT.clear(request_id);
        return Err(e);
    }
    Ok(request_id)
}

/// Web（wasm32）は隠した `<input type="color">` で開き、公開入口だけの slot に結果を置く（`contract` の「Web（wasm32）」）。
/// 閉じた通知が無いため、色を変えずに閉じると結果は届かない。待つのをやめるときは [`discard_color_pick`] を呼ぶ。
#[cfg(target_arch = "wasm32")]
pub fn begin_color_pick() -> Result<u64, ColorPickerError> {
    crate::web::begin()
}

/// macOS・iOS・Web 以外には OS コールバック型の実装がない（成功へは倒さず `Unsupported`）。
#[cfg(not(any(target_os = "macos", target_os = "ios", target_arch = "wasm32")))]
pub fn begin_color_pick() -> Result<u64, ColorPickerError> {
    Err(ColorPickerError::Unsupported)
}

/// [`begin_color_pick`] の結果を取り出す。届いていれば 1 度だけ `Some`、未着・旧 id・取り出し済みは `None`。
pub fn poll_color_pick(request_id: u64) -> Option<Result<PickedColor, ColorPickerError>> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return bridge::SLOT.take_ready(request_id);
    #[cfg(target_arch = "wasm32")]
    return crate::web::poll(request_id);
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_arch = "wasm32")))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_color_pick`] の要求を捨てる。Web（wasm32）は公開入口の現在の要求のときだけ記録と input を外して `true` を返し、
/// 確定を待たずに次の begin を通す（ブラウザの選択画面は閉じず、閉じた後に選ばれた色は届かない）。他人の id・取り出し済み・0 は `false`。
/// Web 以外では常に `false` で何もしない（macOS・iOS は OS が閉じた通知を返すため、捨てずに poll で受け取る）。
pub fn discard_color_pick(request_id: u64) -> bool {
    #[cfg(target_arch = "wasm32")]
    return crate::web::discard(request_id);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// `registry.rs` の `effect` 区画から `color_picker` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn color_picker_pick_effect(
    state: &ColorPickerState,
    sender: &CompletionSender<ColorPickerState>,
) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    drive_callback(state, sender);
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    drive(state, sender, platform_color_picker().as_ref());
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect（`demo.rs` が渡す。#1515）。
/// やめて `Idle` へ戻った要求の input を閉じ、要求があれば `Picking` へ進めて開き、確定を `finish_pick` で反映する。
/// 開く・検査は `web.rs`（画面の状態型に依存しない）、状態遷移はここが持つ（§8.1）。
#[cfg(target_arch = "wasm32")]
pub fn color_picker_pick_effect(
    state: &ColorPickerState,
    applier: &fandhe_platform_web::Applier<ColorPickerState>,
) {
    use fandhe_core::screens::color_picker_pick::PickPhase;

    let mount_id = applier.mount_id();
    if state.phase == PickPhase::Idle {
        crate::web::close_for_mount(mount_id);
    }
    let Some(generation) = take_request(state) else {
        return;
    };
    applier.apply(mark_picking);
    let done_applier = applier.clone();
    let opened = crate::web::pick_for_mount(mount_id, move |result| {
        let outcome = to_outcome(result);
        done_applier.apply(move |s| finish_pick(s, generation, outcome));
    });
    if let Err(e) = opened {
        let outcome = to_outcome(Err(e));
        applier.apply(move |s| finish_pick(s, generation, outcome));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 起床しないだけの口（受信側で完了を直接確かめる）。
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    struct NoopWaker;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn color(hex: &str) -> PickedColor {
        fandhe_device::eye_dropper::color_from_srgb_hex(hex).unwrap()
    }

    #[test]
    fn to_outcome_maps_all_branches() {
        assert_eq!(
            to_outcome(Ok(color("#AABBCC"))),
            ColorPickerOutcome::Picked(0xAABBCC)
        );
        assert_eq!(
            to_outcome(Err(ColorPickerError::Cancelled)),
            ColorPickerOutcome::Cancelled
        );
        assert_eq!(
            to_outcome(Err(ColorPickerError::Unsupported)),
            ColorPickerOutcome::Unsupported
        );
        assert!(matches!(
            to_outcome(Err(ColorPickerError::Internal("x"))),
            ColorPickerOutcome::Failed(_)
        ));
        // 権限拒否が来ても成功にならない。
        assert!(matches!(
            to_outcome(Err(ColorPickerError::PermissionDenied)),
            ColorPickerOutcome::Failed(_)
        ));
    }

    /// Web 以外の discard は何もしない（macOS・iOS は OS の閉じた通知で確定する）。
    #[test]
    fn discard_is_noop_off_web() {
        for id in [0, 1, u64::MAX] {
            assert!(!discard_color_pick(id));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stale_and_duplicate_delivery_never_becomes_success() {
        let id = bridge::begin().expect("begin");
        assert!(!bridge::deliver(id.wrapping_add(1), Ok(color("#aabbcc"))));
        assert!(bridge::deliver(id, Err(ColorPickerError::Cancelled)));
        // 二重通知は first-wins で、成功へ化けない。
        assert!(!bridge::deliver(id, Ok(color("#aabbcc"))));
        assert_eq!(
            bridge::SLOT.snapshot(),
            Some((id, Some(Err(ColorPickerError::Cancelled))))
        );
        // 新しい begin 後の旧 id の遅延完了も成功へ化けない。
        let old = bridge::SLOT.begin();
        let _new = bridge::SLOT.begin();
        assert!(!bridge::deliver(old, Ok(color("#aabbcc"))));
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    #[test]
    fn unsupported_is_reflected_not_success() {
        use fandhe_core::screens::color_picker_pick::{PickPhase, UNSUPPORTED_TEXT, request_pick};
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        let mut state = ColorPickerState::default();
        request_pick(&mut state);
        color_picker_pick_effect(&state, &sender);
        while let Ok(apply) = rx.try_recv() {
            apply(&mut state);
        }
        assert_eq!(state.phase, PickPhase::Idle);
        assert!(state.picked.is_none());
        assert_eq!(state.error, UNSUPPORTED_TEXT);
    }
}

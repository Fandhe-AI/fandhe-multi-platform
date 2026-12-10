//! 型サンプル「年齢区分の確認」。ボタン 1 つの 1 画面。
//! `FANDHE_PROXY_APP=age_range_check` で選ばれ、`fandhe-gallery` の `screens/registry.rs` の
//! `effect` 区画から呼ばれる（`screens/mod.rs` の `pub mod age_range_check;` と対）。
//!
//! **端末依存はゼロ**。OS への問い合わせは `fandhe-cap-age-range` の `driver.rs` が [`take_request`] で
//! 要求を観測して行い、[`finish_request`] で結果を注入する。
//!
//! 結果は 共有された・共有されなかった（キャンセル）・非対応・失敗 を分け、キャンセルを失敗に畳まない。
//! 下限・上限が無いときは「なし」と出し、0 や 18 で埋めない。押すたびに OS へ聞き直し、前回の区分を残さない。

use crate::{Screen, WidgetId};

/// 「確かめる」ボタンの `WidgetId`。
const CHECK_BUTTON_ID: WidgetId = WidgetId::from_raw(2);

/// 非対応環境の案内。
pub const UNSUPPORTED_STATUS: &str = "この環境では年齢区分を確かめられません";
/// 失敗の接頭辞（後ろに OS のエラー名を付ける）。
pub const FAILED_PREFIX: &str = "確かめられませんでした: ";
/// 固定の注記。
pub const NOTE_TEXT: &str = "区切りの年齢 13・16・18 で OS に年齢区分の共有を 1 回求めます。\
生年月日・年齢そのものは返りません。結果は保存せず、押すたびに聞き直します。iOS 26 以上で使えます";

/// 進行状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckPhase {
    /// 未操作・前回の問い合わせが完了済み。
    #[default]
    Idle,
    /// ボタンが押され、effect ドライバへまだ渡していない。
    Requested,
    /// effect ドライバが処理中（[`mark_checking`] 済み）。
    Checking,
}

/// OS の結果（写像は機能 crate 側の責務）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreOutcome {
    /// 共有された。`None` は OS が境界を返さなかったこと。
    Shared {
        /// 下限の年齢。
        lower: Option<u8>,
        /// 上限の年齢。
        upper: Option<u8>,
        /// 申告の方法（表示用の文言）。
        declaration: &'static str,
    },
    /// 共有されなかった（キャンセル）。中身は OS の理由の名前。
    NotShared(&'static str),
    /// この環境では非対応。
    Unsupported,
}

/// 画面の状態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgeRangeCheckState {
    /// 進行状態。
    pub phase: CheckPhase,
    /// 直近の要求の世代番号。
    pub generation: u64,
    /// 結果の案内（通常色）。
    pub status: String,
    /// 非対応・失敗（`TextRole::Error`）。
    pub error: String,
}

/// ボタンのハンドラ。`Idle` 以外は no-op（二重押し防止）。
pub fn request(state: &mut AgeRangeCheckState) {
    if state.phase != CheckPhase::Idle {
        return;
    }
    state.phase = CheckPhase::Requested;
    state.generation = state.generation.wrapping_add(1);
    state.status.clear();
    state.error.clear();
}

/// 未発送の要求の世代番号を返す（状態は変えない）。
pub fn take_request(state: &AgeRangeCheckState) -> Option<u64> {
    (state.phase == CheckPhase::Requested).then_some(state.generation)
}

/// 要求を処理中へ進める。`Requested` 以外では何もしない。
pub fn mark_checking(state: &mut AgeRangeCheckState) {
    if state.phase == CheckPhase::Requested {
        state.phase = CheckPhase::Checking;
    }
}

fn bound(v: Option<u8>) -> String {
    v.map_or_else(|| "なし".to_string(), |a| format!("{a} 歳"))
}

/// 結果を反映する。`Idle` で届いた完了・世代が違う完了は無視する。`Err` は OS のエラー名。
pub fn finish_request(
    state: &mut AgeRangeCheckState,
    generation: u64,
    result: Result<CoreOutcome, &'static str>,
) {
    if state.phase == CheckPhase::Idle || state.generation != generation {
        return;
    }
    state.phase = CheckPhase::Idle;
    state.status.clear();
    state.error.clear();
    match result {
        Ok(CoreOutcome::Shared {
            lower,
            upper,
            declaration,
        }) => {
            state.status = format!(
                "共有されました: 下限 {} / 上限 {}（申告: {declaration}）",
                bound(lower),
                bound(upper)
            );
        }
        Ok(CoreOutcome::NotShared(reason)) => {
            state.status = format!("共有されませんでした（{reason}）");
        }
        Ok(CoreOutcome::Unsupported) => state.error = UNSUPPORTED_STATUS.to_string(),
        Err(name) => state.error = format!("{FAILED_PREFIX}{name}"),
    }
}

fn status_text(state: &AgeRangeCheckState) -> String {
    if state.phase == CheckPhase::Idle {
        state.status.clone()
    } else {
        "OS に問い合わせています".to_string()
    }
}

fn error_text(state: &AgeRangeCheckState) -> String {
    state.error.clone()
}

/// 画面を組み立てる。処理中はボタンを外して二重押しを防ぐ。
pub fn current_screen(state: &AgeRangeCheckState) -> Screen<AgeRangeCheckState> {
    let screen = Screen::new("年齢区分の確認")
        .text(NOTE_TEXT)
        .dynamic_text(status_text)
        .error_text(error_text);
    if state.phase != CheckPhase::Idle {
        return screen;
    }
    screen.button(CHECK_BUTTON_ID, "確かめる", request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(r: Result<CoreOutcome, &'static str>) -> AgeRangeCheckState {
        let mut s = AgeRangeCheckState::default();
        request(&mut s);
        mark_checking(&mut s);
        let g = s.generation;
        finish_request(&mut s, g, r);
        assert_eq!(s.phase, CheckPhase::Idle);
        s
    }

    #[test]
    fn missing_bounds_are_not_filled() {
        let s = shown(Ok(CoreOutcome::Shared {
            lower: Some(18),
            upper: None,
            declaration: "本人",
        }));
        assert_eq!(
            s.status,
            "共有されました: 下限 18 歳 / 上限 なし（申告: 本人）"
        );
        assert!(s.error.is_empty());
    }

    #[test]
    fn cancel_unsupported_and_failure_are_distinct() {
        let cancel = shown(Ok(CoreOutcome::NotShared("declinedSharing")));
        assert_eq!(cancel.status, "共有されませんでした（declinedSharing）");
        assert!(cancel.error.is_empty());
        let un = shown(Ok(CoreOutcome::Unsupported));
        assert_eq!(un.error, UNSUPPORTED_STATUS);
        let ng = shown(Err("network"));
        assert_eq!(ng.error, "確かめられませんでした: network");
        for s in [&un, &ng] {
            assert!(s.status.is_empty());
        }
    }

    #[test]
    fn repress_in_flight_and_stale_completion_are_ignored() {
        let mut s = AgeRangeCheckState::default();
        request(&mut s);
        assert_eq!(take_request(&s), Some(1));
        mark_checking(&mut s);
        assert_eq!(take_request(&s), None);
        request(&mut s);
        assert_eq!((s.phase, s.generation), (CheckPhase::Checking, 1));
        finish_request(&mut s, 0, Ok(CoreOutcome::Unsupported));
        assert_eq!(s.phase, CheckPhase::Checking);
        let mut idle = AgeRangeCheckState::default();
        finish_request(&mut idle, 0, Ok(CoreOutcome::Unsupported));
        assert!(idle.error.is_empty());
    }

    #[test]
    fn new_request_clears_previous_result() {
        let mut s = shown(Ok(CoreOutcome::Shared {
            lower: Some(13),
            upper: Some(15),
            declaration: "保護者",
        }));
        request(&mut s);
        assert!(s.status.is_empty() && s.error.is_empty());
    }
}

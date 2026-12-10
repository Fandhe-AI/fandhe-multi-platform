//! 型サンプル「ゲームのサインイン」。ボタン 1 つで OS のゲーム基盤（iOS は Game Center）へサインインする 1 画面。
//! `FANDHE_PROXY_APP=game_center_sign_in` で選ばれ、`fandhe-gallery` の `screens/registry.rs` の
//! `effect` 区画から呼ばれる（`screens/mod.rs` の `pub mod game_center_sign_in;` と対）。
//!
//! **端末依存はゼロ**。OS 呼び出しは effect ドライバ（`fandhe-cap-game-center` の `driver.rs`）が
//! [`take_request`] で要求を観測して行い、[`finish_request`] で結果を入れる。
//! 世代番号（`generation`）で、古い完了や `Idle` で届いた完了を無視する。

use crate::{Screen, WidgetId};

/// 「サインインする」ボタンの `WidgetId`。
const SIGN_IN_BUTTON_ID: WidgetId = WidgetId::from_raw(2);

/// サインインできたときの案内。利用者の名前・ID は出さない。
pub const SIGNED_IN_STATUS: &str = "サインインしました";
/// 固定の注記。
pub const NOTE_TEXT: &str = "OS のゲーム基盤へサインインします（iOS は Game Center）。\
ランキング・実績は扱いません。Android・macOS は保留中、Windows・Web はできません";

/// サインインの失敗の種類（写像は機能 crate 側の責務）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInFailure {
    /// この環境では非対応。
    Unsupported,
    /// 利用者が閉じた・期限内に終わらなかった。
    NotSignedIn,
    /// アプリがゲーム基盤に登録されていない。
    NotConfigured,
    /// 保護者による制限など。
    Restricted,
    /// 上記以外。
    Failed,
}

impl SignInFailure {
    /// 画面に出す固定の文言。
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "この環境ではゲームのサインインを使えません",
            Self::NotSignedIn => {
                "サインインしていません（画面を閉じたか、時間内に終わりませんでした）"
            }
            Self::NotConfigured => "このアプリはゲーム基盤に登録されていません",
            Self::Restricted => "制限によりサインインできません",
            Self::Failed => "サインインできませんでした",
        }
    }
}

/// 要求の進行状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignInPhase {
    /// 未操作・前回の要求が完了済み。
    #[default]
    Idle,
    /// ボタンが押され、effect ドライバへまだ渡していない。
    Requested,
    /// effect ドライバが処理中（[`mark_signing_in`] 済み）。
    SigningIn,
}

/// effect ドライバへ渡す要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInRequest {
    /// [`finish_request`] へそのまま渡す世代番号。
    pub generation: u64,
}

/// 画面の状態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GameCenterSignInState {
    /// 進行状態。
    pub phase: SignInPhase,
    /// 直近の要求の世代番号。
    pub generation: u64,
    /// 成功の案内（通常色）。
    pub status: String,
    /// 失敗（`TextRole::Error`）。
    pub error: String,
}

/// ボタンのハンドラ。`Idle` 以外は no-op（二重押し防止）。
pub fn request(state: &mut GameCenterSignInState) {
    if state.phase != SignInPhase::Idle {
        return;
    }
    state.phase = SignInPhase::Requested;
    state.generation = state.generation.wrapping_add(1);
    state.status = String::new();
    state.error = String::new();
}

/// effect ドライバが未発送の要求を観測する（状態は変えない）。
pub fn take_request(state: &GameCenterSignInState) -> Option<SignInRequest> {
    (state.phase == SignInPhase::Requested).then_some(SignInRequest {
        generation: state.generation,
    })
}

/// 要求を処理中へ進める。`Requested` 以外では何もしない。
pub fn mark_signing_in(state: &mut GameCenterSignInState) {
    if state.phase == SignInPhase::Requested {
        state.phase = SignInPhase::SigningIn;
    }
}

/// 結果を反映する。`Idle` で届いた完了・世代が違う完了は無視する。
pub fn finish_request(
    state: &mut GameCenterSignInState,
    generation: u64,
    result: Result<(), SignInFailure>,
) {
    if state.phase == SignInPhase::Idle || state.generation != generation {
        return;
    }
    state.phase = SignInPhase::Idle;
    state.status = String::new();
    state.error = String::new();
    match result {
        Ok(()) => state.status = SIGNED_IN_STATUS.to_string(),
        Err(f) => state.error = f.message().to_string(),
    }
}

/// 案内文言（`DynamicText` の `get`）。
pub fn status_text(state: &GameCenterSignInState) -> String {
    state.status.clone()
}

/// エラー文言（`error_text` の `get`）。
pub fn error_text(state: &GameCenterSignInState) -> String {
    state.error.clone()
}

/// 画面を組み立てる。処理中はボタンを外して二重押しを防ぐ。
pub fn current_screen(state: &GameCenterSignInState) -> Screen<GameCenterSignInState> {
    let screen = Screen::new("ゲームのサインイン")
        .text(NOTE_TEXT)
        .dynamic_text(status_text)
        .error_text(error_text);
    if state.phase != SignInPhase::Idle {
        return screen;
    }
    screen.button(SIGN_IN_BUTTON_ID, "サインインする", request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signing_in() -> GameCenterSignInState {
        let mut s = GameCenterSignInState::default();
        request(&mut s);
        mark_signing_in(&mut s);
        s
    }

    #[test]
    fn request_advances_generation_and_phase() {
        let mut s = GameCenterSignInState::default();
        request(&mut s);
        assert_eq!((s.phase, s.generation), (SignInPhase::Requested, 1));
        assert_eq!(take_request(&s).unwrap().generation, 1);
        mark_signing_in(&mut s);
        assert!(take_request(&s).is_none());
        let g = s.generation;
        request(&mut s);
        assert_eq!((s.phase, s.generation), (SignInPhase::SigningIn, g));
    }

    #[test]
    fn stale_and_idle_completions_are_ignored() {
        let mut s = signing_in();
        let g = s.generation + 1;
        finish_request(&mut s, g, Ok(()));
        assert_eq!(s.phase, SignInPhase::SigningIn);
        assert!(s.status.is_empty());

        let mut idle = GameCenterSignInState::default();
        finish_request(&mut idle, 0, Ok(()));
        assert!(idle.status.is_empty());
    }

    #[test]
    fn only_ok_is_success_and_failures_are_distinct() {
        let failures = [
            SignInFailure::Unsupported,
            SignInFailure::NotSignedIn,
            SignInFailure::NotConfigured,
            SignInFailure::Restricted,
            SignInFailure::Failed,
        ];
        let mut seen = Vec::new();
        for f in failures {
            let mut s = signing_in();
            let g = s.generation;
            finish_request(&mut s, g, Err(f));
            assert_eq!(s.phase, SignInPhase::Idle);
            assert!(s.status.is_empty());
            assert_ne!(s.error, SIGNED_IN_STATUS);
            assert!(!seen.contains(&s.error));
            seen.push(s.error);
        }
        let mut s = signing_in();
        let g = s.generation;
        finish_request(&mut s, g, Ok(()));
        assert_eq!(
            (s.status.as_str(), s.error.as_str()),
            (SIGNED_IN_STATUS, "")
        );
    }
}

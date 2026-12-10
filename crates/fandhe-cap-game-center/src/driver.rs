//! 型サンプル「ゲームのサインイン」の effect ドライバ。
//! `fandhe_core::screens::game_center_sign_in` の要求を観測し、[`GameCenter::sign_in`] を
//! ワーカースレッドで 1 回呼んで、世代付きの完了を `CompletionSender` で返す。
//! サインインは利用者の操作を待つブロッキング呼び出しなので、UI スレッドでは呼ばない。

use std::sync::Arc;

use crate::contract::{GameCenter, SIGN_IN_TIMEOUT};
use crate::error::GameCenterError;
use fandhe_core::screens::game_center_sign_in::{
    GameCenterSignInState, SignInFailure, finish_request, mark_signing_in, take_request,
};
use fandhe_runtime::CompletionSender;

/// OS 別の [`GameCenter`] 実装を返す。画面の状態型に依存しないため、フレームワークの外のアプリも使える。
/// iOS 以外は `UnsupportedGameCenter`（Android・macOS は保留）。
pub fn platform_game_center() -> Arc<dyn GameCenter> {
    #[cfg(target_os = "ios")]
    return crate::ios::implementation();
    #[cfg(not(target_os = "ios"))]
    return Arc::new(crate::contract::UnsupportedGameCenter);
}

/// 契約の失敗を画面の失敗へ写す。
fn to_failure(e: GameCenterError) -> SignInFailure {
    match e {
        GameCenterError::Unsupported => SignInFailure::Unsupported,
        GameCenterError::NotSignedIn => SignInFailure::NotSignedIn,
        GameCenterError::NotConfigured => SignInFailure::NotConfigured,
        GameCenterError::Restricted => SignInFailure::Restricted,
        GameCenterError::Internal => SignInFailure::Failed,
    }
}

/// 要求があればワーカースレッドで 1 回サインインし、完了を送る。
fn drive(
    state: &GameCenterSignInState,
    sender: &CompletionSender<GameCenterSignInState>,
    game_center: Arc<dyn GameCenter>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    // 次の再描画から `take_request` が `None` を返すようにし、二重に OS へ渡さない。
    let _ = sender.send(Box::new(mark_signing_in));

    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("game-center-sign-in".to_string())
        .spawn(move || {
            let result = game_center.sign_in(SIGN_IN_TIMEOUT).map_err(to_failure);
            let _ = worker_sender.send(Box::new(move |s: &mut GameCenterSignInState| {
                finish_request(s, generation, result);
            }));
        });
    if spawned.is_err() {
        // スレッドを起こせなくても要求を残さない（ボタンが戻らなくなるため）。
        let _ = sender.send(Box::new(move |s: &mut GameCenterSignInState| {
            finish_request(s, generation, Err(SignInFailure::Failed));
        }));
    }
}

/// `registry.rs` から配線される effect ドライバ。
pub fn game_center_sign_in_effect(
    state: &GameCenterSignInState,
    sender: &CompletionSender<GameCenterSignInState>,
) {
    if take_request(state).is_none() {
        return;
    }
    drive(state, sender, platform_game_center());
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe_core::screens::game_center_sign_in::{SIGNED_IN_STATUS, SignInPhase, request};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    struct Fake {
        result: Result<(), GameCenterError>,
        calls: AtomicUsize,
    }

    impl GameCenter for Fake {
        fn sign_in(&self, timeout: Duration) -> Result<(), GameCenterError> {
            assert_eq!(timeout, SIGN_IN_TIMEOUT);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result
        }
    }

    fn fake(result: Result<(), GameCenterError>) -> Arc<Fake> {
        Arc::new(Fake {
            result,
            calls: AtomicUsize::new(0),
        })
    }

    fn channel() -> (
        CompletionSender<GameCenterSignInState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<GameCenterSignInState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 1 回押して drive し、届いた完了（mark と結果）を適用した状態を返す。
    fn run(game_center: Arc<dyn GameCenter>) -> GameCenterSignInState {
        let (sender, rx) = channel();
        let mut s = GameCenterSignInState::default();
        request(&mut s);
        drive(&s, &sender, game_center);
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(5)).expect("完了が届く")(&mut s);
        }
        s
    }

    #[test]
    fn no_request_never_calls_os() {
        let (sender, rx) = channel();
        let f = fake(Ok(()));
        drive(&GameCenterSignInState::default(), &sender, f.clone());
        assert!(rx.try_recv().is_err());
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn one_press_signs_in_once() {
        let f = fake(Ok(()));
        let s = run(f.clone());
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert_eq!(s.phase, SignInPhase::Idle);
        assert_eq!(s.status, SIGNED_IN_STATUS);
        assert!(s.error.is_empty());
    }

    #[test]
    fn each_error_is_shown_as_its_failure() {
        for e in [
            GameCenterError::Unsupported,
            GameCenterError::NotSignedIn,
            GameCenterError::NotConfigured,
            GameCenterError::Restricted,
            GameCenterError::Internal,
        ] {
            let s = run(fake(Err(e)));
            assert!(s.status.is_empty());
            assert_eq!(s.error, to_failure(e).message());
        }
    }

    #[cfg(not(target_os = "ios"))]
    #[test]
    fn platform_implementation_is_unsupported() {
        assert_eq!(
            platform_game_center().sign_in(Duration::ZERO),
            Err(GameCenterError::Unsupported)
        );
    }
}

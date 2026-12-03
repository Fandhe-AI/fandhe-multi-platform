//! 画面の破棄の後、開き直した画面が最初の表示を出し直すことの検査（Issue #1741）。OS の成否は問わない。
#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, mpsc};
use std::time::Duration;

use fandhe_core::screens::audio_play::{AudioPhase, AudioPlayState, OsMediaStatus};
use fandhe_runtime::{CompletionSender, RepaintWaker, teardown::run_screen_drop};

struct NoopWaker;
impl RepaintWaker for NoopWaker {
    fn wake(&self) {}
    fn wake_after(&self, _delay: Duration) {}
}

#[test]
fn reopened_screen_publishes_again() {
    for screen in ["最初の画面", "開き直した画面"] {
        let (tx, rx) = mpsc::channel();
        let sender = CompletionSender::new(tx, Arc::new(NoopWaker));
        let mut state = AudioPlayState {
            phase: AudioPhase::Playing,
            ..Default::default()
        };
        fandhe_cap_now_playing_controls::driver::sync_audio_play(&state, &sender);
        for apply in rx.try_iter() {
            apply(&mut state);
        }
        assert_ne!(state.os_media, OsMediaStatus::Off, "{screen}");
        run_screen_drop();
    }
}

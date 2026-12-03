//! 画面の破棄の後、開き直した画面の最初の要求が通ることの検査（Issue #1750）。OS の開始の成否は問わない。
#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, mpsc};
use std::time::Duration;

use fandhe_core::screens::midi_show::{MidiShowState, start, take_command};
use fandhe_runtime::{CompletionSender, RepaintWaker, teardown::run_screen_drop};

struct NoopWaker;
impl RepaintWaker for NoopWaker {
    fn wake(&self) {}
    fn wake_after(&self, _delay: Duration) {}
}

#[test]
fn first_request_of_reopened_screen_is_taken() {
    for screen in ["最初の画面", "開き直した画面"] {
        let (tx, rx) = mpsc::channel();
        let sender = CompletionSender::new(tx, Arc::new(NoopWaker));
        let mut state = MidiShowState::default();
        start(&mut state);
        fandhe_cap_midi::driver::midi_show_effect(&state, &sender);
        for apply in rx.try_iter() {
            apply(&mut state);
        }
        assert_eq!(take_command(&state), None, "{screen}");
        run_screen_drop();
    }
}

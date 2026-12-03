//! iOS / macOS 向け MIDI 入力実装（Issue #1398 macOS、#1399 iOS）。
//! 本 crate の `driver.rs::platform_midi` の Apple 分岐（`any(target_os = "ios", target_os = "macos")`）
//! から呼ばれる。iOS・macOS とも `apple/fandhe_apple_midi.m`（CoreMIDI、`build.rs` の各分岐が
//! コンパイル）を C ABI で呼ぶ。
//!
//! # 再描画（契約表 4）
//!
//! `.m` のコールバックが結果を sink へ渡した直後、iOS では `fandhe_runtime::request_repaint` で
//! 次フレームを起こす（入力が無いと egui が描画せず、一覧が止まって見えるため）。
//!
//! # 並行性
//!
//! CoreMIDI の操作は `.m` の直列キューで行う。`start` / `stop` は、採番・sink の差し替えとキューへ積むところまでを
//! `SINK` のロックの中で一度に行う（積む順が番号の順になる）。sink の呼び出しと破棄はロックの外で行い、その中から
//! `start` / `stop` を呼べる。演奏内容はログに出さない。`unsafe` は FFI 呼び出しとポインタ→スライスの 2 種に閉じる。

use std::sync::Arc;

use crate::contract::{MidiInput, MidiSink};
use crate::error::MidiError;

/// 現在の OS 向け実装を返す。
pub(crate) fn implementation() -> Arc<dyn MidiInput> {
    Arc::new(AppleMidiInput)
}

struct AppleMidiInput;

impl MidiInput for AppleMidiInput {
    fn start(&self, sink: MidiSink) -> Result<u64, MidiError> {
        Ok(imp::start(sink))
    }

    fn stop_if(&self, number: u64) {
        imp::stop(Some(number));
    }

    fn stop(&self) {
        imp::stop(None);
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use crate::contract::{MidiEvent, MidiSink, notes_from_ump_words};
    use crate::error::MidiError;

    /// 1 回のコールバックで受け付ける最大ワード数（異常値で巨大スライスを作らない）。
    const MAX_WORDS: u32 = 1 << 16;

    /// 今の購読。`.m` の通知は開始の番号（epoch）を伴い、今の購読と違うものは捨てる。
    static SINK: Mutex<Option<Sub>> = Mutex::new(None);

    struct Sub {
        epoch: u64,
        sink: MidiSink,
        /// 開始の結果がまだ届いていない。
        starting: bool,
    }
    /// 最後に振った番号。`SINK` のロックの中で進める。
    static EPOCH: AtomicU64 = AtomicU64::new(0);

    // SAFETY: `apple/fandhe_apple_midi.m` が定義する C ABI（`build.rs` の iOS / macOS 分岐が
    // コンパイル・CoreMIDI をリンクする）。契約は `.m` ファイル冒頭コメントに集約する。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_apple_midi_start(epoch: u64);
        fn fandhe_apple_midi_stop();
    }

    fn lock_sink() -> MutexGuard<'static, Option<Sub>> {
        SINK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 購読を `sink` に置き換え、開始の番号を返す。結果は [`fandhe_rust_midi_sources`] に届く。
    #[allow(unsafe_code)]
    pub(super) fn start(sink: MidiSink) -> u64 {
        let mut current = lock_sink();
        let epoch = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
        let old = current.replace(Sub {
            epoch,
            sink,
            starting: true,
        });
        // SAFETY: 値渡しのみ。`.m` は操作をキューへ積んで戻り、このスレッドから Rust を呼び返さない。
        unsafe { fandhe_apple_midi_start(epoch) };
        drop(current);
        drop(old);
        epoch
    }

    /// 購読を止める。`only` があれば、その番号が今の購読のときだけ止める。
    #[allow(unsafe_code)]
    pub(super) fn stop(only: Option<u64>) {
        let mut current = lock_sink();
        if only.is_some_and(|n| current.as_ref().is_none_or(|s| s.epoch != n)) {
            return;
        }
        let old = current.take();
        // SAFETY: 引数なし。`.m` は操作をキューへ積んで戻り、このスレッドから Rust を呼び返さない。
        unsafe { fandhe_apple_midi_stop() };
        drop(current);
        drop(old);
    }

    /// ロックの外で sink を呼ぶ。受け手なしなら、その購読だけを止める。
    fn deliver(epoch: u64, sink: &MidiSink, event: MidiEvent) {
        let alive = sink(event);
        #[cfg(target_os = "ios")]
        fandhe_runtime::request_repaint();
        if !alive {
            stop(Some(epoch));
        }
    }

    /// 接続数の通知を契約へ写す。開始の結果が「0 台 + 失敗あり」なら開始の失敗（0 台だけなら成功）。
    fn sources_event(starting: bool, sources: usize, failed: usize) -> MidiEvent {
        match (starting, sources, failed) {
            (true, 0, 1..) => MidiEvent::Failed(MidiError::Internal),
            (true, ..) => MidiEvent::Started { sources, failed },
            (false, ..) => MidiEvent::Sources { sources, failed },
        }
    }

    /// `.m` の受信ブロックから、コールバック 1 回につき 1 回呼ばれる。
    #[allow(unsafe_code)]
    #[unsafe(no_mangle)]
    extern "C" fn fandhe_rust_midi_ump(words: *const u32, count: u32, epoch: u64) {
        if words.is_null() || count == 0 || count > MAX_WORDS {
            return;
        }
        // SAFETY: `.m` は `count` 個の `u32` を持つ有効なバッファを渡し、この呼び出しの間だけ
        // 保持する（呼び出し後に解放）。null と長さは上で検証済み。ここでコピーせず読むだけ。
        let slice = unsafe { std::slice::from_raw_parts(words, count as usize) };
        let notes = notes_from_ump_words(slice);
        if notes.is_empty() {
            return;
        }
        let sink = lock_sink()
            .as_ref()
            .filter(|s| s.epoch == epoch)
            .map(|s| s.sink.clone());
        if let Some(sink) = sink {
            deliver(epoch, &sink, MidiEvent::Notes(notes));
        }
    }

    /// `.m` のキューから、開始の結果として 1 回と、接続数が変わるたびに呼ばれる。
    #[allow(unsafe_code)]
    #[unsafe(no_mangle)]
    extern "C" fn fandhe_rust_midi_sources(count: u32, failed: u32, epoch: u64) {
        let target = lock_sink()
            .as_mut()
            .filter(|s| s.epoch == epoch)
            .map(|s| (s.sink.clone(), std::mem::take(&mut s.starting)));
        let Some((sink, starting)) = target else {
            return;
        };
        let event = sources_event(starting, count as usize, failed as usize);
        if matches!(event, MidiEvent::Failed(_)) {
            // 購読を残さない。外してから知らせる。
            stop(Some(epoch));
        }
        deliver(epoch, &sink, event);
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        use super::*;

        /// SINK はプロセス共有のため、触るテストを直列化する。
        static TEST_LOCK: Mutex<()> = Mutex::new(());

        fn subscribe(epoch: u64, sink: MidiSink) {
            *lock_sink() = Some(Sub {
                epoch,
                sink,
                starting: true,
            });
        }

        /// 届いた通知の数を数える sink。
        fn counting(alive: bool) -> (MidiSink, Arc<AtomicUsize>) {
            let seen = Arc::new(AtomicUsize::new(0));
            let s2 = seen.clone();
            let sink: MidiSink = Arc::new(move |_| {
                s2.fetch_add(1, Ordering::SeqCst);
                alive
            });
            (sink, seen)
        }

        #[test]
        fn ump_with_null_zero_or_huge_length_does_not_panic() {
            let _t = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            fandhe_rust_midi_ump(std::ptr::null(), 4, 1);
            let w = [0x2090_3C64u32];
            fandhe_rust_midi_ump(w.as_ptr(), 0, 1);
            fandhe_rust_midi_ump(w.as_ptr(), u32::MAX, 1);
            // SINK 未設定でも valid な入力で panic しない
            fandhe_rust_midi_ump(w.as_ptr(), 1, 1);
            fandhe_rust_midi_sources(3, 0, 1);
        }

        #[test]
        fn stale_epoch_callbacks_are_dropped() {
            let _t = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let (sink, seen) = counting(true);
            subscribe(7, sink);
            let w = [0x2090_3C64u32];
            fandhe_rust_midi_sources(1, 0, 6);
            fandhe_rust_midi_ump(w.as_ptr(), 1, 6);
            assert_eq!(seen.load(Ordering::SeqCst), 0);
            fandhe_rust_midi_sources(1, 0, 7);
            fandhe_rust_midi_ump(w.as_ptr(), 1, 7);
            assert_eq!(seen.load(Ordering::SeqCst), 2);
            stop(None);
        }

        #[test]
        fn stop_with_number_only_stops_that_subscription() {
            let _t = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            subscribe(8, counting(true).0);
            stop(Some(7));
            assert!(lock_sink().is_some());
            stop(Some(8));
            assert!(lock_sink().is_none());
        }

        /// 受け手なし・開始の失敗では、その購読を残さない。
        #[test]
        fn dead_sink_and_failed_start_end_the_subscription() {
            let _t = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            for (alive, sources, failed) in [(false, 1, 0), (true, 0, 1)] {
                let (sink, seen) = counting(alive);
                subscribe(9, sink);
                fandhe_rust_midi_sources(sources, failed, 9);
                assert_eq!(seen.load(Ordering::SeqCst), 1);
                assert!(lock_sink().is_none());
            }
        }

        /// sink を呼ぶ間も、外した sink を破棄する間もロックを持たない（中から `start` / `stop` を呼んでも止まらない）。
        #[test]
        fn sink_is_called_and_dropped_outside_the_lock() {
            struct Probe(Arc<AtomicUsize>);
            impl Probe {
                fn check(&self) {
                    assert!(SINK.try_lock().is_ok(), "ロックを持ったまま");
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            impl Drop for Probe {
                fn drop(&mut self) {
                    self.check();
                }
            }
            let _t = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let n = Arc::new(AtomicUsize::new(0));
            let probe = Probe(n.clone());
            subscribe(
                10,
                Arc::new(move |_| {
                    probe.check();
                    true
                }),
            );
            fandhe_rust_midi_sources(1, 0, 10);
            stop(None);
            assert_eq!(n.load(Ordering::SeqCst), 2);
        }

        #[test]
        fn only_zero_sources_with_failures_is_a_failed_start() {
            assert!(matches!(
                sources_event(true, 0, 2),
                MidiEvent::Failed(MidiError::Internal)
            ));
            for (sources, failed) in [(0, 0), (3, 1)] {
                assert!(matches!(
                    sources_event(true, sources, failed),
                    MidiEvent::Started { sources: s, failed: f } if (s, f) == (sources, failed)
                ));
            }
            assert!(matches!(
                sources_event(false, 0, 2),
                MidiEvent::Sources {
                    sources: 0,
                    failed: 2
                }
            ));
        }
    }
}

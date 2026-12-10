//! macOS / iOS 共用の音声再生実装（iOS は `ios` から使う）。
//! 本 crate の `driver::platform_playback` の macOS・iOS 経路から呼ばれる。
//! `apple/fandhe_apple_media_playback.m`（`AVAudioPlayer`、`build.rs` の macOS / iOS 分岐がコンパイル）を
//! C ABI で呼ぶ薄いラッパーで、世代の採番だけを Rust 側で持つ。戻りコードを契約上のエラーへ写す
//! 純関数は [`result_from_code`]。`unsafe` は extern 呼び出しに閉じ、再生内容はログに出さない。

use std::sync::Arc;

use crate::contract::MediaPlayback;

/// 現在の OS 向け実装を返す。
pub(crate) fn implementation() -> Arc<dyn MediaPlayback> {
    Arc::new(AppleMediaPlayback)
}

struct AppleMediaPlayback;

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod imp {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::contract::{
        MediaPlayback, PlaybackFailure, PlaybackPhase, PlaybackSnapshot, secs_to_ms,
    };
    use crate::error::MediaPlaybackError;

    /// `load` に渡せる WAV の上限（異常に大きい入力を FFI に渡さない）。
    const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;

    /// `load` ごとに進める世代（0 は「player なし」を表すため 1 から）。
    static GENERATION: AtomicU64 = AtomicU64::new(0);

    // SAFETY: `apple/fandhe_apple_media_playback.m` が定義する C ABI（`build.rs` がコンパイル、
    // AVFoundation は既存のリンク）。契約は `.m` 冒頭コメントに集約する。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_apple_media_playback_load(bytes: *const u8, len: usize, generation: u64) -> i32;
        fn fandhe_apple_media_playback_play(generation: u64) -> i32;
        fn fandhe_apple_media_playback_pause(generation: u64) -> i32;
        fn fandhe_apple_media_playback_stop(generation: u64) -> i32;
        fn fandhe_apple_media_playback_snapshot(
            generation: *mut u64,
            phase: *mut i32,
            pos: *mut f64,
            dur: *mut f64,
        );
        fn fandhe_apple_media_playback_shutdown();
    }

    /// `.m` の戻りコードを契約へ写す純関数。0 以外は OS の生値を見ずに固定の種別へ畳む。
    pub(super) fn result_from_code(code: i32) -> Result<(), MediaPlaybackError> {
        match code {
            0 => Ok(()),
            2 => Err(MediaPlaybackError::InvalidInput("media_playback wav")),
            3 => Err(MediaPlaybackError::InvalidInput(
                "media_playback generation",
            )),
            _ => Err(MediaPlaybackError::Internal("media_playback")),
        }
    }

    /// `.m` の phase コードを契約の状態へ写す純関数。未知のコードは成功にせず `Internal` 失敗。
    pub(super) fn phase_from_code(code: i32) -> PlaybackPhase {
        match code {
            0 => PlaybackPhase::Idle,
            1 => PlaybackPhase::Ready,
            2 => PlaybackPhase::Playing,
            3 => PlaybackPhase::Paused,
            4 => PlaybackPhase::Ended,
            5 => PlaybackPhase::Failed(PlaybackFailure::Decode),
            // iOS のみ。背景遷移・割り込みで一時停止した状態（失敗でも終了でもない）。
            6 => PlaybackPhase::Interrupted,
            _ => PlaybackPhase::Failed(PlaybackFailure::Internal),
        }
    }

    impl MediaPlayback for super::AppleMediaPlayback {
        #[allow(unsafe_code)]
        fn load(&self, wav: Arc<[u8]>) -> Result<u64, MediaPlaybackError> {
            if wav.is_empty() || wav.len() > MAX_WAV_BYTES {
                // load 契約（呼ぶたびに旧プレーヤーを解放し旧世代を無効化）を失敗経路でも守る。
                self.shutdown();
                return Err(MediaPlaybackError::InvalidInput("media_playback wav"));
            }
            let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
            // SAFETY: `wav` はこの呼び出しの間生きており、`.m` は同期で NSData へコピーして
            // ポインタを保持しない。長さは上で 1..=MAX_WAV_BYTES に検証済み。
            let code =
                unsafe { fandhe_apple_media_playback_load(wav.as_ptr(), wav.len(), generation) };
            result_from_code(code).map(|()| generation)
        }

        #[allow(unsafe_code)]
        fn play(&self, generation: u64) -> Result<(), MediaPlaybackError> {
            // SAFETY: 値渡しの引数のみ。`.m` は 1 本のミューテックスの内側で処理する。
            result_from_code(unsafe { fandhe_apple_media_playback_play(generation) })
        }

        #[allow(unsafe_code)]
        fn pause(&self, generation: u64) -> Result<(), MediaPlaybackError> {
            // SAFETY: 同上。
            result_from_code(unsafe { fandhe_apple_media_playback_pause(generation) })
        }

        #[allow(unsafe_code)]
        fn stop(&self, generation: u64) -> Result<(), MediaPlaybackError> {
            // SAFETY: 同上。
            result_from_code(unsafe { fandhe_apple_media_playback_stop(generation) })
        }

        #[allow(unsafe_code)]
        fn snapshot(&self) -> PlaybackSnapshot {
            let (mut generation, mut phase, mut pos, mut dur) = (0u64, 0i32, -1.0f64, -1.0f64);
            // SAFETY: 4 つの出力先はこの呼び出し中のみ有効なスタック上の値で、`.m` は必ず 1 回ずつ書く。
            unsafe {
                fandhe_apple_media_playback_snapshot(
                    &mut generation,
                    &mut phase,
                    &mut pos,
                    &mut dur,
                )
            };
            PlaybackSnapshot {
                generation,
                phase: phase_from_code(phase),
                position_ms: secs_to_ms(pos),
                duration_ms: secs_to_ms(dur),
            }
        }

        #[allow(unsafe_code)]
        fn shutdown(&self) {
            // SAFETY: 引数なし。`.m` 側は冪等で、旧 player を止めて解放する。
            unsafe { fandhe_apple_media_playback_shutdown() };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[cfg(target_os = "macos")]
        use crate::contract::demo_wav;
        #[cfg(target_os = "macos")]
        use std::sync::atomic::AtomicI32;

        /// `.m` の player は 1 プロセスに 1 つなので、それに触る試験を直列にする。
        #[cfg(target_os = "macos")]
        static DEVICE: std::sync::Mutex<()> = std::sync::Mutex::new(());

        // SAFETY: `.m` の試験専用の差し込み口（契約は `.m` 冒頭コメント）。
        #[cfg(target_os = "macos")]
        #[allow(unsafe_code)]
        unsafe extern "C" {
            fn fandhe_apple_media_playback_set_activate_hook(
                hook: Option<extern "C" fn(i32) -> i32>,
            );
            fn fandhe_apple_media_playback_interrupt_for_test();
        }

        #[test]
        fn codes_map_to_contract_errors() {
            assert!(result_from_code(0).is_ok());
            assert!(matches!(
                result_from_code(2),
                Err(MediaPlaybackError::InvalidInput("media_playback wav"))
            ));
            assert!(matches!(
                result_from_code(3),
                Err(MediaPlaybackError::InvalidInput(
                    "media_playback generation"
                ))
            ));
            assert!(matches!(
                result_from_code(1),
                Err(MediaPlaybackError::Internal(_))
            ));
            assert!(matches!(
                result_from_code(99),
                Err(MediaPlaybackError::Internal(_))
            ));
            assert_eq!(
                phase_from_code(5),
                PlaybackPhase::Failed(PlaybackFailure::Decode)
            );
            assert_eq!(phase_from_code(6), PlaybackPhase::Interrupted);
            assert_eq!(
                phase_from_code(42),
                PlaybackPhase::Failed(PlaybackFailure::Internal)
            );
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn load_rejects_invalid_and_stale_generation() {
            let _device = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
            let p = super::super::AppleMediaPlayback;
            let old = p.load(demo_wav()).expect("load");
            assert!(matches!(
                p.load(Arc::from(Vec::<u8>::new())),
                Err(MediaPlaybackError::InvalidInput("media_playback wav"))
            ));
            assert!(p.play(old).is_err(), "入力不正の load でも旧世代は無効");
            // デコードできないバイト列は成功にならない。
            assert!(p.load(Arc::from(vec![1u8, 2, 3, 4])).is_err());
            let g = p.load(demo_wav()).expect("load");
            assert!(p.play(g + 100).is_err(), "古い・別世代は拒否");
            assert!(p.pause(g).is_ok() && p.stop(g).is_ok());
            assert_eq!(p.snapshot().phase, PlaybackPhase::Ready);
            assert!(p.stop(g).is_ok());
            p.shutdown();
            assert!(p.stop(g).is_err(), "解放後の世代は拒否");
        }

        /// 有効化の間に差し込む操作（0 = なし、1 = load、2 = stop、3 = pause、4 = 中断）。
        #[cfg(target_os = "macos")]
        static ACTION: AtomicI32 = AtomicI32::new(0);
        /// 0 以外なら有効化を失敗させる。
        #[cfg(target_os = "macos")]
        static FAIL: AtomicI32 = AtomicI32::new(0);
        /// stop・pause を送る世代。
        #[cfg(target_os = "macos")]
        static TARGET: AtomicU64 = AtomicU64::new(0);
        /// 差し込み口が見た g_lock（-1 = 呼ばれていない、0 = 空き、1 = 取られていた）。
        #[cfg(target_os = "macos")]
        static HELD: AtomicI32 = AtomicI32::new(-1);

        /// 有効化の間に ACTION を行う（g_lock が空いているときだけ。取られていたら自己デッドロックになる）。
        #[cfg(target_os = "macos")]
        #[allow(unsafe_code)]
        extern "C" fn during_activation(held: i32) -> i32 {
            HELD.store(held, Ordering::SeqCst);
            if held == 0 {
                let p = super::super::AppleMediaPlayback;
                let g = TARGET.load(Ordering::SeqCst);
                match ACTION.load(Ordering::SeqCst) {
                    1 => drop(p.load(demo_wav()).expect("reload")),
                    2 => p.stop(g).expect("stop"),
                    3 => p.pause(g).expect("pause"),
                    // SAFETY: 引数なし。`.m` が g_lock の内側で処理する。
                    4 => unsafe { fandhe_apple_media_playback_interrupt_for_test() },
                    _ => {}
                }
            }
            FAIL.load(Ordering::SeqCst)
        }

        /// 読み込んだ世代を、有効化の間に `action` を差し込んで play し、結果と直後の状態を返す。
        /// `resume` なら先に再生して中断し、Interrupted からの再開にする。
        #[cfg(target_os = "macos")]
        #[allow(unsafe_code)]
        fn play_with(
            action: i32,
            fail: bool,
            resume: bool,
        ) -> (u64, Result<(), MediaPlaybackError>, PlaybackSnapshot) {
            let p = super::super::AppleMediaPlayback;
            let g = p.load(demo_wav()).expect("load");
            if resume {
                p.play(g).expect("play");
                // SAFETY: 引数なし。`.m` が g_lock の内側で処理する。
                unsafe { fandhe_apple_media_playback_interrupt_for_test() };
                assert_eq!(p.snapshot().phase, PlaybackPhase::Interrupted);
            }
            ACTION.store(action, Ordering::SeqCst);
            FAIL.store(i32::from(fail), Ordering::SeqCst);
            TARGET.store(g, Ordering::SeqCst);
            HELD.store(-1, Ordering::SeqCst);
            // SAFETY: 渡す関数は 'static で、play の後に外す。
            unsafe { fandhe_apple_media_playback_set_activate_hook(Some(during_activation)) };
            let r = p.play(g);
            // SAFETY: 同上。
            unsafe { fandhe_apple_media_playback_set_activate_hook(None) };
            assert_eq!(HELD.load(Ordering::SeqCst), 0, "有効化は g_lock の外");
            let snap = p.snapshot();
            p.shutdown();
            (g, r, snap)
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn play_activates_outside_lock_and_rechecks_generation() {
            let _device = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
            for fail in [false, true] {
                let (g, r, snap) = play_with(1, fail, false);
                assert!(
                    matches!(
                        r,
                        Err(MediaPlaybackError::InvalidInput(
                            "media_playback generation"
                        ))
                    ),
                    "世代の変化は有効化の失敗より先（fail = {fail}）"
                );
                assert!(snap.generation > g && snap.phase == PlaybackPhase::Ready);
            }
        }

        /// 有効化の間に来た同じ世代の stop・pause・中断は後勝ち。play は始めず `Ok`、状態はその操作の結果。
        #[cfg(target_os = "macos")]
        #[test]
        fn play_yields_to_stop_pause_interrupt_during_activation() {
            let _device = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
            for (action, phase) in [
                (2, PlaybackPhase::Ready),
                (3, PlaybackPhase::Paused),
                (4, PlaybackPhase::Interrupted),
            ] {
                let (g, r, snap) = play_with(action, false, false);
                assert!(r.is_ok(), "取り消しは失敗ではない（action = {action}）");
                assert_eq!(
                    (snap.generation, snap.phase),
                    (g, phase),
                    "action = {action}"
                );
            }
            // 中断から再開する play も、有効化の間の中断で取り消す（背景で鳴らさない）。
            let (_, r, snap) = play_with(4, false, true);
            assert!(r.is_ok() && snap.phase == PlaybackPhase::Interrupted);
            // 有効化の失敗は取り消しより先。状態は stop の結果のまま。
            let (_, r, snap) = play_with(2, true, false);
            assert!(matches!(r, Err(MediaPlaybackError::Internal(_))));
            assert_eq!(snap.phase, PlaybackPhase::Ready);
        }
    }
}

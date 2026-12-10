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
            fn fandhe_apple_media_playback_set_activate_hook(hook: Option<extern "C" fn(i32)>);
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

        /// 差し込み口が見た g_lock（-1 = 呼ばれていない、0 = 空き、1 = 取られていた）。
        #[cfg(target_os = "macos")]
        static HELD: AtomicI32 = AtomicI32::new(-1);

        /// 有効化の間に load する（g_lock が空いているときだけ。取られていたら自己デッドロックになる）。
        #[cfg(target_os = "macos")]
        extern "C" fn reload_during_activation(held: i32) {
            HELD.store(held, Ordering::SeqCst);
            if held == 0 {
                super::super::AppleMediaPlayback
                    .load(demo_wav())
                    .expect("reload");
            }
        }

        #[cfg(target_os = "macos")]
        #[test]
        #[allow(unsafe_code)]
        fn play_activates_outside_lock_and_rechecks_generation() {
            let _device = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
            let p = super::super::AppleMediaPlayback;
            let g = p.load(demo_wav()).expect("load");
            HELD.store(-1, Ordering::SeqCst);
            // SAFETY: 渡す関数は 'static で、試験の終わりに外す。
            unsafe {
                fandhe_apple_media_playback_set_activate_hook(Some(reload_during_activation))
            };
            let r = p.play(g);
            // SAFETY: 同上。
            unsafe { fandhe_apple_media_playback_set_activate_hook(None) };
            assert_eq!(HELD.load(Ordering::SeqCst), 0, "有効化は g_lock の外");
            assert!(
                matches!(
                    r,
                    Err(MediaPlaybackError::InvalidInput(
                        "media_playback generation"
                    ))
                ),
                "有効化の間に世代が変わった play は世代不一致"
            );
            let snap = p.snapshot();
            assert!(snap.generation > g && snap.phase == PlaybackPhase::Ready);
            p.shutdown();
        }
    }
}

//! Phase 11（親 #1090）型サンプル「触覚フィードバック」（Issue #1091）の effect ドライバ。
//! `fandhe_core::screens::haptics_tap`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::Haptics` で OS へ軽い振動 1 回を要求して `CompletionSender`
//! 経由で結果を返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//!
//! Web（wasm32）は `web.rs` の `WebHaptics`（`navigator.vibrate`。#1490 で `fandhe-web-dom` から移した）を返し、
//! DOM 出力（`fandhe-web-dom` の `mount_with_effect`）には wasm32 版の effect（`Applier` 版）を渡す。
//! 契約（`Ok` の意味・`Unsupported` の条件・連打）の SSOT は `crate::contract`。
//!
//! # スレッド
//!
//! macOS / iOS は AppKit / UIKit が main スレッド前提のため、呼ばれたスレッド（egui の
//! update ループ = main）でそのまま呼ぶ（`.m` 側は main 以外なら触れずに失敗を返す）。
//! Android の `Vibrator` はスレッド制約が無く、JNI で同期に呼ぶ。Windows は WinRT の `.get()` が
//! 同期待ちになるため、UI を止めないようワーカースレッドで呼ぶ
//! （`fandhe-cap-speech-recognition` の `windows.rs` と同じ）。
//!
//! # 対応 OS
//!
//! macOS / iOS: `apple::AppleHaptics`、Windows: `windows::
//! WindowsHaptics`、Android: `crate::android::AndroidHaptics`、Web: `web::WebHaptics`。それ以外（Linux）は
//! `UnsupportedHaptics` 固定（ダミーの成功実装へは倒さない）。

use std::sync::Arc;

use crate::contract::Haptics;
use crate::error::HapticsError;
use fandhe_core::screens::haptics_tap::{
    HapticsTapState, TapFailure, finish_tap, mark_sending, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた `Haptics` 実装を返す（プロセスで 1 個）。
///
/// 画面の状態型に依存しない入口。フレームワークの外のアプリはこれで OS 実装を取得し、effect を自分で書く
/// （`docs/architecture/consumer-app-structure.md` §8.2）。
pub fn platform_haptics() -> Arc<dyn Haptics> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn Haptics>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                Arc::new(crate::apple::AppleHaptics)
            }
            #[cfg(target_os = "windows")]
            {
                Arc::new(crate::windows::WindowsHaptics)
            }
            #[cfg(target_os = "ios")]
            {
                Arc::new(crate::apple::AppleHaptics)
            }
            #[cfg(target_os = "android")]
            {
                Arc::new(crate::android::AndroidHaptics)
            }
            #[cfg(target_arch = "wasm32")]
            {
                Arc::new(crate::web::WebHaptics)
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "ios",
                target_os = "android",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(crate::contract::UnsupportedHaptics)
            }
        })
        .clone()
}

/// `HapticsError` を画面の失敗種別へ写す。内部構造は `fandhe-core` へ漏らさず、
/// `Unsupported` 以外は `Display` の文言のみを転送する（security.md A09）。
fn to_failure(e: HapticsError) -> TapFailure {
    match e {
        HapticsError::Unsupported => TapFailure::Unsupported,
        other => TapFailure::Failed(other.to_string()),
    }
}

/// 要求 1 件を処理して完了を送る（テストから任意の実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &HapticsTapState,
    sender: &CompletionSender<HapticsTapState>,
    haptics: Arc<dyn Haptics>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;

    // 次の再描画から `take_request` が `None` を返すようにし、二重に OS へ渡さない。
    // 受信側のドロップ（アプリ終了中）による送信失敗は無視してよい。
    let _ = sender.send(Box::new(mark_sending));

    #[cfg(target_os = "windows")]
    {
        let worker_sender = sender.clone();
        let spawned = std::thread::Builder::new()
            .name("haptics-tap".to_string())
            .spawn(move || {
                let result = haptics.tap().map_err(to_failure);
                let _ = worker_sender.send(Box::new(move |s: &mut HapticsTapState| {
                    finish_tap(s, generation, result);
                }));
            });
        if spawned.is_err() {
            // スレッドを起こせなくても要求を残さない（ボタンが戻らなくなるため）。
            let _ = sender.send(Box::new(move |s: &mut HapticsTapState| {
                finish_tap(
                    s,
                    generation,
                    Err(TapFailure::Failed(HapticsError::Internal.to_string())),
                );
            }));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let result = haptics.tap().map_err(to_failure);
        let _ = sender.send(Box::new(move |s: &mut HapticsTapState| {
            finish_tap(s, generation, result);
        }));
    }
}

/// `registry.rs` の `effect` 区画から `haptics_tap` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn haptics_tap_effect(state: &HapticsTapState, sender: &CompletionSender<HapticsTapState>) {
    drive(state, sender, platform_haptics());
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。`vibrate` は同期 API なので、
/// 要求 1 件を同じ呼び出しの中で済ませ、`mark_sending` → `finish_tap` を 1 回の `apply` にまとめる。
#[cfg(target_arch = "wasm32")]
pub fn haptics_tap_effect(
    state: &HapticsTapState,
    applier: &fandhe_platform_web::Applier<HapticsTapState>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    let result = platform_haptics().tap().map_err(to_failure);
    applier.apply(move |s| {
        mark_sending(s);
        finish_tap(s, generation, result);
    });
}

/// Java 側 `HapticsHelper.tap` の戻り値（0 = 要求を渡した / 1 = 振動子なし /
/// それ以外 = 失敗）を契約のエラー種別へ写す。ホストでも検証できるよう OS 非依存の純関数。
#[cfg_attr(
    not(any(target_os = "android", all(test, not(target_arch = "wasm32")))),
    allow(dead_code)
)]
pub(crate) fn decode_haptics_result(code: i32) -> Result<(), HapticsError> {
    match code {
        0 => Ok(()),
        1 => Err(HapticsError::Unsupported),
        _ => Err(HapticsError::Internal),
    }
}

/// `SupportedFeedback` の波形 ID 列から使う要素の添字を選ぶ（Windows 実装の判定ロジック。
/// 実機なしで検証できるよう OS 非依存の純関数にしてある）。`click` と一致するものだけを選ぶ。
/// 無ければ `None`（呼び出し側が `Unsupported` にする）。先頭波形などへは落とさない
/// （長い・連続する振動が止まらず `tap` の「軽い単発」契約を破るため）。
#[cfg_attr(
    not(any(target_os = "windows", all(test, not(target_arch = "wasm32")))),
    allow(dead_code)
)]
pub(crate) fn select_feedback_index(waveforms: &[u16], click: u16) -> Option<usize> {
    waveforms.iter().position(|w| *w == click)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedHaptics;
    use fandhe_core::screens::haptics_tap::{REQUESTED_STATUS, UNSUPPORTED_STATUS, tap};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<HapticsTapState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<HapticsTapState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    struct Fake(Result<(), fn() -> HapticsError>);

    impl Haptics for Fake {
        fn tap(&self) -> Result<(), HapticsError> {
            self.0.map_err(|f| f())
        }
    }

    /// 要求を立てて `drive` し、届いた完了をすべて適用した状態を返す。
    /// Windows のワーカー経路でも完了が届くまで待つ。
    fn run(haptics: Arc<dyn Haptics>) -> HapticsTapState {
        let (sender, rx) = sender_with_channel();
        let mut state = HapticsTapState::default();
        tap(&mut state);
        drive(&state, &sender, haptics);
        for _ in 0..2 {
            let c = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("mark_sending と完了が届く");
            c(&mut state);
        }
        state
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1490）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebHaptics)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    #[test]
    fn drive_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        drive(&HapticsTapState::default(), &sender, Arc::new(Fake(Ok(()))));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn success_reports_requested() {
        let state = run(Arc::new(Fake(Ok(()))));
        assert_eq!(state.status, REQUESTED_STATUS);
        assert_eq!(state.error, "");
    }

    #[test]
    fn unsupported_is_failure_not_success() {
        let state = run(Arc::new(UnsupportedHaptics));
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert!(!state.status.contains("要求しました"));
        assert_eq!(
            state.phase,
            fandhe_core::screens::haptics_tap::HapticsPhase::Idle
        );
    }

    #[test]
    fn internal_error_is_failure_with_prefix() {
        let state = run(Arc::new(Fake(Err(|| HapticsError::Internal))));
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        assert_eq!(state.status, "");
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    )))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        assert!(matches!(
            platform_haptics().tap(),
            Err(HapticsError::Unsupported)
        ));
    }

    #[test]
    fn decode_haptics_result_maps_codes() {
        assert!(decode_haptics_result(0).is_ok());
        assert!(matches!(
            decode_haptics_result(1),
            Err(HapticsError::Unsupported)
        ));
        assert!(matches!(
            decode_haptics_result(2),
            Err(HapticsError::Internal)
        ));
        assert!(matches!(
            decode_haptics_result(-1),
            Err(HapticsError::Internal)
        ));
    }

    #[test]
    fn select_feedback_only_click_else_none() {
        assert_eq!(select_feedback_index(&[], 7), None);
        assert_eq!(select_feedback_index(&[3, 7, 9], 7), Some(1));
        assert_eq!(select_feedback_index(&[3, 9], 7), None);
    }
}

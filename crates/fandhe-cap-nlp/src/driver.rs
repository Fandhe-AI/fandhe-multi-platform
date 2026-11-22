//! Phase 11（親 #1093）型サンプル「単語分割」（Issue #1094）の effect ドライバ。
//! `fandhe_core::screens::nlp_segment`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::WordSegmenter` で OS の単語分割を呼んで `CompletionSender` 経由で
//! 結果を返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//!
//! Web（wasm32）は `web.rs` の `WebWordSegmenter`（`Intl.Segmenter`、#1094。#1490 で `fandhe-web-dom` から移した）を返し、
//! DOM 出力（`fandhe-web-dom` の `mount_with_effect`）には wasm32 版の effect（`Applier` 版）を渡す。契約（結果の形・失敗の区別）の SSOT は
//! `crate::contract`。
//!
//! # スレッド
//!
//! macOS / iOS の `NLTokenizer`・Windows の `WordsSegmenter`・Android の `BreakIterator`
//! （JNI 経由）・Web の `Intl.Segmenter` はいずれも同期 API で、呼び出しごとに
//! 分割器を作り共有状態を持たない。ワーカーは使わず、呼ばれたスレッド（egui の update）で
//! 同期に呼んで完了を 1 件送る。要求は完了の適用（次フレーム先頭）までに effect が
//! もう一度走っても、世代照合つきの `finish_segment` が二重適用を防ぐ。
//!
//! # 対応 OS
//!
//! macOS / iOS: [`crate::apple::AppleWordSegmenter`]、Windows:
//! [`crate::windows::WindowsWordSegmenter`]、Android:
//! `android::AndroidWordSegmenter`（#1095）、Web: `web::WebWordSegmenter`。それ以外（Linux）は
//! `UnsupportedWordSegmenter` 固定（ダミーの成功実装へは倒さない）。

use std::sync::Arc;

use crate::contract::{WordSegmenter, normalize_words};
use crate::error::NlpError;
use fandhe_core::screens::nlp_segment::{
    NlpSegmentState, SegmentFailure, finish_segment, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた `WordSegmenter` 実装を返す（プロセスで 1 個）。
///
/// 画面の状態型に依存しない入口。フレームワークの外のアプリはこれで OS 実装を取得し、effect を自分で書く
/// （`docs/architecture/consumer-app-structure.md` §8.2）。
pub fn platform_nlp() -> Arc<dyn WordSegmenter> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn WordSegmenter>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            {
                Arc::new(crate::apple::AppleWordSegmenter)
            }
            #[cfg(target_os = "windows")]
            {
                Arc::new(crate::windows::WindowsWordSegmenter)
            }
            #[cfg(target_os = "android")]
            {
                Arc::new(crate::android::AndroidWordSegmenter)
            }
            #[cfg(target_arch = "wasm32")]
            {
                Arc::new(crate::web::WebWordSegmenter)
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "windows",
                target_os = "android",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(crate::contract::UnsupportedWordSegmenter)
            }
        })
        .clone()
}

/// Android の `NlpHelper.segment` の戻り値（トークンを U+0000 で連結した文字列。
/// 入力は `validate_input` が NUL を拒否済みでトークンは入力の部分文字列のため、NUL は
/// 区切りとして曖昧にならない。null は Java 側の失敗）をトークン列へ写す。
/// 写像だけを OS 非依存の純関数にして、ホストでテストする。
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn decode_android_tokens(raw: Option<String>) -> Result<Vec<String>, NlpError> {
    let raw = raw.ok_or(NlpError::Internal)?;
    Ok(normalize_words(raw.split('\0')))
}

/// `NlpError` を画面の失敗種別へ写す。内部構造は `fandhe-core` へ漏らさず、
/// `Unsupported` / `InvalidInput` 以外は `Display` の文言のみを転送する（security.md A09）。
fn to_failure(e: NlpError) -> SegmentFailure {
    match e {
        NlpError::Unsupported => SegmentFailure::Unsupported,
        NlpError::InvalidInput => SegmentFailure::InvalidInput,
        other => SegmentFailure::Failed(other.to_string()),
    }
}

/// 要求 1 件を処理して完了を送る（テストから任意の実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &NlpSegmentState,
    sender: &CompletionSender<NlpSegmentState>,
    segmenter: Arc<dyn WordSegmenter>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    let result = segmenter.segment(&request.text).map_err(to_failure);
    // 受信側のドロップ（アプリ終了中）による送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut NlpSegmentState| {
        finish_segment(s, generation, result);
    }));
}

/// `registry.rs` の `effect` 区画から `nlp_segment` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn nlp_segment_effect(state: &NlpSegmentState, sender: &CompletionSender<NlpSegmentState>) {
    drive(state, sender, platform_nlp());
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。分割は同期 API なので、
/// 要求 1 件を同じ呼び出しの中で済ませ、世代照合つきの `finish_segment` で返す。
#[cfg(target_arch = "wasm32")]
pub fn nlp_segment_effect(
    state: &NlpSegmentState,
    applier: &fandhe_platform_web::Applier<NlpSegmentState>,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    let result = platform_nlp().segment(&request.text).map_err(to_failure);
    applier.apply(move |s| finish_segment(s, generation, result));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedWordSegmenter;
    use fandhe_core::screens::nlp_segment::{INVALID_INPUT_STATUS, UNSUPPORTED_STATUS, segment};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<NlpSegmentState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<NlpSegmentState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    struct Fake(Result<Vec<String>, fn() -> NlpError>);

    impl WordSegmenter for Fake {
        fn segment(&self, _text: &str) -> Result<Vec<String>, NlpError> {
            self.0.clone().map_err(|f| f())
        }
    }

    /// 入力で要求を立てて `drive` し、届いた完了を適用した状態を返す。
    fn run(input: &str, segmenter: Arc<dyn WordSegmenter>) -> NlpSegmentState {
        let (sender, rx) = sender_with_channel();
        let mut state = NlpSegmentState {
            input: input.to_string(),
            ..Default::default()
        };
        segment(&mut state);
        drive(&state, &sender, segmenter);
        let c = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("完了が届く");
        c(&mut state);
        state
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1490）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(crate::web::", "WebWordSegmenter)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    #[test]
    fn drive_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        drive(
            &NlpSegmentState::default(),
            &sender,
            Arc::new(Fake(Ok(vec![]))),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn success_shows_count_equal_to_list_length() {
        let state = run("a b", Arc::new(Fake(Ok(vec!["a".into(), "b".into()]))));
        assert_eq!(state.status, "2 語");
        assert_eq!(state.words, ["a", "b"]);
        assert_eq!(state.error, "");
    }

    #[test]
    fn unsupported_is_failure_not_success_even_for_empty_input() {
        for input in ["", "hello"] {
            let state = run(input, Arc::new(UnsupportedWordSegmenter));
            assert_eq!(state.error, UNSUPPORTED_STATUS);
            assert_eq!(state.status, "");
        }
    }

    #[test]
    fn invalid_input_and_internal_are_mapped() {
        let state = run("x", Arc::new(Fake(Err(|| NlpError::InvalidInput))));
        assert_eq!(state.error, INVALID_INPUT_STATUS);
        let state = run("x", Arc::new(Fake(Err(|| NlpError::Internal))));
        assert_eq!(state.error, "失敗しました: 内部エラーが発生しました: nlp");
        assert_eq!(state.status, "");
    }

    /// 実 OS 実装でも上限超過は OS を呼ぶ前に弾かれ、失敗として表示される。
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    #[test]
    fn real_implementation_rejects_over_limit_input() {
        let state = run(
            &"a".repeat(crate::contract::MAX_INPUT_CHARS + 1),
            platform_nlp(),
        );
        assert_eq!(state.error, INVALID_INPUT_STATUS);
    }

    /// 非対応 OS の実装は入力に関わらず `Unsupported`（空入力も成功にしない）。
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    #[test]
    fn fallback_implementation_is_unsupported() {
        let state = run("", platform_nlp());
        assert_eq!(state.error, UNSUPPORTED_STATUS);
    }

    #[test]
    fn decode_android_tokens_maps_null_and_filters() {
        assert!(matches!(
            decode_android_tokens(None),
            Err(NlpError::Internal)
        ));
        assert_eq!(decode_android_tokens(Some(String::new())).unwrap().len(), 0);
        assert_eq!(
            decode_android_tokens(Some("Hello\0,\0 \0世界".into())).unwrap(),
            ["Hello", "世界"]
        );
    }
}

//! haptics の Web 経路（親 #1090、Issue #1091。#1490 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 同期の入口 [`WebHaptics`]: `driver::platform_haptics()` の wasm32 分岐が返し、`navigator.vibrate` で軽い振動を
//! 1 回要求する。`#[fandhe::main]`（egui の canvas）のアプリと、`driver` の wasm32 版の画面 effect（DOM 出力）の両方が使う。
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//!
//! # ブラウザ側の制約
//!
//! - `navigator.vibrate` が無い環境（Safari・Firefox デスクトップ等）・`window` が無い環境は `Unsupported`。
//!   web-sys の型上は常に存在するため、`Reflect` で関数として実在するかを境界で確かめる（security.md A03）
//! - `vibrate` が `false` を返した（ユーザー操作の欠如・iframe 制限など）ときは `Internal`（成功にしない）
//! - `Ok` は「要求を渡した」まで。振動子の有無・サイレント設定は検知できない
//! - `vibrate` は同期 API。呼び出しの中で完了まで済む
//!
//! 例外・内部情報は `console` へ出さない（security.md A09）。

use crate::error::HapticsError;

/// `navigator.vibrate` の有無と戻り値を契約の結果へ写す純関数（ブラウザ API を呼ばないため native からもテストできる）。
pub(crate) fn classify(has_vibrate: bool, accepted: bool) -> Result<(), HapticsError> {
    if !has_vibrate {
        return Err(HapticsError::Unsupported);
    }
    if !accepted {
        return Err(HapticsError::Internal);
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::WebHaptics;

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::Reflect;
    use wasm_bindgen::JsValue;

    use super::classify;
    use crate::contract::Haptics;
    use crate::error::HapticsError;

    /// 「軽い 1 回」として振動させる長さ（ミリ秒）。Android の標準的な軽い触覚（10〜20ms）に合わせる。
    const VIBRATE_MS: u32 = 15;

    /// 同期の入口の Web 実装。状態を持たない（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebHaptics;

    impl Haptics for WebHaptics {
        fn tap(&self) -> Result<(), HapticsError> {
            let Some(window) = web_sys::window() else {
                return classify(false, false);
            };
            let navigator = window.navigator();
            let navigator_value: JsValue = navigator.clone().into();
            let has_vibrate = Reflect::get(&navigator_value, &JsValue::from_str("vibrate"))
                .map(|v| v.is_function())
                .unwrap_or(false);
            // 無い環境では呼ばない（存在しない関数の呼び出しで例外になるのを避ける）。
            let accepted = has_vibrate && navigator.vibrate_with_duration(VIBRATE_MS);
            classify(has_vibrate, accepted)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_vibrate_is_unsupported() {
        assert_eq!(classify(false, false), Err(HapticsError::Unsupported));
        assert_eq!(classify(false, true), Err(HapticsError::Unsupported));
    }

    #[test]
    fn rejected_vibrate_is_failure_not_success() {
        assert_eq!(classify(true, false), Err(HapticsError::Internal));
    }

    #[test]
    fn accepted_vibrate_is_ok() {
        assert_eq!(classify(true, true), Ok(()));
    }
}

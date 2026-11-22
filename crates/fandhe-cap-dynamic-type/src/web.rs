//! dynamic-type の Web 経路（Issue #915。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebTextScale`]: `driver::platform_dynamic_type()` の wasm32 分岐が返す。
//!   `getComputedStyle(document.documentElement).fontSize`（ブラウザの既定フォントサイズ。`medium` = 100% のとき 16px）を
//!   16 で割った倍率。`#[fandhe::main]`（egui の canvas）のアプリと DOM 出力の画面 effect の両方が使う
//! - 画面側 [`watch_root`]: DOM 出力の画面 effect が、`document.documentElement` の `ResizeObserver` で読み直す
//!
//! # 倍率を Rust 側から再適用しない理由（DOM 出力）
//!
//! DOM 出力の見出し・本文は UA 既定（`h1 { font-size: 2em }` 等、`em`/`rem` 相当）を継承するため、ブラウザ自身が
//! 既定フォントサイズの変更をテキストへ反映済み（`fandhe-web-dom` の `html.rs`/`dom_tree.rs` に `font-size` の px 固定が
//! 無いことを同 crate のテスト `dom_output_has_no_pixel_font_size` で固定する）。root へ倍率を掛け直すと二重拡大になるため、
//! 読んだ値は状態の表示用にのみ使う。egui の canvas へ倍率を反映するかはアプリの判断（`HostView::set_zoom_factor`）。
//!
//! # 再読込は `ResizeObserver`
//!
//! 既定フォントサイズの変更に対応する `resize`/media query は無いため、`document.documentElement` を `ResizeObserver` で
//! 監視する（フォントサイズ変更でテキストが再流し込みされ、高さが変わることを利用する）。非対応ブラウザでは初回読み取りのみ。
//!
//! # 結果の写像
//!
//! `window`・`document`・root 要素・`getComputedStyle` が取れなければ `Unsupported`、値を解釈できなければ `Internal`
//! （`1.0` に化けさせない、security.md A04）。例外の詳細（`message`）は `console` へ出さない（A09）。

/// CSS 既定フォントサイズ（`medium`、ブラウザ設定 100% のときの root `font-size`）。
const DEFAULT_ROOT_FONT_PX: f32 = 16.0;

/// `getComputedStyle(document.documentElement).fontSize`（例 `"20px"`）を倍率へ写す純関数
/// （ブラウザ API を呼ばないため native からもテストできる）。`px` 以外の単位・非有限・0 以下の値は `None`。
pub(crate) fn scale_from_font_size(value: &str) -> Option<f32> {
    let px: f32 = value.trim().strip_suffix("px")?.trim().parse().ok()?;
    (px.is_finite() && px > 0.0).then_some(px / DEFAULT_ROOT_FONT_PX)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebTextScale, watch_root};

#[cfg(target_arch = "wasm32")]
mod browser {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::scale_from_font_size;
    use crate::contract::TextScale;
    use crate::error::DynamicTypeError;

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    /// 値域への丸めは契約の `read_scale` が行う。
    pub(crate) struct WebTextScale;

    impl TextScale for WebTextScale {
        fn scale_factor(&self) -> Result<f32, DynamicTypeError> {
            let window = web_sys::window().ok_or(DynamicTypeError::Unsupported)?;
            let document = window.document().ok_or(DynamicTypeError::Unsupported)?;
            let root = document
                .document_element()
                .ok_or(DynamicTypeError::Unsupported)?;
            let style = window
                .get_computed_style(&root)
                .map_err(|_| DynamicTypeError::Unsupported)?
                .ok_or(DynamicTypeError::Unsupported)?;
            let value = style
                .get_property_value("font-size")
                .map_err(|_| DynamicTypeError::Internal)?;
            scale_from_font_size(&value).ok_or(DynamicTypeError::Internal)
        }
    }

    /// `document.documentElement` の大きさが変わるたびに `on_resize` を呼ぶ。登録できなければ何もしない。
    ///
    /// root 要素はページ生存中不変なので、監視対象を取り直さず `Closure` と observer を `forget` して生存させる
    /// （1 マウントにつき 1 件の固定天井）。
    // ponytail: マウント単位の解放が無いためリークはページ寿命に固定される。天井を超えるなら `on_mount_release` で外す形に上げる。
    pub(crate) fn watch_root(on_resize: impl FnMut() + 'static) {
        let Some(root) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.document_element())
        else {
            return;
        };
        let closure = Closure::<dyn FnMut()>::new(on_resize);
        if let Ok(observer) = web_sys::ResizeObserver::new(closure.as_ref().unchecked_ref()) {
            observer.observe(&root);
            // `observer` 自身も生存させないと監視が即座に止まる（`Closure` と同じ理由）。
            std::mem::forget(observer);
        }
        closure.forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_pixel_value() {
        assert_eq!(scale_from_font_size("16px"), Some(1.0));
        assert_eq!(scale_from_font_size("20px"), Some(1.25));
        assert_eq!(scale_from_font_size("12px"), Some(0.75));
    }

    #[test]
    fn trims_surrounding_whitespace() {
        assert_eq!(scale_from_font_size(" 24px "), Some(1.5));
    }

    #[test]
    fn rejects_non_pixel_or_invalid_values() {
        assert_eq!(scale_from_font_size("abc"), None);
        assert_eq!(scale_from_font_size(""), None);
        assert_eq!(scale_from_font_size("0px"), None);
        assert_eq!(scale_from_font_size("-16px"), None);
        assert_eq!(scale_from_font_size("NaNpx"), None);
        assert_eq!(scale_from_font_size("1.5rem"), None);
    }
}

//! 印刷の Web 実装（親 #94、Issue #329・#1013。#1521 で `fandhe-web-dom` の `print_page.rs` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。印刷用ブロックの組み立てを 2 つの入口が共用する。
//! - 同期の入口 `WebPrint`: `driver::platform_print()` の wasm32 分岐が返す。`#[fandhe::main]`（egui の canvas）の
//!   アプリが `print` / `print_image` を呼ぶ
//! - 画面側: `driver` の wasm32 版 `print_page_effect`・`print_screen_page_effect`（DOM 出力の `mount_with_effect`）が
//!   ブロックを組み、世代の記録とマウント破棄時の解放は driver が行う
//!
//! 契約（結果の写像・寿命・守る範囲）は `contract` の「Web（wasm32）」。
//!
//! # 印刷用ブロック
//!
//! `#fandhe-print-block` を `document.body` 直下（DOM 出力の root・egui の canvas の外）にページで 1 つだけ置く
//! （作るときに既存の同 ID 要素を外す）。中身は `<style>`（固定定数 [`PRINT_CSS`]）と印刷する内容で、
//! すべて `create_element` + `set_text_content` で組む（`innerHTML` は使わない、OWASP A03）。
//! 画面上は `display: none`、印刷時はこのブロックだけを出す。`<style>` をブロック内に入れるので、
//! ブロックが無いとき（ほかの画面で Ctrl+P）は印刷結果に影響せず、ホストページの CSS にも依存しない。
//!
//! - 文章: `<h1>` と各行の `<p>`
//! - 画面の画像（`print_image`）: RGBA を 2D の `<canvas>` へ `putImageData` で写し、[`IMAGE_STYLE`] で用紙に収める
//! - DOM 出力の画面（print-screen）: マウント root の複製。複製から `button` と全ての `id` を外す
//!   （元の DOM との重複を作らない）。色見本は `div` の背景色で描かれるため `print-color-adjust: exact` で求める
//!
//! 見出し・本文・画素・例外の `message` は DOM の印刷用ブロック以外（ログ・`console`）へ出さない（security.md A09）。

use crate::contract::PrintOutcome;
use crate::error::PrintError;

/// 印刷用ブロックの `id`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const PRINT_BLOCK_ID: &str = "fandhe-print-block";

/// 印刷用 CSS（固定。外部入力を連結しない）。画面では隠し、印刷ではブロックだけを出す。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const PRINT_CSS: &str = "@media screen { #fandhe-print-block { display: none; } } \
@media print { body > :not(#fandhe-print-block) { display: none !important; } \
#fandhe-print-block { display: block; \
-webkit-print-color-adjust: exact; print-color-adjust: exact; } }";

/// 画面の画像の `<canvas>` に付ける style（固定）。縦横比を保って用紙の幅と高さに収め、左右中央に置く。
/// ponytail: 高さは `100vh`（印刷では用紙 1 枚の高さ）で、ブラウザの余白しだいで 2 枚目へ溢れうる。溢れが問題になったら
/// 印刷時の `@page` の余白を固定する。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const IMAGE_STYLE: &str = "display: block; margin: 0 auto; max-width: 100%; max-height: 100vh;";

/// `window.print()` の結果の写像。例外なく戻れば常に `Unconfirmed`（印刷したか取り消したかをブラウザは返さない）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn outcome_from_print(r: Result<(), ()>) -> Result<PrintOutcome, PrintError> {
    match r {
        Ok(()) => Ok(PrintOutcome::Unconfirmed),
        Err(()) => Err(PrintError::Internal("print failed")),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebPrint, screen_block, text_block};

#[cfg(target_arch = "wasm32")]
mod browser {
    use wasm_bindgen::{Clamped, JsCast};
    use web_sys::{CanvasRenderingContext2d, Document, Element, HtmlCanvasElement, ImageData};

    use super::{IMAGE_STYLE, PRINT_BLOCK_ID, PRINT_CSS, outcome_from_print};
    use crate::contract::{Print, PrintImage, PrintOutcome, PrintRequest};
    use crate::error::PrintError;

    /// ブロックを組めない（`body` が無い・要素を作れない・付けられない）。
    const PRESENT: PrintError = PrintError::Internal("print present");
    /// 画像を写せない（2D の文脈が無い・`putImageData` の失敗）。
    const CAPTURE: PrintError = PrintError::Internal("print capture");

    fn text_child(
        doc: &Document,
        parent: &Element,
        tag: &str,
        text: &str,
    ) -> Result<(), PrintError> {
        let el = doc.create_element(tag).map_err(|_| PRESENT)?;
        el.set_text_content(Some(text));
        parent.append_child(&el).map(|_| ()).map_err(|_| PRESENT)
    }

    /// 印刷用ブロックを組んで body へ付ける。失敗時は組みかけを外す。
    fn build_block(
        doc: &Document,
        fill: impl FnOnce(&Element) -> Result<(), PrintError>,
    ) -> Result<Element, PrintError> {
        let body = doc.body().ok_or(PRESENT)?;
        // 印刷対象はページ内で 1 つ。別の入口・別マウントが保持するブロックも外す（二重印刷の防止）。
        while let Some(old) = doc.get_element_by_id(PRINT_BLOCK_ID) {
            old.remove();
        }
        let block = doc.create_element("div").map_err(|_| PRESENT)?;
        block.set_id(PRINT_BLOCK_ID);
        let built = (|| {
            text_child(doc, &block, "style", PRINT_CSS)?;
            fill(&block)?;
            body.append_child(&block).map(|_| ()).map_err(|_| PRESENT)
        })();
        if let Err(e) = built {
            block.remove();
            return Err(e);
        }
        Ok(block)
    }

    /// 文章用のブロック（見出し + 各行）を組む。
    pub(crate) fn text_block(doc: &Document, req: &PrintRequest) -> Result<Element, PrintError> {
        build_block(doc, |block| {
            text_child(doc, block, "h1", req.title())?;
            for line in req.lines() {
                text_child(doc, block, "p", line)?;
            }
            Ok(())
        })
    }

    /// 画像を 2D の `<canvas>` へ写したブロックを組む（`<img>` の復号は非同期で `print()` に間に合わないため）。
    fn image_block(doc: &Document, img: &PrintImage) -> Result<Element, PrintError> {
        build_block(doc, |block| {
            let canvas = doc
                .create_element("canvas")
                .map_err(|_| PRESENT)?
                .dyn_into::<HtmlCanvasElement>()
                .map_err(|_| PRESENT)?;
            canvas.set_width(img.width());
            canvas.set_height(img.height());
            canvas
                .set_attribute("style", IMAGE_STYLE)
                .map_err(|_| PRESENT)?;
            // 面積の上限を超えた canvas は文脈を返さない（`None`）。
            let ctx = canvas
                .get_context("2d")
                .ok()
                .flatten()
                .and_then(|c| c.dyn_into::<CanvasRenderingContext2d>().ok())
                .ok_or(CAPTURE)?;
            let data = ImageData::new_with_u8_clamped_array_and_sh(
                Clamped(img.rgba()),
                img.width(),
                img.height(),
            )
            .map_err(|_| CAPTURE)?;
            ctx.put_image_data(&data, 0.0, 0.0).map_err(|_| CAPTURE)?;
            block.append_child(&canvas).map(|_| ()).map_err(|_| PRESENT)
        })
    }

    /// マウント root の複製（`id` とボタンを外す）を入れたブロックを組む。失敗の種類は呼び出し側が決める。
    pub(crate) fn screen_block(doc: &Document, root: &Element) -> Result<Element, ()> {
        let clone = root
            .clone_node_with_deep(true)
            .map_err(|_| ())?
            .dyn_into::<Element>()
            .map_err(|_| ())?;
        clone.remove_attribute("id").map_err(|_| ())?;
        // 要求時点の DOM には印刷ボタンが残る（mark_printing による再描画は複製の後）ため、
        // 複製側から外す。この画面のボタンは印刷ボタンだけ。
        let buttons = clone.query_selector_all("button").map_err(|_| ())?;
        for i in 0..buttons.length() {
            if let Some(el) = buttons.item(i).and_then(|n| n.dyn_into::<Element>().ok()) {
                el.remove();
            }
        }
        let with_id = clone.query_selector_all("[id]").map_err(|_| ())?;
        for i in 0..with_id.length() {
            if let Some(el) = with_id.item(i).and_then(|n| n.dyn_into::<Element>().ok()) {
                el.remove_attribute("id").map_err(|_| ())?;
            }
        }
        build_block(doc, |block| {
            block.append_child(&clone).map(|_| ()).map_err(|_| PRESENT)
        })
        .map_err(|_| ())
    }

    /// 同期の入口の Web 実装（wasm32 は単一スレッドなので `Send + Sync`）。
    pub(crate) struct WebPrint;

    impl WebPrint {
        /// ブロックを組んで `window.print()` を呼ぶ。失敗したブロックは外す（通常の Ctrl+P に混ぜない）。
        /// 成功したブロックは次の要求まで残す（モバイルは `print()` がすぐ戻り後から印刷する）。
        fn present(
            build: impl FnOnce(&Document) -> Result<Element, PrintError>,
        ) -> Result<PrintOutcome, PrintError> {
            crate::driver::register_teardown();
            let w = web_sys::window().ok_or(PrintError::Unsupported)?;
            let doc = w.document().ok_or(PRESENT)?;
            let block = build(&doc)?;
            let printed = w.print().map_err(|_| ());
            if printed.is_err() {
                block.remove();
            }
            outcome_from_print(printed)
        }
    }

    impl Print for WebPrint {
        fn print(&self, req: &PrintRequest) -> Result<PrintOutcome, PrintError> {
            Self::present(|doc| text_block(doc, req))
        }

        fn print_image(&self, img: &PrintImage) -> Result<PrintOutcome, PrintError> {
            Self::present(|doc| image_block(doc, img))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_maps_without_faking_success() {
        assert_eq!(outcome_from_print(Ok(())), Ok(PrintOutcome::Unconfirmed));
        assert_eq!(
            outcome_from_print(Err(())),
            Err(PrintError::Internal("print failed"))
        );
    }

    #[test]
    fn css_targets_block() {
        assert!(PRINT_CSS.contains("@media print"));
        assert!(PRINT_CSS.contains(PRINT_BLOCK_ID));
        assert!(PRINT_CSS.contains("print-color-adjust"));
    }
}

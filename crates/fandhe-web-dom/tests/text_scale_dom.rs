//! 文字サイズ追従（dynamic-type）の DOM 出力が px 固定のフォントサイズを持たないことの回帰テスト（Issue #915）。
//!
//! Web の dynamic-type は読んだ倍率を DOM へ掛け直さない（二重拡大の回避。`fandhe-cap-dynamic-type` の `web.rs` の
//! モジュール doc）。その前提は、DOM 出力のテキストが UA 既定（`em`/`rem` 相当）を継承し、ブラウザの既定フォントサイズの
//! 変更に追従すること。#1485 で Web 実装を機能 crate へ移したため、DOM 出力に依るこのテストは本 crate に残す。

use fandhe_core::screens::text_scale_preview::{text_scale_preview_screen, TextScalePreviewState};
use fandhe_web_dom::{build_dom_tree, to_html};

#[test]
fn dom_output_has_no_pixel_font_size() {
    let state = TextScalePreviewState::default();
    let screen = text_scale_preview_screen();
    let dom = build_dom_tree(&screen, &state, 0);
    let html = to_html(&dom);

    assert!(
        !html.contains("font-size"),
        "テキストサイズが固定指定されている: {html}"
    );
    assert!(
        !html.contains("px"),
        "テキスト要素に px 固定のスタイルが含まれている: {html}"
    );
}

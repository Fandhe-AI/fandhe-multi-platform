//! CJK フォントの実行時読み込み（TASK-1.2 / TASK-10.1、フォント同梱化込み）。
//!
//! `sample_screen()` はラベル・項目名に日本語文字列（「メモ」「カウントを増やす」等）を
//! 含むが、egui は自前ラスタライザのため既定フォントに日本語グリフを持たない
//! （未対応文字は "tofu" 表示になる。要素欠落ではなくフォント課題、REQ-10）。
//!
//! 日本語のフォントの出どころは OS で分ける。
//!
//! - iOS・Android: OS のフォントを写像して使う（#2171。配るアプリを約 4.5 MB 小さくするため同梱しない）。
//!   iOS は CoreText が返すヒラギノ角ゴシック W4、Android は `/system/etc/fonts.xml` の日本語のファミリー。
//!   使えるフォントが見つからないときは egui の既定フォントのまま続ける（日本語は tofu になる）。
//!   Android の fonts.xml は OS 自身が API 24 から持つ一覧で、ここに日本語が無い端末は OS の画面でも日本語を出せない
//! - デスクトップ: OS に日本語フォントが無い環境があるため、`fandhe-fonts` が同梱する Noto Sans JP Regular を使う
//! - Web: 起動後に `fetch` する（`install_cjk_font` の wasm 版の注記）
//!
//! 検証用に環境変数 `FANDHE_PROXY_CJK_FONT` で任意のフォントファイルへ上書きできる
//! 経路を残す（読み込み失敗時は上の既定へフォールバックする）。

/// native 版: 環境変数 `FANDHE_PROXY_CJK_FONT`（検証用の上書き経路）が指すフォントを
/// 優先し、未設定または読み込み失敗時は既定の日本語フォント（[`default_font`]）を
/// egui のフォント定義に追加する。
#[cfg(not(target_arch = "wasm32"))]
pub fn install_cjk_font(ctx: &egui::Context) {
    let data = std::env::var("FANDHE_PROXY_CJK_FONT")
        .ok()
        .and_then(|path| match std::fs::read(&path) {
            Ok(bytes) => Some(egui::FontData::from_owned(bytes)),
            Err(err) => {
                eprintln!(
                    "FANDHE_PROXY_CJK_FONT（{path}）の読み込みに失敗したため既定のフォントへフォールバックする: {err}"
                );
                None
            }
        })
        .or_else(default_font);

    set_fonts(ctx, data);
}

/// デスクトップの既定: 同梱フォント。
///
/// `to_vec()` で写さず借りたまま渡す。`from_owned` で渡すと epaint 0.33 は `FontVec` を作るときにもう 1 回写すため、
/// 約 4.5 MB のフォントがヒープに 2 回載る（#2175）。`from_static` なら epaint は `FontRef` で読み、写さない。
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn default_font() -> Option<egui::FontData> {
    Some(egui::FontData::from_static(
        fandhe_fonts::NOTO_SANS_JP_REGULAR,
    ))
}

/// iOS・Android の既定: OS の日本語フォント。無い・読めないときは `None`。
///
/// 写像は外さないため、画面の作り直し（Android の Activity 再生成など）で増えないよう 1 回だけ引く。
#[cfg(any(target_os = "ios", target_os = "android"))]
fn default_font() -> Option<egui::FontData> {
    static FONT: std::sync::OnceLock<Option<egui::FontData>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        #[cfg(target_os = "ios")]
        let data = fandhe_platform_apple::ios_japanese_font()
            .and_then(|(bytes, index)| os_font_data(bytes, index));
        #[cfg(target_os = "android")]
        let data = std::fs::read_to_string("/system/etc/fonts.xml")
            .ok()
            .and_then(|xml| first_usable_font(&xml, fandhe_platform_android::map_system_font));
        if data.is_none() {
            eprintln!("OS の日本語フォントを使えないため、日本語の文字は表示できない");
        }
        data
    })
    .clone()
}

/// Android の `fonts.xml` の日本語の候補を上から順に試し、写像でき、描画に使える最初のフォントを返す（#2216）。
///
/// メーカーが書き換えた一覧には、ファイルの無い・読めない候補が先に並ぶことがありうる。試して使えなかった
/// 候補の写像も外さないが、[`default_font`] が 1 回しか呼ばないため、増えるのは候補の数までに収まる。
#[cfg(any(target_os = "android", test))]
fn first_usable_font(
    xml: &str,
    map: impl Fn(&str) -> Option<&'static [u8]>,
) -> Option<egui::FontData> {
    japanese_font_entries(&without_xml_comments(xml))
        .find_map(|(file, index)| os_font_data(map(file)?, index))
}

/// XML のコメントを除く。閉じていないコメントから後ろは残さない。
#[cfg(any(target_os = "android", test))]
fn without_xml_comments(xml: &str) -> String {
    let mut parts = xml.split("<!--");
    let head = parts.next().unwrap_or_default();
    let rest = parts.filter_map(|part| Some(part.split_once("-->")?.1));
    std::iter::once(head).chain(rest).collect()
}

/// コメントを除いた `fonts.xml` から、日本語の標準の太さ（400）で斜体でないフォントのファイル名と ttc の番号を、
/// 書かれた順に取る。属性の並び・空白の差だけを吸収する読み方で、XML 全般は扱わない。
///
/// API 35 からファイルは可変フォントになり、epaint 0.33 は軸を指定できず既定の太さで描く。AOSP の
/// `NotoSansCJK-Regular.ttc` の既定は 400 で、API 34 までの字の太さと変わらない（API 36.1 のイメージで確認）。
#[cfg(any(target_os = "android", test))]
fn japanese_font_entries(xml: &str) -> impl Iterator<Item = (&str, u32)> {
    fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
        let (_, rest) = tag.split_once(&format!("{name}=\""))?;
        Some(rest.split_once('"')?.0)
    }
    xml.split("<family")
        .skip(1)
        .filter_map(|family| family.split("</family>").next()?.split_once('>'))
        .filter(|(tag, _)| attr(tag, "lang") == Some("ja"))
        .flat_map(|(_, fonts)| fonts.split("<font").skip(1))
        .filter_map(|font| font.split_once('>'))
        .filter(|(tag, _)| {
            attr(tag, "weight") == Some("400")
                && attr(tag, "style") != Some("italic")
                && !tag.contains("fallbackFor")
        })
        .filter_map(|(tag, body)| {
            let file = body.split('<').next()?.trim();
            let index = attr(tag, "index").map_or(Some(0), |i| i.parse().ok())?;
            (!file.is_empty()).then_some((file, index))
        })
}

/// OS のフォントを epaint へ渡す形にする。epaint は読めないフォントで panic するため、
/// 同じパーサー（`ab_glyph`）で開けて、かつ「あ」の字形（番号 0 は「字が無い」印）と輪郭があるものだけを通す。
///
/// epaint は行間（line gap）を全部文字の下に付ける。同梱の Noto Sans JP は行間 0（行の高さは文字サイズの約 1.45 倍）だが、
/// ヒラギノ角ゴシックは 0.5 あり（合わせて 1.5 倍）、そのままでは文字が行の上へ寄るため、行間の半分だけ下げる。
#[cfg(any(target_os = "ios", target_os = "android", test))]
fn os_font_data(bytes: &'static [u8], index: u32) -> Option<egui::FontData> {
    use ab_glyph::Font as _;
    let font = ab_glyph::FontRef::try_from_slice_and_index(bytes, index).ok()?;
    let glyph = font.glyph_id('あ');
    if glyph.0 == 0 {
        return None;
    }
    font.outline(glyph)?;
    let gap = font.line_gap_unscaled() / font.units_per_em()?;
    let data = egui::FontData {
        index,
        ..egui::FontData::from_static(bytes)
    };
    Some(data.tweak(egui::FontTweak {
        y_offset_factor: gap / 2.0,
        ..Default::default()
    }))
}

/// wasm 版: フォント読み込みは `fandhe` の `src/entry/web.rs` 側で `fetch` により非同期に行うため、
/// 同期呼び出しであるここでは何もしない（起動時は既定フォントで開始し、
/// 取得完了後（失敗時も記号専用 family のために）[`apply_fonts`] で差し替える）。
#[cfg(target_arch = "wasm32")]
pub fn install_cjk_font(_ctx: &egui::Context) {}

/// 読み込み済みのフォントバイト列を egui のフォント定義へ登録し、
/// 全 `FontFamily` の先頭（最優先）に挿入する。アイコンの記号専用 family も登録する
/// （[`apply_fonts`] の `Some(bytes)`）。
pub fn apply_font_bytes(ctx: &egui::Context, bytes: Vec<u8>) {
    apply_fonts(ctx, Some(bytes));
}

/// フォント定義を組み立てて登録する。`cjk` が `Some` なら全 `FontFamily` の先頭へ挿入する。
/// `None`（Web でフォントの取得に失敗した経路）でも、アイコンの記号専用 family は必ず登録する
/// （登録が無いと `Proportional` に戻り、NotoEmoji → emoji-icon-font の逆順で引いて字形が変わるため）。
pub fn apply_fonts(ctx: &egui::Context, cjk: Option<Vec<u8>>) {
    set_fonts(ctx, cjk.map(egui::FontData::from_owned));
}

/// CJK フォントの登録名。
const CJK_FONT_NAME: &str = "fandhe-proxy-cjk";

/// [`apply_fonts`] の本体。
fn set_fonts(ctx: &egui::Context, cjk: Option<egui::FontData>) {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(data) = cjk {
        let font_name = CJK_FONT_NAME.to_string();
        fonts
            .font_data
            .insert(font_name.clone(), std::sync::Arc::new(data));
        for family in fonts.families.values_mut() {
            family.insert(0, font_name.clone());
        }
    }
    // アイコンの記号専用 family。CJK を先頭に入れた上の family のままだと、
    // Noto Sans JP が ⬇ ⬆ ⚠ ★ ♥ ▶ を取って字形がばらつくため、CJK を入れずに egui 同梱の
    // 2 つのフォント（emoji-icon-font を先、Noto Emoji を後）だけで引く。上のループの後で登録する。
    fonts.families.insert(
        icon_family(),
        vec!["emoji-icon-font".to_owned(), "NotoEmoji-Regular".to_owned()],
    );
    ctx.set_fonts(fonts);
}

/// アイコンの記号専用 family の名前（[`apply_fonts`] が登録する）。
const ICON_FAMILY: &str = "fandhe-icon";

fn icon_family() -> egui::FontFamily {
    egui::FontFamily::Name(ICON_FAMILY.into())
}

/// アイコンの記号を描く family を返す。[`apply_fonts`] を通っていない `ctx`（Web の起動直後〜フォント取得の完了前や、
/// 既定フォントのままのテスト）では専用 family が未登録で、未登録の `Name` を使うと egui が panic
/// するため `Proportional` に戻す。ここでは優先の順が専用 family と逆（NotoEmoji が先）なので、
/// 製品の経路（ネイティブは `install_cjk_font`、Web は取得の成否にかかわらず `apply_fonts`）は必ず登録する。
pub(crate) fn icon_font_family(ctx: &egui::Context) -> egui::FontFamily {
    let family = icon_family();
    if ctx.fonts(|f| f.definitions().families.contains_key(&family)) {
        family
    } else {
        egui::FontFamily::Proportional
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::borrow::Cow;

    /// 同梱フォントがヒープへ写らず、`include_bytes!` の領域を借りたまま epaint に渡ること（#2175）。
    /// 写すと epaint 0.33 の `Cow::Owned` の経路がもう 1 回写し、約 4.5 MB が 2 回載る。
    #[test]
    fn bundled_font_is_borrowed_not_copied() {
        // 検証用の上書き経路が効いていると同梱フォントを通らないため、前提として確かめる。
        assert!(std::env::var_os("FANDHE_PROXY_CJK_FONT").is_none());
        let ctx = egui::Context::default();
        install_cjk_font(&ctx);
        // フォントは最初のフレームの頭で組み上がるため、1 フレーム回してから読む。
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let borrowed = ctx.fonts(|f| match &f.definitions().font_data[CJK_FONT_NAME].font {
            // `NOTO_SANS_JP_REGULAR` は `const` のため、使う所ごとに実体の番地が変わりうる。番地でなく中身で比べる。
            Cow::Borrowed(bytes) => *bytes == fandhe_fonts::NOTO_SANS_JP_REGULAR,
            Cow::Owned(_) => false,
        });
        assert!(
            borrowed,
            "同梱フォントが Cow::Owned（ヒープへの複製）で渡っている"
        );
    }

    /// 最初の候補。
    fn first_entry(xml: &str) -> Option<(&str, u32)> {
        japanese_font_entries(xml).next()
    }

    /// AOSP の API 28・34・36 の fonts.xml の書き方（属性・改行・`<axis>` の差）から、標準の太さのゴシックを選ぶこと。
    #[test]
    fn japanese_font_entries_reads_each_fonts_xml_style() {
        let ko = r#"<family lang="ko"><font weight="400" style="normal" index="1">K.ttc</font></family>"#;
        let api28 = r#"<family lang="ja">
        <font weight="400" style="normal" index="0">NotoSansCJK-Regular.ttc</font>
        <font weight="400" style="normal" index="0" fallbackFor="serif">NotoSerifCJK-Regular.ttc</font>
    </family>"#;
        let api34 = r#"<family lang="ja">
        <font weight="400" style="normal" index="0" postScriptName="NotoSansCJKjp-Regular">
            NotoSansCJK-Regular.ttc
        </font></family>"#;
        let api36 = r#"<family lang="ja">
        <font weight="100" style="normal" index="0"> Thin.ttc
            <axis tag="wght" stylevalue="100"/>
        </font>
        <font weight="400" style="normal" index="2">
            NotoSansCJK-Regular.ttc
            <axis tag="wght" stylevalue="400"/>
        </font></family>"#;
        for (xml, index) in [(api28, 0), (api34, 0), (api36, 2)] {
            assert_eq!(
                first_entry(&format!("<familyset>{ko}{xml}</familyset>")),
                Some(("NotoSansCJK-Regular.ttc", index)),
                "{xml}"
            );
        }
        // 番号の無い単体のフォントは 0 番。
        let single = r#"<family lang="ja"><font weight="400">J.otf</font></family>"#;
        assert_eq!(first_entry(single), Some(("J.otf", 0)));
        // 日本語が無い・壊れている一覧では選ばない。
        assert_eq!(first_entry(ko), None);
        assert_eq!(first_entry(r#"<family lang="ja"><font weight="#), None);
        assert_eq!(first_entry(""), None);
    }

    /// コメントの中の定義・斜体・無い候補・読めない候補を飛ばし、後ろにある使えるフォントを選ぶこと（#2216）。
    #[test]
    fn first_usable_font_skips_unusable_candidates() {
        let map = |file: &str| match file {
            "Good.otf" => Some(fandhe_fonts::NOTO_SANS_JP_REGULAR),
            "Broken.otf" => Some(b"not a font".as_slice()),
            "Missing.otf" => None,
            _ => panic!("{file} を候補にしている"),
        };
        let good = r#"<font weight="400" style="normal">Good.otf</font>"#;
        for before in [
            r#"<!-- <font weight="400" style="normal">Commented.otf</font> -->"#,
            r#"<!-- </family> --><!-- <!-- -->"#,
            r#"<font weight="400" style="italic">Italic.otf</font>"#,
            r#"<font weight="400" style="normal">Missing.otf</font>"#,
            r#"<font weight="400" style="normal">Broken.otf</font>"#,
        ] {
            let xml = format!(r#"<family lang="ja">{before}{good}</family>"#);
            assert!(first_usable_font(&xml, map).is_some(), "{xml}");
        }
        // ファミリーごとコメントの中にある・ファイル名の前にコメントがある書き方。
        let family = r#"<family lang="ja"><font weight="400">Commented.otf</font></family>"#;
        let xml = format!(
            r#"<!-- {family} --><family lang="ja"><font weight="400"><!-- 標準 -->Good.otf</font></family>"#
        );
        assert!(first_usable_font(&xml, map).is_some());
        // 使える候補が無い一覧・閉じていないコメントの中だけの一覧では選ばない。
        let xml = r#"<family lang="ja"><font weight="400">Missing.otf</font></family>"#;
        assert!(first_usable_font(xml, map).is_none());
        assert!(first_usable_font(&format!("<!-- {family}"), map).is_none());
    }

    /// 日本語のあるフォントは写さずに通し、epaint が panic するバイト列・範囲外の番号・日本語の無いフォントは通さないこと。
    #[test]
    fn os_font_data_accepts_only_usable_fonts() {
        let data = os_font_data(fandhe_fonts::NOTO_SANS_JP_REGULAR, 0).expect("使えるフォント");
        assert!(matches!(data.font, Cow::Borrowed(_)));
        assert!(os_font_data(b"not a font", 0).is_none());
        assert!(os_font_data(fandhe_fonts::NOTO_SANS_JP_REGULAR, 1).is_none());
        let latin = egui::FontDefinitions::default().font_data["Ubuntu-Light"].clone();
        let Cow::Borrowed(latin) = latin.font else {
            panic!("egui の既定フォントは借りたまま")
        };
        assert!(os_font_data(latin, 0).is_none());
    }

    /// 行間を持つフォント（ヒラギノ角ゴシックの寸法）でも、文字が行の中央に来て、行の高さが同梱フォントとほぼ同じこと。
    #[test]
    fn os_font_with_line_gap_is_centered_in_the_row() {
        // 同梱フォントの hhea（ascender・descender・lineGap）と OS/2 の typo 系をヒラギノの値へ書き換える。
        let mut bytes = fandhe_fonts::NOTO_SANS_JP_REGULAR.to_vec();
        let table = |bytes: &[u8], tag: &[u8]| {
            let at = bytes[12..].chunks(16).position(|r| &r[..4] == tag);
            let at = 12 + 16 * at.expect("表がある") + 8;
            u32::from_be_bytes(bytes[at..at + 4].try_into().expect("4 バイト")) as usize
        };
        for at in [table(&bytes, b"hhea") + 4, table(&bytes, b"OS/2") + 68] {
            for (i, v) in [880i16, -120, 500].into_iter().enumerate() {
                bytes[at + 2 * i..at + 2 * i + 2].copy_from_slice(&v.to_be_bytes());
            }
        }
        let data = os_font_data(bytes.leak(), 0).expect("使えるフォント");
        let id = egui::FontId::proportional(14.0);
        let measure = |data| {
            let ctx = egui::Context::default();
            set_fonts(&ctx, Some(data));
            let _ = ctx.run(egui::RawInput::default(), |_| {});
            let galley =
                ctx.fonts_mut(|f| f.layout_no_wrap("国".into(), id.clone(), egui::Color32::WHITE));
            (galley.rect.height(), galley.mesh_bounds.center().y)
        };
        let (bundled, _) = measure(egui::FontData::from_static(
            fandhe_fonts::NOTO_SANS_JP_REGULAR,
        ));
        let (height, center) = measure(data);
        assert!((height - bundled).abs() <= 1.0, "{height} と {bundled}");
        assert!((center - height / 2.0).abs() < 1.0, "{center} / {height}");
    }
}

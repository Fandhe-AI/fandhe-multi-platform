//! Apple（iOS / macOS）向けの共通層。機能ごとの crate が ObjC / Swift 薄層を自分の中に持てるように、
//! 全機能で共有する部品だけをここに置く（TASK-21.2）。
//!
//! - `include/fandhe_ios_common.h`: 全 `.m` が `#import` する共有ヘッダ。`build` モジュールの
//!   `compile_objc` が `-I` へ常に足すため、利用側は何も指定しなくてよい。
//! - `build`（feature `build`）: build script 用の `.m` / Swift コンパイルと framework リンクの helper。
//!   build 依存として使う。Linux・Windows のホストでもコンパイルされるため、本 crate 全体は
//!   `cfg` で囲わない。
//! - [`is_main_thread`]: main thread 限定の OS 呼び出しの前に使う判定（iOS・macOS のみ）。
//! - [`app_group_id`]・`macos_app_group_dir`: 拡張を持つ機能（home-widget・quick-settings-tile）が共有する
//!   macOS の App Group の ID / コンテナパスの組み立てと Team ID・接頭辞の検証。
//!
//! - `ios_scene_install`（iOS）: UIScene 化シム `ios/fandhe_ios_scene.m` を有効にする。
//!   Info.plist の `UIApplicationSceneManifest` が名指す `FandheSceneDelegate` はレンダラに依存せず、
//!   外部ディスプレイ・URL・ショートカットの通知を受ける機能 crate が本 crate に依存するため、ここに置く。
//!   winit が scene に対応（upstream #4723）したら削除する。
//!
//! - `ios_japanese_font`（iOS）: OS の日本語フォントの写像（`ios/fandhe_ios_font.m`）。
//!
//! - `include/fandhe_ios_app_events.h`（iOS）: URL・activity の通知名と、共通層の application delegate
//!   （`ios/fandhe_ios_app_delegate.m`）への登録口 `fandhe_ios_register_background_session`・
//!   `fandhe_ios_app_delegate_install`。機能の `.m` が `#import` して受ける（Rust の登録 API は持たない）。
//!   共通層は機能の記号を参照しない。
//!
//! `ios_text_input` は winit の補完でレンダラ固有のため、本 crate には置かない。

#![deny(unsafe_code)]

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod ios_scene {
    unsafe extern "C" {
        /// `ios/fandhe_ios_scene.m`（`build.rs` が iOS で常にコンパイル）が定義する引数なしの C 関数。
        fn fandhe_ios_scene_install();
        /// 同じファイルが定義する。`callback` を保持し、最初の willEnterForeground で 1 回だけ呼ぶ。
        fn fandhe_ios_scene_on_first_foreground(callback: extern "C" fn());
    }

    pub(super) fn install() {
        // SAFETY: 引数・戻り値なしの C 関数。前提条件はなく、冪等で副作用は通知の購読登録だけ。
        unsafe { fandhe_ios_scene_install() }
    }

    pub(super) fn on_first_foreground(callback: extern "C" fn()) {
        // SAFETY: 渡すのは 'static な関数ポインタだけで、ObjC 側は呼ぶまで保持するだけ。
        // 2 回目以降の登録は無視される（dispatch_once）。
        unsafe { fandhe_ios_scene_on_first_foreground(callback) }
    }
}

/// UIScene 化シムを有効にする。`FandheSceneDelegate` をリンクに残し、winit の window を scene へ付ける購読を登録する。
///
/// レンダラの起動関数（`fandhe_render_egui::launch::run_ios`）が `UIApplicationMain` より前に呼ぶ。
/// 冪等。呼ばないと Info.plist の delegate が見つからず、画面が出ない。
#[cfg(target_os = "ios")]
pub fn ios_scene_install() {
    ios_scene::install();
}

/// application ロールの scene が最初に前面へ出るとき（willEnterForeground）に `callback` を 1 回だけ呼ぶ。
///
/// 背面での起動（通知・BGTask）では呼ばれない。`callback` は main thread で同期に呼ばれる。
/// 最初の登録だけが効き、2 回目以降は無視される。`UIApplicationMain` より前に呼ぶ。
/// レンダラの起動関数（`run_ios`）が最初の描画を早めるのに使う（Issue #2162）。
#[cfg(target_os = "ios")]
pub fn ios_scene_on_first_foreground(callback: extern "C" fn()) {
    ios_scene::on_first_foreground(callback);
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod ios_font {
    unsafe extern "C" {
        /// `ios/fandhe_ios_font.m` が定義する。写像の先頭を返し、長さと ttc の番号を書く。失敗は NULL。
        fn fandhe_ios_japanese_font(len: *mut usize, index: *mut u32) -> *const u8;
    }

    pub(super) fn japanese_font() -> Option<(&'static [u8], u32)> {
        let (mut len, mut index) = (0, 0);
        // SAFETY: 渡すのは有効なローカル変数への書き込み先だけで、呼び出しの間だけ使われる。
        let ptr = unsafe { fandhe_ios_japanese_font(&mut len, &mut index) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` は `len` バイトの読み取り専用の `NSData` の先頭で、ObjC 側が解放しない。
        // 写像元は読み取り専用のシステム領域のフォントで、プロセスの間に書き換わらない。
        Some((unsafe { std::slice::from_raw_parts(ptr, len) }, index))
    }
}

/// OS の日本語フォント（ヒラギノ角ゴシック W4）のバイト列と ttc の番号を返す。使えなければ `None`。
///
/// ファイル（約 40 MB）はヒープへ読まずに写像し、プロセスの終わりまで残す（Issue #2171）。写像するのは最初の
/// 1 回だけで、2 回目からは同じ写像を返す。使えなかった結果も持ち続け、引き直さない（Issue #2220）。
#[cfg(target_os = "ios")]
pub fn ios_japanese_font() -> Option<(&'static [u8], u32)> {
    static FONT: std::sync::OnceLock<Option<(&'static [u8], u32)>> = std::sync::OnceLock::new();
    *FONT.get_or_init(ios_font::japanese_font)
}

#[cfg(feature = "build")]
pub mod build;

#[cfg(any(target_os = "ios", target_os = "macos"))]
#[allow(unsafe_code)]
mod main_thread {
    // SAFETY: `pthread_main_np` は libSystem（Darwin の全バイナリに常時リンク済み）が
    // 提供する引数無しの単純な問い合わせ関数で、呼び出しスレッドを変更しない
    // （呼び出し元スレッドが main スレッドなら非 0 を返す）。
    unsafe extern "C" {
        fn pthread_main_np() -> i32;
    }

    pub(super) fn is_main_thread() -> bool {
        // SAFETY: 上記 `pthread_main_np` 宣言のコメント参照。副作用も前提条件も無く
        // 常に安全に呼び出せる。
        unsafe { pthread_main_np() != 0 }
    }
}

/// 呼び出しスレッドが main スレッドかどうかを返す。
///
/// UIKit / AppKit を触る ObjC 実装は main スレッド専用の呼び出し契約を持つ。公開型は誰でも構築でき
/// ワーカースレッドからの誤用をコンパイラは検出できないため、FFI 呼び出しの前にこれで検査し、
/// main 以外ならエラーを返して unsafe な前提を呼び出し側へ漏らさない（coding-rust.md の FFI 例外規定）。
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub fn is_main_thread() -> bool {
    main_thread::is_main_thread()
}

/// macOS 本体の Info.plist で App Group の接頭辞を持つキー（`cargo fandhe gen` が `app-group-prefix` から出す）。
#[cfg(any(target_os = "macos", test))]
const APP_GROUP_PREFIX_KEY: &str = "FandheAppGroupPrefix";

/// Team ID（`[A-Z0-9]{10}`）・接頭辞（`com.example` の形）・App Group 名（`[a-z]+`）から
/// macOS の App Group ID `<Team ID>.<prefix>.<group>` を作る。entitlements の
/// `$(TeamIdentifierPrefix)<prefix>.<group>` と同じ値。
///
/// 形式違いは `None`。拡張を持つ機能が同じ検証（パストラバーサル防止、security.md A01/A03）を複製せずに使う。
/// `group` は宣言の `app-groups` に対応する固定値だけを渡す前提（利用者入力を渡さない）。
pub fn app_group_id(team: &str, prefix: &str, group: &str) -> Option<String> {
    let team_ok = team.len() == 10
        && team
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    // cargo-fandhe が `app-group-prefix` に課す形と同じ。
    let prefix_ok = prefix.split('.').count() >= 2
        && prefix.split('.').all(|s| {
            s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    let group_ok = !group.is_empty() && group.bytes().all(|b| b.is_ascii_lowercase());
    (team_ok && prefix_ok && group_ok).then(|| format!("{team}.{prefix}.{group}"))
}

/// XML の Info.plist から `<key>{key}</key>` に続く `<string>` の値を取る。gen が出す形だけを読む。
#[cfg(any(target_os = "macos", test))]
fn plist_string<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let rest = plist
        .split_once(&format!("<key>{key}</key>"))?
        .1
        .trim_start();
    Some(rest.strip_prefix("<string>")?.split_once("</string>")?.0)
}

/// macOS の App Group コンテナのパスを組む。
///
/// - 前提: 本体が `.app`（`Contents/MacOS/<bin>`）として起動している。接頭辞は `Contents/Info.plist` の
///   `FandheAppGroupPrefix` から読む（素の実行体の埋め込み Info.plist は読まない）
/// - Team ID: `FANDHE_DEVELOPMENT_TEAM`（実行時 → ビルド時）
/// - 戻り値: どれかが取れない・形式違いなら `None`（呼び出し側が `Unsupported` へ倒す。ダミー成功にしない）
#[cfg(target_os = "macos")]
pub fn macos_app_group_dir(group: &str) -> Option<std::path::PathBuf> {
    let team = std::env::var("FANDHE_DEVELOPMENT_TEAM")
        .ok()
        .or_else(|| option_env!("FANDHE_DEVELOPMENT_TEAM").map(str::to_string))?;
    let exe = std::env::current_exe().ok()?;
    let macos = exe.parent().filter(|d| d.ends_with("Contents/MacOS"))?;
    let plist = std::fs::read_to_string(macos.parent()?.join("Info.plist")).ok()?;
    let id = app_group_id(&team, plist_string(&plist, APP_GROUP_PREFIX_KEY)?, group)?;
    #[allow(deprecated)]
    let home = std::env::home_dir()?;
    Some(home.join("Library/Group Containers").join(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 何回呼んでも同じ写像を返すこと（#2220）。iOS のシミュレーターで回す。
    #[cfg(target_os = "ios")]
    #[test]
    fn ios_japanese_font_is_mapped_once() {
        let (first, _) = ios_japanese_font().expect("OS の日本語フォント");
        let (second, _) = ios_japanese_font().expect("OS の日本語フォント");
        assert!(std::ptr::eq(first, second), "呼ぶたびに写像している");
    }

    #[test]
    fn app_group_id_validates_team_prefix_and_group() {
        assert_eq!(
            app_group_id("ABCDE12345", "com.example", "widget").as_deref(),
            Some("ABCDE12345.com.example.widget")
        );
        assert_eq!(
            app_group_id("ABCDE12345", "com.a-b.X1", "widget").as_deref(),
            Some("ABCDE12345.com.a-b.X1.widget")
        );
        for bad in [
            "",
            "abcde12345",
            "ABCDE1234",
            "ABCDE123456",
            "../ABCDEFG",
            "ABCDE/2345",
        ] {
            assert!(
                app_group_id(bad, "com.example", "widget").is_none(),
                "{bad}"
            );
        }
        for bad in [
            "", "com", "com.", ".com", "com..x", "com.-x", "com/x.y", "../x.y", "com.x y",
        ] {
            assert!(app_group_id("ABCDE12345", bad, "widget").is_none(), "{bad}");
        }
        for bad in ["", "Widget", "../x", "a.b", "w1"] {
            assert!(
                app_group_id("ABCDE12345", "com.example", bad).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn plist_string_reads_the_value_after_the_key() {
        let plist = "<dict>\n\t<key>CFBundleName</key>\n\t<string>app</string>\n\
                     \t<key>FandheAppGroupPrefix</key>\n\t<string>com.example</string>\n</dict>";
        assert_eq!(
            plist_string(plist, APP_GROUP_PREFIX_KEY),
            Some("com.example")
        );
        assert_eq!(plist_string(plist, "Missing"), None);
        // 値が文字列でなければ読まない。
        let plist = "<key>FandheAppGroupPrefix</key><true/><string>com.example</string>";
        assert_eq!(plist_string(plist, APP_GROUP_PREFIX_KEY), None);
    }
}

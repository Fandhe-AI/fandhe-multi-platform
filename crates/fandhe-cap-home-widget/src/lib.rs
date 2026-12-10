//! ホーム画面ウィジェットに表示する 1 行テキストの機能 crate（REQ-21 / TASK-21.3）。
//!
//! 契約（[`HomeWidget`]・[`HomeWidgetError`]・[`validate_text`]・[`UnsupportedHomeWidget`]）、
//! Android 実装（JNI 経由で `HomeWidgetProvider.setText` など）、macOS・iOS 実装（App Group コンテナ +
//! WidgetKit 拡張）、画面の状態機械（`fandhe_core::screens::home_widget_show`）へ橋渡しする effect
//! ドライバ（`driver`: [`home_widget_show_effect`]。画面の状態型を参照してよいのは `driver` だけ）、機能宣言（`Cargo.toml` の `[package.metadata.fandhe]`）、
//! Android の Java・res（`android/`）、Apple 拡張の Swift（`apple/widget/`、iOS の入口と薄層は `ios/`）を 1 つに集める。
//! Windows は package identity 必須のため対象外（#1208）。
//!
//! 依存方向は本 crate → `fandhe-core` / `fandhe-runtime` / `fandhe-platform-*` の一方向で、
//! egui・`fandhe-device` には依存しない。呼び出し元は画面カタログ
//! （`fandhe-gallery` の `screens/registry.rs` の `effect "home_widget_show"` 行）で、
//! `ProxyApp::update` のフレーム末尾から毎フレーム [`home_widget_show_effect`] が呼ばれる。
//!
//! 扱う範囲は「アプリが保存した 1 行のテキストを、ホーム画面（macOS は通知センター /
//! デスクトップ）のウィジェットに表示する」ことだけ。対象は Android / macOS / iOS。
//! その他の OS は [`UnsupportedHomeWidget`]（`Unsupported`）。複数ウィジェット・画像・操作（タップ）・
//! 定期更新は扱わない。
//!
//! 共有保存先は Apple が App Group コンテナのファイル、Android が `SharedPreferences`。ウィジェット側
//! （Swift / Java）はそこを読んで描画する。
//!
//! # 契約
//!
//! - **`set_text`**: 共有保存先へ書けたら `Ok(())`。保存後にウィジェットの再描画要求
//!   （`reloadAllTimelines` / `AppWidgetManager` の更新通知）を出すが、これはベスト
//!   エフォートで、要求の失敗・空振りは `Ok` のまま（`Ok` が約束するのは「保存できた」
//!   ことで、ウィジェットへの反映ではない。反映は OS 側で非同期・予算制限があり、
//!   要求が失敗した場合は次に再描画要求が通るまで古い表示のままになりうる＝既知の制約）。保存に失敗したら `Err`
//!   （`Internal`）で、成功を装わない（`device-bridge-contracts.md`「6. 嘘の成功」）
//! - **入力検証**: 1 行・[`MAX_TEXT_CHARS`] 文字以内（[`validate_text`]）。改行
//!   （`\n` / `\r` / NEL などの制御文字と U+2028 / U+2029）を含む・長すぎる場合は `Err(InvalidInput)`。黙って切り詰めない。
//!   前後の空白は入力どおり保存する（trim しない、同「8. 秘密値」）。空文字は有効な
//!   入力で、「表示を空にする」ことを意味する
//! - **`current_text`**: 保存済みの値を読む。未保存は `Ok(None)`（空文字を番兵にしない）。
//!   読み出しに失敗したら `Err`（未保存と混同しない）
//! - **ウィジェット 0 個でも保存は成功**: ユーザーがウィジェットを置いていなくても
//!   `set_text` は成功し、`current_text` で読める（再描画要求は空振りしてよい）
//! - **対象外 OS**: 全メソッドが `Err(Unsupported)`。初期化に失敗した実装も
//!   [`UnsupportedHomeWidget`] へ倒す（ダミーの成功実装へは倒さない）
//!
//! # 守る範囲と既知の制約
//!
//! 守るのは 1 プロセス内の呼び出し順での保存結果と、失敗を成功と見せないこと。
//! 既知の制約（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）として、
//! **ウィジェットへの実際の反映は OS 側で非同期**であり保証しない（Apple の reload 予算・
//! Android の更新タイミングで遅れる / 間引かれる）。`Ok` は「保存した」
//! までの意味で、ウィジェットが今その文字を表示していることではない。複数プロセス
//! （ウィジェット拡張プロセスを含む）が同時に保存先を触ったときの食い違いは扱わない。

// unsafe は iOS の Swift 薄層の FFI（`ios.rs`）に限る（`// SAFETY:` を付ける）。iOS だけ deny へ緩める。
// JNI の attach と Activity 取得は `fandhe-platform-android::with_activity` に閉じる。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_os = "macos", target_os = "ios", test))]
#[cfg_attr(not(any(target_os = "macos", target_os = "ios")), allow(dead_code))]
mod macos;

use std::sync::Arc;

pub mod driver;
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;

/// ホーム画面ウィジェットの失敗種別。保存値・パスを含めない固定の種別だけを持つ（`security.md` A09）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HomeWidgetError {
    /// 現在のプラットフォームではホーム画面ウィジェットを提供できない（ドライバが画面側の固定文言へ写す）。
    #[error("このプラットフォームでは未対応です: home_widget")]
    Unsupported,
    /// 入力が不正（改行・制御文字・文字数超過）。
    #[error("入力が不正です: {0}")]
    InvalidInput(&'static str),
    /// 保存・読み出し・JNI の失敗。
    #[error("内部エラーが発生しました: home_widget")]
    Internal,
}

/// 保存できるテキストの最大文字数（`char` 数）。ウィジェットの 1 行表示の目安。
pub const MAX_TEXT_CHARS: usize = 40;

/// ホーム画面ウィジェットの契約（モジュール doc の「契約」節）。
pub trait HomeWidget: Send + Sync {
    /// 表示テキストを保存して再描画を要求する。入力は [`validate_text`] で検証済みの
    /// ものだけを保存する。
    fn set_text(&self, text: &str) -> Result<(), HomeWidgetError>;
    /// 保存済みのテキストを返す。未保存は `Ok(None)`。
    fn current_text(&self) -> Result<Option<String>, HomeWidgetError>;
}

/// 対象外 OS（Windows・Web・Linux）・初期化失敗時のフォールバック。
pub struct UnsupportedHomeWidget;

impl HomeWidget for UnsupportedHomeWidget {
    fn set_text(&self, _text: &str) -> Result<(), HomeWidgetError> {
        Err(HomeWidgetError::Unsupported)
    }

    fn current_text(&self) -> Result<Option<String>, HomeWidgetError> {
        Err(HomeWidgetError::Unsupported)
    }
}

/// 入力が 1 行かつ [`MAX_TEXT_CHARS`] 文字以内かを検証する（各 OS 実装が保存前に呼ぶ）。
pub fn validate_text(text: &str) -> Result<(), HomeWidgetError> {
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(HomeWidgetError::InvalidInput(
            "home_widget text has newline",
        ));
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(HomeWidgetError::InvalidInput("home_widget text too long"));
    }
    Ok(())
}

/// 現在のプラットフォームの `HomeWidget` 実装。macOS は Team ID、iOS は App Group コンテナが取れなければ
/// `UnsupportedHomeWidget`。
/// 状態型に依存しない入口（consumer-app-structure.md §8.2）。フレームワークの外のアプリも、自分の状態型の effect から使える。
pub fn platform_home_widget() -> Arc<dyn HomeWidget> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn HomeWidget>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match macos::macos_default() {
                Some(w) => Arc::new(w),
                None => Arc::new(UnsupportedHomeWidget),
            })
            .clone()
    }
    #[cfg(target_os = "ios")]
    {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn HomeWidget>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match ios::ios_default() {
                Some(w) => Arc::new(w),
                None => Arc::new(UnsupportedHomeWidget),
            })
            .clone()
    }
    #[cfg(target_os = "android")]
    {
        Arc::new(android::AndroidHomeWidget)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
    {
        Arc::new(UnsupportedHomeWidget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display_keeps_screen_wording() {
        assert_eq!(
            HomeWidgetError::InvalidInput("x").to_string(),
            "入力が不正です: x"
        );
        assert_eq!(
            HomeWidgetError::Internal.to_string(),
            "内部エラーが発生しました: home_widget"
        );
    }

    #[test]
    fn accepts_empty_and_keeps_surrounding_spaces_valid() {
        assert!(validate_text("").is_ok());
        assert!(validate_text("  hi  ").is_ok());
    }

    #[test]
    fn rejects_newline_and_too_long() {
        assert!(matches!(
            validate_text("a\nb"),
            Err(HomeWidgetError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_text("a\rb"),
            Err(HomeWidgetError::InvalidInput(_))
        ));
        for c in ['\u{85}', '\u{2028}', '\u{2029}'] {
            assert!(matches!(
                validate_text(&format!("a{c}b")),
                Err(HomeWidgetError::InvalidInput(_))
            ));
        }
        assert!(validate_text(&"あ".repeat(MAX_TEXT_CHARS)).is_ok());
        assert!(matches!(
            validate_text(&"あ".repeat(MAX_TEXT_CHARS + 1)),
            Err(HomeWidgetError::InvalidInput(_))
        ));
    }

    #[test]
    fn unsupported_is_error_for_both_methods() {
        assert!(matches!(
            UnsupportedHomeWidget.set_text("x"),
            Err(HomeWidgetError::Unsupported)
        ));
        assert!(matches!(
            UnsupportedHomeWidget.current_text(),
            Err(HomeWidgetError::Unsupported)
        ));
    }
}

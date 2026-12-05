//! デザイントークン（参照・エイリアス解決）モジュール（TASK-8.4-S3）。
//!
//! 設計は `docs/architecture/token-resolution-architecture.md`。二層アーキテクチャ
//! （REQ-2）上は共通コアに閉じ、描画バックエンドに依存しない純粋なデータ変換とする。
//!
//! - `schema`: スキーマ型（`TokenPath` / `TokenRef` / `TokenValue` / `TokenSet` 等）。
//! - `error`: 型付きエラー `TokenError`（設計文書 §4.2 の 4 分類 + 値検証・ファイル
//!   読み込み・テーマ差分の追加分類。一覧は `error.rs`）。
//! - `resolver`: `TokenResolver`（ベース → テーマ差分 → エイリアスの順で解決する）。
//!   切替 API（`with_themes` / `set_active_theme` / `theme_generation`）もここに置く。
//!   低レベル API（`new` の `theme_overrides` + `set_theme_overrides` + `resolve_all`
//!   による全件無効化・再計算）も存続する。
//! - `theme`: テーマ切替のデータ型 `ThemeVariant` / `Theme` / `ThemePreference`
//!   （`docs/architecture/theme-switching-architecture.md` §2〜§4）。
//! - `color` / `semantic_color`: パレット（`ColorValue`・`color::palette::*`）と、
//!   役割（`SemanticColorRole`）からパレット参照へのエイリアス。
//! - `typography` / `spacing` / `dimension` / `border` / `shadow` / `animation`:
//!   カテゴリ別の検証付き値型・既定スケール・`TokenSet` ビルダー。spacing は
//!   `DimensionValue` を再利用せず `SpacingValue` を使う（カテゴリ取り違えを型で
//!   検出するため）。elevation（`dimension`）は階層値の受け渡しのみを担い、shadow の
//!   陰影表現との合成は未対応。
//! - `platform_theme`: 各カテゴリ既定値の上に iOS HIG / Material Design 3 baseline の
//!   具体値を後勝ちで重ねる合成レイヤ（新規カテゴリ・スキーマ変更なし）。
//!   `platform_theme(platform, variant)` が `Theme` へのブリッジ。
//! - `typed`: カテゴリを型パラメータへ焼き込む `TypedTokenRef<K>`（sealed トレイト
//!   `TokenKind`）。`ui::style_tokens` の `with_*_typed` ビルダーの実体。
//! - `file`（feature `token-file`、既定 off）: 外部 JSON（DTCG 部分準拠）の読み込み・
//!   シリアライズ。参照文字列（`{group.token}`）のパースはここに集約し、`schema` /
//!   `resolver` へは構造化済みの `TokenRef` だけを渡す。
//! - `validation`: `TokenSet` 全体の事前検証 `validate_token_sets` と決定的順序の
//!   集約レポート。値の妥当性は各値型の構築時検証が保証するため再検証しない。
//! - `docgen`: トークン定義から `docs/tokens/design-token-reference.md` を生成する
//!   純粋なデータ変換（I/O なし。鮮度検証は `tests/token_docgen.rs`）。
//!
//! データフロー契約（`token-resolution-architecture.md` §5.3）: `file` → `validation` → `TokenResolver`。
//! `file` は resolver へ直結する API を持たず、外部由来のセットは
//! `TokenResolver::validated` で構築する。
//!
//! `token::scale` は `typography::scale` のため、`spacing::scale`・`animation::scale` は
//! `token::` 直下での衝突を避けてそれぞれ `spacing_scale`・`duration_scale` へ改名して
//! 再エクスポートする（`animation::presets` も同様に `animation_presets` へ改名する）。

mod animation;
mod border;
mod color;
mod dimension;
mod docgen;
mod error;
#[cfg(feature = "token-file")]
mod file;
mod platform_theme;
mod resolver;
mod schema;
mod semantic_color;
mod shadow;
mod spacing;
mod theme;
mod typed;
mod typography;
mod validation;

pub use animation::{
    AnimationValue, DurationValue, EasingValue, animation_token_set, duration_token_set,
    presets as animation_presets, scale as duration_scale,
};
pub use border::{BorderStyleValue, BorderValue, border_token_set, resolve_border_color};
pub use color::ColorValue;
pub use color::{palette, palette_token_set};
pub use dimension::{DimensionValue, ElevationValue, RadiusValue, SizeValue};
pub use dimension::{elevation_level, elevation_token_set, radius_scale, radius_token_set};
pub use dimension::{size_scale, size_token_set};
pub use docgen::{TokenDocSection, default_token_doc_sections, generate_token_reference};
pub use error::TokenError;
#[cfg(feature = "token-file")]
pub use file::{
    MAX_PATH_SEGMENTS, MAX_REFERENCE_LEN, MAX_SEGMENT_LEN, MAX_TOKEN_COUNT, MAX_TOKEN_FILE_BYTES,
    load_token_set_file, parse_token_reference, parse_token_set_json, serialize_token_set_json,
};
pub use platform_theme::{
    ThemePlatform, platform_base_token_set, platform_dark_overrides, platform_theme,
};
pub use resolver::{MAX_ALIAS_DEPTH, ResolvedValue, TokenResolver};
pub use schema::{TokenCategory, TokenDefinition, TokenPath, TokenRef, TokenSet, TokenValue};
pub use semantic_color::{
    SemanticColorMapping, SemanticColorRole, resolve_semantic_color, semantic_color_entry,
};
pub use shadow::{ShadowValue, resolve_shadow_color, shadow_token_set};
pub use spacing::{SpacingValue, scale as spacing_scale, spacing_token_set};
pub use theme::{Theme, ThemePreference, ThemeVariant};
pub use typed::{
    AnimationKind, AnimationTokenRef, BorderKind, BorderTokenRef, ColorKind, ColorTokenRef,
    DurationKind, DurationTokenRef, ElevationKind, ElevationTokenRef, RadiusKind, RadiusTokenRef,
    ShadowKind, ShadowTokenRef, SizeKind, SizeTokenRef, SpacingKind, SpacingTokenRef, TokenKind,
    TypedTokenRef, TypographyKind, TypographyTokenRef,
};
pub use typography::{FontStyleValue, FontWeightValue, TypographyValue};
pub use typography::{family, scale, typography_token_set};
pub use validation::{TokenValidationIssue, TokenValidationReport, validate_token_sets};

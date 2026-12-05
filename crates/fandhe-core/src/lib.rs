//! fandhe-multi-platform の共通コアクレート。
//!
//! 各プラットフォーム統合レイヤ（`fandhe-platform-*` 等）から参照される、プラットフォーム
//! 非依存の宣言的 UI DSL・状態管理・AI 型安全 DSL を提供する。依存方向は最適化レイヤ → 本クレート
//! の一方向で、プラットフォーム固有クレートへは依存しない（`.claude/rules/coding-rust.md` 準拠）。
//!
//! # モジュール構成
//!
//! - `ui`（REQ-1 / REQ-5 / REQ-8）: 宣言的 UI DSL の中核。`Screen<S>` / `Node<S>`、
//!   ウィジェット共通トレイト `Widget<S>` とビルトインウィジェット、ヒットテスト・
//!   ポインタディスパッチ、仮想化リスト、画面遷移スタック
//! - `state`（REQ-13 / TASK-13.1）: 状態アクセス基盤（`ReadFn` / `WriteFn` / `Event` / `StateStore<S>`）
//! - `token`（REQ-8 / TASK-8.4）: デザイントークン基盤（定義スキーマ・テーマ切替・型付き参照 API）
//! - `screens`: AI が生成した画面モジュールの置き場（`ui/mod.rs` には手を入れない）
//! - `tsv`: TSV（タブ区切り値）の純粋関数パーサ。端末依存ゼロ
//! - `utc_date`: UTC の暦日計算（`civil_from_days`）。画面の表示と Windows のタスク境界文字列が共有する
//!
//! # 横断的な契約
//!
//! 各モジュールの契約は個々のモジュール doc にある。複数モジュールをまたぐものだけをここに書く。
//!
//! - 状態アクセスは `ReadFn` / `WriteFn`（関数ポインタ）限定でクロージャを拒否する
//!   （REQ-13 / NFR-9）。環境キャプチャがコンパイル段階で拒否されることは
//!   `tests/compile_fail.rs`（trybuild）で固定している
//! - `Widget<S>` 実装（widget 層）は `&mut S` に直接触れず、`state::Event` を返す
//!   だけのブリッジとして実装する（依存方向: widget 層 → `state`）
//! - `Node::Widget` のうち `fandhe-render-egui` が描画するのは、`docs/ai/SCHEMA.md`
//!   「egui で描画される部品・されない部品」の 18 種だけ。それ以外の `Widget<S>` 実装は描画されず、
//!   macOS・Android・Windows では AX ノードだけを公開する。`render_headless` は `Node::Widget` 自身の
//!   行を出さず、`Widget::children` が返す子ノードだけを書き出す
//! - `ui::RenderMode` は Web 以外のプラットフォームレイヤが無視してよい
//! - `token` の値解決はベース → テーマ差分 → エイリアス解決の順（`token::TokenResolver`）で、
//!   `validate_token_sets` を経た結果のみが `TokenResolver::validated` で構築できる。
//!   `TypedTokenRef` によりトークンカテゴリの取り違えをコンパイル時に検出する（REQ-13）
//! - `token` の公開 API はクレートルートへ再エクスポートする。`token-file`
//!   feature（外部定義ファイル読み込み）は既定で無効
#![forbid(unsafe_code)]

/// `docs/ai/SCHEMA.md`（AI 向け公開 API メタ情報、REQ-13 / TASK-13.2）内の Rust コード例を
/// doctest としてコンパイルし、公開 API の変更で SCHEMA.md が陳腐化したことを `cargo test` で
/// 検知する。SCHEMA.md は AI がコードを書く際にこのファイルを読む前提のため、
/// ここが壊れる = AI 生成コードがビルドできなくなる、を意味する。
#[cfg(doctest)]
#[doc = include_str!("../../../docs/ai/SCHEMA.md")]
mod schema_md {}

pub mod screens;
pub mod state;
pub mod token;
pub mod tsv;
pub mod ui;
pub mod utc_date;

pub use state::{
    Event, ReadAccessor, ReadFn, ReadIndexedFn, StateStore, WidgetValue, WriteAccessor, WriteFn,
};
pub use token::{
    AnimationKind, AnimationTokenRef, AnimationValue, BorderKind, BorderStyleValue, BorderTokenRef,
    BorderValue, ColorKind, ColorTokenRef, ColorValue, DimensionValue, DurationKind,
    DurationTokenRef, DurationValue, EasingValue, ElevationKind, ElevationTokenRef, ElevationValue,
    FontStyleValue, FontWeightValue, MAX_ALIAS_DEPTH, RadiusKind, RadiusTokenRef, RadiusValue,
    ResolvedValue, SemanticColorMapping, SemanticColorRole, ShadowKind, ShadowTokenRef,
    ShadowValue, SizeKind, SizeTokenRef, SizeValue, SpacingKind, SpacingTokenRef, SpacingValue,
    Theme, ThemePlatform, ThemePreference, ThemeVariant, TokenCategory, TokenDefinition,
    TokenDocSection, TokenError, TokenKind, TokenPath, TokenRef, TokenResolver, TokenSet,
    TokenValidationIssue, TokenValidationReport, TokenValue, TypedTokenRef, TypographyKind,
    TypographyTokenRef, TypographyValue, animation_presets, animation_token_set, border_token_set,
    default_token_doc_sections, duration_scale, duration_token_set, elevation_level,
    elevation_token_set, family, generate_token_reference, palette, palette_token_set,
    platform_base_token_set, platform_dark_overrides, platform_theme, radius_scale,
    radius_token_set, resolve_border_color, resolve_semantic_color, resolve_shadow_color, scale,
    semantic_color_entry, shadow_token_set, size_scale, size_token_set, spacing_scale,
    spacing_token_set, typography_token_set, validate_token_sets,
};
#[cfg(feature = "token-file")]
pub use token::{
    MAX_PATH_SEGMENTS, MAX_REFERENCE_LEN, MAX_SEGMENT_LEN, MAX_TOKEN_COUNT, MAX_TOKEN_FILE_BYTES,
    load_token_set_file, parse_token_reference, parse_token_set_json, serialize_token_set_json,
};
pub use ui::{
    AccessibilityRole, Axis, Button, ButtonInput, CanvasWidget, Card, CardInput, CatalogCategory,
    CatalogEntry, CatalogError, Checkbox, CheckboxInput, CheckboxWidget, Dialog, DialogHitRegion,
    DialogInput, DialogWidget, FocusDirection, FocusEntry, FocusRing, GalleryState, Grid,
    GridInput, GridWidget, HitRegion, HitTarget, Icon, IconName, IconSource, IconWidget,
    IconWidgetSource, Image, ImageLoadPhase, ImageSource, ImageWidget, ImageWidgetSource, ImeEvent,
    ImePurpose, ImeRequest, ImeSessionId, InteractionInput, InteractionState, Label, LabelSource,
    LabelWidget, LifecyclePhase, ListItemSource, ListView, ListViewInput, Measurement, Menu,
    MenuHitRegion, MenuInput, ModeSwitcher, Node, PaintCommand, Point, PointerDispatcher,
    PointerEvent, PointerEventKind, ProgressBar, ProgressMode, ProgressWidget, RGBA_MAX_SIDE,
    RadioButton, RadioGroupInput, RadioGroupWidget, Rect, RenderMode, RendererLifecycle,
    ResolvedWidgetStyle, RgbaPixels, SampleState, Screen, ScreenStack, ScrollAxis, ScrollView,
    ScrollViewInput, ScrollViewWidget, Separator, SeparatorOrientation, Size, Slider, SliderInput,
    Spinner, Stack, StackAxis, StackInput, StackWidget, StateStyles, StyleTokenRefs, TabItem, Tabs,
    TextFieldInput, TextFieldWidget, TextInput, TextRole, ToggleSwitch, ToggleSwitchInput, Tooltip,
    TooltipSource, TooltipTextSource, TooltipVisibility, TooltipWidget, VisibleRange, VisualState,
    Widget, WidgetCatalog, WidgetHarness, WidgetId, WindowHints, action_style_refs,
    activate_focus_at, clamp_scroll_offset, click_button, click_button_at, compute_visible_range,
    demo_resolver, display_style_refs, grid_item_range, hit_test, input_style_refs,
    render_headless, request_back, resolve_widget_style, sample_screen, set_widget_value_at,
    style_paint_commands, themed_catalog_lines, themed_sample_lines, themed_style_lines,
    total_content_extent,
};

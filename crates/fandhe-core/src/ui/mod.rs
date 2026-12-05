//! 宣言的 UI 記述の入口モジュール。
//!
//! `docs/spec/04-requirements.md` のデータ要件（`Screen<S>`/`Node<S>` から成る
//! 型付きツリー構造、状態アクセスは関数ポインタ限定）を実装したもの。
//! `docs/spec/03-poc/ai-optimization/dsl`（PoC-6）の型設計を土台とする。
//!
//! - [`node::Node`][]: 画面を構成する要素（`Text`/`TextField`/`Button`/`List`/
//!   `VirtualList`）の型定義（`VirtualList` は TASK-5.5-S2 / REQ-5）
//! - [`screen::Screen`][]: 1 画面の宣言的記述とツリー構築・走査 API（`.text()` /
//!   `.text_field()` / `.button()` / `.list()` / `.virtual_list()` ビルダーを含む、
//!   TASK-1.1-S2。`.virtual_list()` / `visit_windowed` は TASK-5.5-S2）
//! - [`render::render_headless`][]: ノード列をテキスト表現へ変換するヘッドレス描画
//!   マッピング（TASK-1.1-S2）
//! - [`event::click_button`][]: ボタン押下ヘルパー
//! - [`sample::sample_screen`][]: ボタン・リスト・テキストを含む代表 1 画面サンプル
//!   （TASK-1.1-S6。`Screen`/`Node` DSL の使用例）
//! - [`screen_stack::ScreenStack`][] / [`screen::Screen::on_back`][] /
//!   [`event::request_back`][]: 複数 `Screen<S>` を重ねて戻る画面遷移スタック。
//!   状態 `S` は単一共有のまま、画面ごとに `fn(&S) -> Screen<S>` を `push`/`pop` する。
//!   OS の戻る操作は `.on_back()` で登録したハンドラを `state::Event::BackRequested`
//!   経由で発火する
//! - [`render_mode::RenderMode`][] / [`render_mode::ModeSwitcher`][]: 画面単位の DOM/canvas
//!   出力方式選択導線（REQ-4 / TASK-4.4-S3）
//! - [`virtual_list::compute_visible_range`][] / [`virtual_list::VisibleRange`][]:
//!   可視範囲算出（TASK-5.5-S2 / REQ-5、`docs/architecture/list-virtualization-architecture.md`
//!   §3.2〜3.3）。`Node::VirtualList` / `Screen::visit_windowed` の性能経路の基盤で、
//!   `fandhe-render-egui` では `render_virtual_list` が使う
//! - [`virtual_list::grid_item_range`][]: Grid 軸専用の可視行範囲 → 項目 index 範囲変換
//! - [`recycle::ListRecycler`][]: リスト項目再利用機構（TASK-5.5-S3 / REQ-5）。
//!   `Range<usize>` を引数で受け取る自己完結 API。フレームをまたぐ保持は呼び出し側
//!   （`crates/fandhe-render-egui/src/recyclers.rs` の `VirtualListRecyclers<S>`）が担う
//! - [`scroll::total_content_extent`][] / [`scroll::clamp_scroll_offset`][]: リストの
//!   スクロール幾何ヘルパー（TASK-5.5-S5 / REQ-5）。`render_virtual_list` が
//!   `ScrollArea::show_viewport` の viewport から両関数を呼ぶ
//! - [`widget::Widget`] / [`widget::InteractionState`] / [`widget::StateStyles`] 等:
//!   ウィジェット共通トレイト・インタラクション状態（hover/pressed/disabled/focus）・
//!   共通スタイリング基盤（TASK-8.3-S2 / REQ-8 / REQ-9）。
//!   `Node::Widget(Box<dyn widget::Widget<S>>)` が保持する実体が実装する契約で、
//!   `docs/architecture/widget-architecture.md` §4.3 のシグネチャ契約を定義する
//! - [`layout::LayoutTree`][]: レイアウトプロトコル（サイズ計測・配置）基盤
//!   （TASK-8.3-S4 / REQ-8）。taffy を内部実装として使うが公開 API には
//!   露出しない（モジュール doc 参照）
//! - [`catalog::WidgetCatalog`][]（`gallery_screen` / `gallery_state` メソッドを含む）:
//!   ウィジェットカタログ（サンプルギャラリー）（TASK-8.3-S6 / REQ-8）。登録・列挙 API と
//!   ヘッドレスなギャラリー画面を提供する（`Widget<S>` トレイトとは独立）。各エントリの
//!   接続先の型は `catalog::WidgetCatalog::with_builtins` の doc 参照
//!
//! 状態管理・イベント配線全体（Issue #21）は引き続き未対応であり、`sample` モジュールは
//! 現行 API（`.text()` / `.text_field()` / `.button()` / `.list()` ビルダー +
//! `click_button`）のみで組み立てている。
//!
//! 以下のうちウィジェット型（`Widget<S>` の実装）は、宣言層の `Node::Button` 等とは別の
//! ウィジェット実装層の型である。`Label` / `LabelWidget` のように同じ部品に 2 つの型がある組は、
//! 名前・実装とも独立したまま並存させる（型統合しない）。
//!
//! - [`geometry::Point`] / [`geometry::Size`] / [`geometry::Rect`]: ヒットテスト・
//!   ポインタディスパッチが共有する最小ジオメトリ型（TASK-8.3-S3 / REQ-8）
//! - [`hit_test::HitRegion`] / [`hit_test::hit_test`]: レイアウト確定後の矩形ツリーと
//!   座標から対象ウィジェットキーを解決する汎用ヒットテスト API（TASK-8.3-S3）。
//!   矩形の算出方法（レイアウトプロトコル）自体には踏み込まない。
//! - [`label::LabelWidget`][]: ラベル・テキストの状態・イベント処理（TASK-8.3-S11 / REQ-8）
//! - [`text_input::TextInput`]: テキストフィールド（TASK-8.3-S13 / REQ-8）。単一行モノスペース
//!   近似の `measure` / `paint` を提供する（レガシー `Node::TextField`（`.text_field()`）は
//!   設計文書 §4.1 の温存方針により変更しない）。`TextInput` は egui・web-dom では描画されず、
//!   糖衣の `Screen::text_input` は非推奨（#260）。
//! - [`text_field::TextFieldWidget`][] / [`text_field::TextFieldInput`][]: テキスト
//!   フィールドの状態・イベント処理（TASK-8.3-S14 / REQ-8）。編集バッファ・カーソルは
//!   char 単位で持ち、確定（`Commit`）は `state::Event::TextFieldChanged` へブリッジする
//!   のみで widget 層から `&mut S` へは触れない。
//! - [`pointer::PointerEvent`] / [`pointer::PointerDispatcher`]: press/release/capture の
//!   ポインタイベントディスパッチ（TASK-8.3-S3）。ヒットテストで解決したウィジェットキーから
//!   クリック確定を判定し、`state::Event` へブリッジする（状態 `S` の実書き換えは
//!   `StateStore::dispatch` に委譲する）。
//! - [`label::Label`] / [`label::LabelSource`]: 状態 `S` に束縛されたテキスト表示
//!   （`LabelSource::Bound`、関数ポインタ限定）を `Node::Widget` 経由で提供する
//!   （TASK-8.3-S10 / REQ-8 / REQ-13。`Node::Text` は状態非依存の静的文字列）。
//!   `widget::Widget::sync_from_state` の未配線契約（`render_headless` 等の
//!   バックエンドは `&mut` 経路を持たず `paint()` へ委譲しない）を維持する。
//! - [`harness::WidgetHarness`] / [`harness::LifecyclePhase`]: ウィジェットテスト
//!   ハーネス（TASK-8.3-S5 / REQ-8）。設計文書 §4.4 の 7 状態ライフサイクル
//!   （宣言 → mount → update → layout → paint → event → unmount）と再利用条件
//!   （状態バージョン不変ならスナップショットを再構築しない）をテストケース化する
//!   駆動・観測 API。
//! - [`button::Button`]: ボタン（TASK-8.3-S7/S8 / REQ-8 / REQ-13）。押下（`ButtonInput`、
//!   `apply_input` / `handle_input`）は `state::Event::ButtonClicked` へブリッジするのみで
//!   widget 層は `&mut S` に触れない。
//! - [`list_view::ListView`] / [`list_view::ListItemSource`] / [`list_view::ListViewInput`]:
//!   リスト（TASK-8.3-S16/S17 / REQ-8 / REQ-13）。`Node::List` / `Node::VirtualList`
//!   （DSL 側の子ノード展開機構）とは別物。状態・イベント処理（`item_at` / `press` /
//!   `release` / `apply_input` / `handle_input` / `set_disabled` / `visual_state`）は
//!   `ListView<S>` が直接持ち、行確定は `ButtonClicked` へブリッジするのみで `&mut S` へ
//!   直接触れない。`hit_test` は矩形内判定（`list_view` モジュール doc 参照）。
//! - [`checkbox::Checkbox`]: チェックボックス（TASK-8.3-S19 / REQ-8 / REQ-13）。
//! - [`checkbox::CheckboxWidget`][] / [`checkbox::CheckboxInput`][]: チェックボックスの
//!   状態・イベント処理（TASK-8.3-S20 / REQ-8）。チェック状態は制御型（`ReadFn<S, bool>`
//!   経由の `sync_from_state` のみが表示値を更新し、編集バッファ・dirty 管理は持たない）。
//!   `AccessibilityRole::CheckBox` を `Checkbox` と共用する。
//! - [`radio_button::RadioButton`]: ラジオボタン（TASK-8.3-S22 / REQ-8 / REQ-13）。
//!   グループ内排他選択は専用コンテナ型を導入せず、同一グループの全 `RadioButton` が
//!   同じ状態フィールド（同じ `get` / `set`）を共有することで表現する。
//! - [`radio_group::RadioGroupWidget`] / [`radio_group::RadioGroupInput`]: ラジオボタン
//!   グループの状態・イベント処理（TASK-8.3-S23 / REQ-8）。選択肢一覧をグループ単位で
//!   保持し、排他選択の SSOT はアプリ状態 `S`（`Option<usize>`）に置く。確定は
//!   `ButtonClicked` へブリッジするのみで widget 層は `&mut S` に触れない。
//! - [`toggle_switch::ToggleSwitch`] / [`toggle_switch::ToggleSwitchInput`][]: トグル
//!   スイッチ（TASK-8.3-S25/S26 / REQ-8 / REQ-13）。専用ロール `AccessibilityRole::Switch`
//!   で `CheckBox` と区別する。状態・イベント処理は `ToggleSwitch` が直接持ち、トグル確定は
//!   `ButtonClicked` へブリッジするのみで widget 層から `&mut S` へ直接触れない。
//! - [`slider::Slider`]: スライダー（TASK-8.3-S28/S29 / REQ-8 / REQ-13）。
//!   `min`/`max`/`step` は構築時に正規化し（非有限値・逆転範囲の
//!   フォールバック）、ドラッグ（`press`/`drag`/`release`/`cancel_press`）・キーボード
//!   （[`slider::SliderInput`] 経由の `handle_input`）で値を変え `step` へスナップする。
//! - [`progress::ProgressBar`] / [`progress::Spinner`]: プログレス表示（TASK-8.3-S31 /
//!   REQ-8）。`ProgressBar` は determinate（`ReadFn<S, f32>` 経由・0.0..=1.0 へ正規化）、
//!   `Spinner` は indeterminate（状態バインディングなし）。専用ロール
//!   `AccessibilityRole::ProgressIndicator` を共用する。
//! - [`progress::ProgressWidget`] / [`progress::ProgressMode`]: プログレス表示の
//!   状態・イベント処理（TASK-8.3-S32 / REQ-8）。determinate は `sync_from_state` のみが
//!   `cached_fraction` を更新する制御型（`[0.0, 1.0]` クランプ・非有限値は `0.0`）、
//!   indeterminate は位相 `phase` を `advance(elapsed_secs)` で前進させる（壁時計は
//!   プラットフォームレイヤが駆動）。`hit_test` は常に `false`。preview 経路からは
//!   呼び出せないため `WidgetCatalog` には未接続（`catalog::WidgetCatalog::with_builtins`
//!   doc 参照）。
//! - [`image::Image`]: 画像（TASK-8.3-S34 / REQ-8 / REQ-9 / REQ-13）。画像ソース識別子は
//!   不透明文字列として保持するのみで実デコード・I/O は行わない。
//! - [`image_widget::ImageWidget`][]: 画像の状態・イベント処理（TASK-8.3-S35 / REQ-8）。
//!   ロード状態機械 [`image_widget::ImageLoadPhase`]（未開始 / ロード中 / 完了 / 失敗）を
//!   持ち、実デコード・I/O を担うプラットフォームレイヤからの通知（`notify_load_started` /
//!   `notify_load_succeeded` / `notify_load_failed`）でのみ遷移する。
//! - [`icon_widget::IconWidget`][] / [`icon_widget::IconWidgetSource`][]: アイコンの
//!   状態・イベント処理（TASK-8.3-S38 / REQ-8 / REQ-9 / REQ-13）。アイコン識別子は
//!   不透明文字列として `sync_from_state` でキャッシュするのみで実グリフ解決は行わない。
//!   装飾的アイコン（`decorative`）は `paint` の `Text`（アクセシビリティラベル）を
//!   省略する（REQ-9）。`AccessibilityRole::Image` を流用する。
//! - [`icon::Icon`]: アイコン（TASK-8.3-S39 / REQ-8 / REQ-9 / REQ-13）。API 面の判断根拠は
//!   `icon.rs` モジュール doc 参照。`AccessibilityRole::Image` を共用する。
//! - [`scroll_view::ScrollView`] / [`scroll_view::ScrollAxis`]: スクロールビュー
//!   （TASK-8.3-S40 / REQ-8 / REQ-9）。単一の子コンテンツ（`Box<dyn Widget<S>>`）を
//!   ビューポート内に配置するコンテナ型で、`sync_from_state` は子へ委譲するのみ。
//!   オフセットの上限クランプは [`scroll::clamp_scroll_offset`] を再利用する。
//!   専用ロール `AccessibilityRole::ScrollView`。
//! - [`scroll_view_widget::ScrollViewWidget`][] / [`scroll_view_widget::ScrollViewInput`][]:
//!   スクロールビューの状態・イベント処理（TASK-8.3-S41 / REQ-8）。オフセット・
//!   ビューポート/コンテンツ実寸・ドラッグ状態はウィジェットローカル状態として持つ。
//!   入力は意味づけ済みの `ScrollViewInput` で表現する（生キーコード・文字列は持たない、
//!   OWASP A03 対策）。
//! - [`stack_grid::Stack`] / [`stack_grid::Grid`]: スタック・グリッド（TASK-8.3-S43 /
//!   REQ-8 / REQ-9）。`children`（`Vec<Box<dyn Widget<S>>>`）を `Stack` は主軸方向
//!   （[`layout::FlexDirection`]）へ、`Grid` は固定列数の行優先（row-major）で配置する。
//!   専用ロール `AccessibilityRole::Group` を両者で共用する。
//! - [`stack_grid_widget::StackWidget`] / [`stack_grid_widget::GridWidget`]: スタック・
//!   グリッドの状態・イベント処理（TASK-8.3-S44 / REQ-8）。子ごとの配置矩形算出
//!   （`child_rect`/`child_at`）とフォーカス走査（disabled スキップ・端クランプ。ラップ
//!   しない点で `radio_group::RadioGroupWidget` の roving focus とは異なる）を提供する。
//! - [`dialog::Dialog`]: ダイアログ・モーダル（TASK-8.3-S46 / REQ-8）。開閉状態の SSOT は
//!   アプリ状態 `S`（`ReadFn<S, bool>` 経由）に置き、`sync_from_state` のみが表示キャッシュ
//!   `cached_open` を更新する。閉状態は「存在しないもの」として扱い（`measure` ゼロ寸法・
//!   `paint` 空・`hit_test` 常に `false`）。専用ロール `AccessibilityRole::Dialog`。
//! - [`dialog_widget::DialogWidget`][] / [`dialog_widget::DialogInput`][] /
//!   [`dialog_widget::DialogHitRegion`][]: ダイアログの状態・イベント処理（TASK-8.3-S47 /
//!   REQ-8）。開閉イベント（Esc・閉じるボタン確定・背景（スクリム）クリック）は
//!   `Event::ButtonClicked` へブリッジし、専用イベントバリアントは新設しない。
//! - [`menu::Menu`]: メニュー・ドロップダウン（TASK-8.3-S49 / REQ-8）。開閉状態・選択中
//!   項目 index の SSOT はアプリ状態 `S`（`ReadFn<S, bool>` / `ReadFn<S, Option<usize>>`
//!   経由）。閉状態はトリガー矩形のみ、開状態はトリガー + ポップアップ（項目数分の
//!   `Text`）を計測・描画・ヒットテストの対象とする。矩形計算は `trigger_size` /
//!   `popup_size` へ集約し `measure` / `paint` / `hit_test` で共有する。専用ロール
//!   `AccessibilityRole::ComboBox`。
//! - [`menu::MenuHitRegion`][] / [`menu::MenuInput`][]: メニューの状態・イベント処理
//!   （TASK-8.3-S50 / REQ-8）。座標解決済み領域 [`menu::MenuHitRegion`] を受け取る
//!   `apply_pointer` で開閉トグル・項目選択・外側クリック閉じを `ButtonClicked` へ
//!   ブリッジするのみで widget 層は `&mut S` に触れない。キーボードは roving focus
//!   （`focused_item`）だが selection-follows-focus は**しない**（`menu.rs` モジュール doc 参照）。
//! - [`tabs::Tabs`]: タブ（TASK-8.3-S52 / REQ-8）。選択中タブ index の SSOT はアプリ状態
//!   `S`（`ReadFn<S, usize>` 経由）。タブ見出し・タブバー・コンテンツ領域の寸法計算は
//!   `tab_size` / `bar_size` / `content_area_size` へ集約して 3 箇所で共有する。専用ロール
//!   `AccessibilityRole::TabList`。
//! - [`tab_bar::TabBarWidget`] / [`tab_bar::TabBarInput`]: タブの状態・イベント処理
//!   （TASK-8.3-S53 / REQ-8）。選択中インデックスの SSOT はアプリ状態 `S`
//!   （`Option<usize>`）に置き、確定は `ButtonClicked` へブリッジするのみで widget 層は
//!   `&mut S` に触れない。
//!   `AccessibilityRole::TabList` を共用する。
//! - [`tooltip::Tooltip`] / [`tooltip::TooltipSource`]: ツールチップ（TASK-8.3-S55 /
//!   REQ-8）。`measure` はアンカーの計測結果をそのまま返す（バブルはレイアウト空間を
//!   消費しないオーバーレイ）。表示・非表示は明示 API（`show` / `hide`）のみで切り替える。
//!   専用ロール `AccessibilityRole::Tooltip`。
//! - [`tooltip_widget::TooltipWidget`][] / [`tooltip_widget::TooltipVisibility`][] /
//!   [`tooltip_widget::TooltipTextSource`][]: ツールチップの状態・イベント処理
//!   （TASK-8.3-S56 / REQ-8）。可視性状態機械 `TooltipVisibility`（`Hidden` →
//!   `PendingShow` → `Visible`）を持ち、ホバー開始からの表示遅延を `advance(elapsed_secs)`
//!   で前進させる。フォーカス獲得は遅延なしで即時表示する（WAI-ARIA 慣例、REQ-9）。
//!   可視性はアプリ状態 `S` に属さない widget 内部状態のため `state::Event` へは
//!   ブリッジしない。
//! - [`card::Card`] / [`card::CardInput`] / [`card::Separator`] /
//!   [`card::SeparatorOrientation`]: カード・セパレータ（TASK-8.3-S58/S59 / REQ-8）。
//!   `Card` は子を縦積みするグルーピングコンテナ（`padding` 分は `measure` の寸法計算のみに
//!   反映し描画へは反映しない）で、`AccessibilityRole::Group` を共用し、タップ可能化
//!   （opt-in、`with_tap_label`）と `CardInput::Activate` によるキーボード活性化を持つ。
//!   `Separator` は水平・垂直の向きを持つ非インタラクティブな区切り線で、専用ロール
//!   `AccessibilityRole::Separator`。
//! - [`style_tokens::StyleTokenRefs`] / [`style_tokens::resolve_widget_style`] 等:
//!   基本ウィジェット（Action/Input/Display カテゴリ）へのトークン適用配線
//!   （TASK-8.4-S14 / REQ-8）。`ui::widget::StateStyles` を `T = StyleTokenRefs` で
//!   インスタンス化し、`crate::token::TokenResolver` 経由で解決した具体値を
//!   `PaintCommand::StyledRect` / `StyledText` へ橋渡しする（`style_tokens.rs` モジュール
//!   doc 参照）。
//! - [`text_selection::CharOffset`] / [`text_selection::SelectionRange`] /
//!   [`text_selection::OffsetError`] 等: カーソル・選択範囲管理（TASK-8.5-S4 / REQ-8）。
//!   `docs/architecture/ime-architecture.md` §4.6「文字インデックス正規化方針」に従い、
//!   winit の byte offset・iOS/Android の UTF-16 offset を `fandhe-core` 契約の char 単位
//!   オフセットへ正規化する変換関数群と、選択範囲型 `SelectionRange` を提供する。
//! - [`composition_display::CompositionDisplay`][]: コンポジション（未確定文字列）表示合成
//!   （TASK-8.5-S5 / REQ-8）。`docs/architecture/text-input-state-model.md` §4.4 の
//!   表示文字列導出（純関数）を [`widget::PaintCommand::CompositionText`] へ落とす。
//!   `Composition` 型に依存しない純関数構成を維持する（`composition_display.rs`
//!   モジュール doc 参照）。
//! - [`ime_cursor_area::ImeCursorAreaParams`] / [`ime_cursor_area::ime_cursor_area`]:
//!   変換候補ウィンドウの位置計算（TASK-8.5-S6 / REQ-8）。カーソル座標（`anchor` /
//!   `preedit` / `preedit_cursor`）から `ImeRequest::SetCursorArea` へ渡す論理ピクセル
//!   矩形を計算する（`ime-architecture.md` §4.2〜§4.3）。
//! - [`focus::FocusRing`] / [`focus::FocusEntry`] / [`focus::FocusDirection`] /
//!   [`focus::WindowHints`]: Android TV 等のリモコン操作向けフォーカス移動・
//!   再解決コア（TASK-17.2 / REQ-17、`docs/architecture/tv-focus-navigation-architecture.md`
//!   §3・§4.4・§5）。`Node::Button` / `Node::IndexedButton` / `Node::CellButton` のみをフォーカス可能と
//!   定義し（§3.1）、`Axis`（node.rs）に基づく軸解決アルゴリズムで 4 方向すべてを
//!   単一規則で解決する（§4.4）。`id`（`WidgetId`）比較による構造変化の自動検知・
//!   三段探索（観測キャッシュ照会 → 有界全域探索 → 先頭フォールバック）での復旧を
//!   自己更新型 API（`FocusRing::rebuild`）として提供する。`VirtualList` の描画窓
//!   （`VisibleRange`）は保持・変更しない（§4.6、プラットフォームレイヤの責務）。
//!   決定ボタン押下の実発火は [`event::activate_focus_at`] が別途担う（§5）。

mod button;
mod canvas;
mod card;
mod catalog;
mod checkbox;
mod composition_display;
mod dialog;
mod dialog_widget;
mod event;
mod focus;
mod geometry;
mod harness;
mod hit_test;
mod icon;
mod icon_widget;
mod image;
mod image_widget;
mod ime;
mod ime_cursor_area;
mod ime_focus;
mod label;
mod layout;
mod list_view;
mod menu;
mod node;
mod pointer;
mod progress;
mod radio_button;
mod radio_group;
mod recycle;
mod render;
mod render_mode;
mod sample;
mod screen;
mod screen_stack;
mod scroll;
mod scroll_view;
mod scroll_view_widget;
mod slider;
mod stack_grid;
mod stack_grid_widget;
mod style_tokens;
mod tab_bar;
mod tabs;
mod text_field;
mod text_input;
mod text_selection;
mod theme_demo;
mod toggle_switch;
mod tooltip;
mod tooltip_widget;
mod virtual_list;
mod widget;

pub use button::{Button, ButtonInput};
pub use canvas::CanvasWidget;
pub use card::{Card, CardInput, Separator, SeparatorOrientation};
pub use catalog::{CatalogCategory, CatalogEntry, CatalogError, GalleryState, WidgetCatalog};
pub use checkbox::{Checkbox, CheckboxInput, CheckboxWidget};
pub use composition_display::CompositionDisplay;
pub use dialog::Dialog;
pub use dialog_widget::{DialogHitRegion, DialogInput, DialogWidget};
pub use event::{
    activate_focus_at, click_button, click_button_at, request_back, set_widget_value_at,
};
pub use focus::{FocusDirection, FocusEntry, FocusRing, WindowHints};
pub use geometry::{Point, Rect, Size};
pub use harness::{LifecyclePhase, WidgetHarness};
pub use hit_test::{HitRegion, HitTarget, hit_test};
pub use icon::{Icon, IconName, IconSource};
pub use icon_widget::{IconWidget, IconWidgetSource};
pub use image::{Image, ImageSource};
pub use image_widget::{ImageLoadPhase, ImageWidget, ImageWidgetSource};
pub use ime::{ImeEvent, ImePurpose, ImeRequest, ImeSessionId};
pub use ime_cursor_area::{ImeCursorAreaParams, ime_cursor_area};
pub use ime_focus::{FocusTransition, ImeFocusCoordinator};
pub use label::{Label, LabelSource, LabelWidget};
pub use layout::{
    AvailableSpace, Dimension, FlexDirection, LayoutConstraints, LayoutError, LayoutNodeId,
    LayoutPoint, LayoutRect, LayoutSize, LayoutStyle, LayoutTree, Measure,
};
pub use list_view::{ListItemSource, ListView, ListViewInput};
pub use menu::{Menu, MenuHitRegion, MenuInput};
pub use node::{Axis, Node, RGBA_MAX_SIDE, RgbaPixels, TextRole};
pub use pointer::{PointerDispatcher, PointerEvent, PointerEventKind};
pub use progress::{ProgressBar, ProgressMode, ProgressWidget, Spinner};
pub use radio_button::RadioButton;
pub use radio_group::{RadioGroupInput, RadioGroupWidget};
pub use recycle::ListRecycler;
pub use render::render_headless;
pub use render_mode::{ModeSwitcher, RenderMode, RendererLifecycle};
pub use sample::{
    SampleState, add_item, expand_items, get_memo, increment_count, sample_screen, set_memo,
};
pub use screen::Screen;
pub use screen_stack::ScreenStack;
pub use scroll::{clamp_scroll_offset, total_content_extent};
pub use scroll_view::{ScrollAxis, ScrollView};
pub use scroll_view_widget::{ScrollViewInput, ScrollViewWidget};
pub use slider::{Slider, SliderInput};
pub use stack_grid::{Grid, Stack};
pub use stack_grid_widget::{GridInput, GridWidget, StackAxis, StackInput, StackWidget};
pub use style_tokens::{
    ResolvedWidgetStyle, StyleTokenRefs, action_style_refs, display_style_refs, input_style_refs,
    resolve_widget_style, style_paint_commands,
};
pub use tab_bar::{TabBarInput, TabBarWidget};
pub use tabs::{TabItem, Tabs};
pub use text_field::{TextFieldInput, TextFieldWidget};
pub use text_input::TextInput;
pub use text_selection::{
    CharOffset, OffsetError, SelectionRange, byte_offset_at, char_offset_from_byte,
    char_offset_from_utf16, is_grapheme_boundary, next_grapheme_boundary, prev_grapheme_boundary,
    try_char_offset_from_byte, try_char_offset_from_utf16, try_selection_from_byte_range,
    try_selection_from_utf16_range, utf16_offset_at,
};
pub use theme_demo::{
    demo_resolver, themed_catalog_lines, themed_sample_lines, themed_style_lines,
};
pub use toggle_switch::{ToggleSwitch, ToggleSwitchInput};
pub use tooltip::{Tooltip, TooltipSource};
pub use tooltip_widget::{TooltipTextSource, TooltipVisibility, TooltipWidget};
pub use virtual_list::{VisibleRange, compute_visible_range, grid_item_range};
pub use widget::{
    AccessibilityRole, InteractionInput, InteractionState, Measurement, PaintCommand, StateStyles,
    VisualState, Widget, WidgetId,
};

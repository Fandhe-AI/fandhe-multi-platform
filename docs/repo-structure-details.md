# リポジトリ構成の詳細（ソースのツリー）

CLAUDE.md の「Repository Structure」から移したソースのツリーの詳細。トップレベルの 1 行要約と `.claude/` は CLAUDE.md にある。

```text
fandhe-multi-platform/
├── crates/
│   ├── cargo-fandhe/            # 機能宣言（[package.metadata.fandhe]）の検証と統合規則。`cargo fandhe check`（#1160）・`cargo fandhe gen`（#1176、ネイティブ設定の生成）・`cargo fandhe verify-scope`（#1178、選ばなかった機能の混入検査）・`cargo fandhe run`/`build`（#1201、OS 向けのビルドと起動。`docs/architecture/run-build-cli.md`）、forbid(unsafe_code)
│   ├── fandhe/                  # 入口 crate。利用者が依存する 1 つの crate で、端末機能を feature（対応表の id）で選ぶ。契約だけを再公開し、画面の組み立ては `fandhe::app`（#1199、TASK-21.5）。各 OS の入口の中身（`src/entry/`、起動前の登録・ソフトキーボード・iOS の入力欄）も持つ（#1200）。終了処理・再生成時の破棄は機能 crate が `fandhe-runtime` の登録表へ登録する（#1453）
│   ├── fandhe-macros/           # `#[fandhe::main]`（画面を作る関数 1 つから各 OS の入口を生成する proc-macro、#1200）
│   ├── fandhe-cap-*/            # 端末機能 1 つにつき 1 crate（契約・effect ドライバ `driver`・OS 別実装・宣言 `[package.metadata.fandhe]`。egui 非依存。`crates/fandhe-cap-*` を workspace の glob で拾う。契約は `docs/architecture/capability-crate-contract.md`、足す手順は expand-capability の「機能 crate の足し方」節（iOS のアプリ拡張は同節の「iOS のアプリ拡張を持つ機能」）、移行の記録は `docs/operations/capability-crate-migration.md`、TASK-21.3・21.4）
│   ├── fandhe-core/             # 共通コア（UI DSL・状態管理・AI 型安全 DSL、forbid(unsafe_code)）
│   │   ├── src/lib.rs           # 役割要約・モジュール地図（ui / state / token / screens）
│   │   └── src/screens/         # AI が生成した画面モジュールの置き場（`ui/mod.rs` には手を入れない）
│   ├── fandhe-device/           # 機能 crate が共有する OS に触れない型・検証・定数（consumer-app-structure.md §8。名前は #1215）
│   ├── fandhe-gallery/          # 画面カタログ（非公開）。画面の登録・名前での画面選択・検証用アプリ（TV フォーカス・プロトタイプ・計測）と、各 OS の最終成果物（`#[fandhe::main]`、デスクトップ・iOS の bin、Android・Web の cdylib）、TASK-21.2 / #1165・#1200
│   ├── fandhe-fonts/            # CJK フォント資産（Noto Sans JP 埋め込み）
│   ├── fandhe-platform-android/ # Android 共通層（AndroidApp の保持・JNI 定型 `with_activity`・Intent の配送 `deliverIntents`・insets と入力を配る口 `HostInsets` / `HostInput`、egui 非依存、TASK-21.2 / #1166・#1325・#1327）
│   ├── fandhe-platform-apple/   # Apple（iOS / macOS）共通層（build script helper・共有ヘッダ・is_main_thread・UIScene 化シム・URL と背景転送の完了を配る application delegate、TASK-21.2 / #1168・#1325）
│   ├── fandhe-platform-web/     # Web 共通層（Applier・マウントの生存管理と解放・権限の問い合わせ・クエリの復号、DOM レンダラ非依存、TASK-21.4 / #1185）
│   ├── fandhe-platform-windows/ # Windows 共通層（メインウィンドウ HWND の保持・COM 初期化ガード `ComInit`、egui 非依存、TASK-21.4 / #1184）
│   ├── fandhe-prototype/        # プロトタイプアプリ共通コード（TASK-2.2）
│   ├── fandhe-render-egui/      # egui による実描画（Node → egui）とアプリ起動（デスクトップ・Android・iOS・Web）。eframe の型を公開しない（TASK-21.2 / #1164、forbid(unsafe_code)）
│   ├── fandhe-runtime/          # 起床と完了通知・要求追跡（CompletionSender・EffectFn・RequestSlot・PublicEntry）・終了処理と再生成時の破棄の登録表（`teardown`、#1453）・画素の保管所（`image_store`、識別子ごとに複数枚・LRU）・時間予約（`timer`、`CompletionSender::after`）・描画層の口（HostView）と Renderer trait（egui 非依存、TASK-21.2 / #1162・#1163・#1302・#1291）
│   ├── fandhe-swiftui-bridge/   # SwiftUI 統合レイヤ（codec・ffi・error）
│   ├── fandhe-web-dom/          # Web ターゲット向け DOM 出力レンダラ（HTML・SEO・a11y）と Web の確認用マウント（`demo.rs`）。移行前からの機能の Web 実装も残る（新しい機能の Web は機能 crate の `src/web.rs`）
│   └── fandhe-winit-ime/        # IME 統合レイヤ（winit ← → fandhe-core）
│
├── docs/
│   ├── spec/                    # 仕様書サブモジュール（読み取り専用・別リポ管理）
│   │                             # REQ-N / TASK-N.M・マイルストーン M1〜M6
│   ├── guide/                   # 利用者向けの導入手順（getting-started.md）
│   ├── architecture/            # 設計文書（責務分界・IME・トークン・Web・SwiftUI ブリッジ等）
│   ├── environment/             # 開発環境のセットアップ手順
│   ├── device/                  # 端末機能の対応表（SSOT は capabilities/*.json、生成物は git 管理外）
│   ├── ai/                      # AI 向けメタ情報（SCHEMA.md。利用者のリポジトリでの読み替えは冒頭の節）
│   ├── operations/              # 運用手順書（ビルドパイプライン・署名）
│   ├── ime/                     # IME 使用ガイド
│   ├── claude-md-details.md     # `CLAUDE.md` から原文のまま移した詳細
│   └── tokens/                  # デザイントークン（定義・参照ガイド）
│
├── skills/
│   └── fandhe-app/              # 利用者のアプリへ配る AI スキル（SKILL.md・reference.md。reference.md は fandhe の doctest がコンパイル、#1205）。`.claude/skills/` はこのリポの開発用で別物
│
├── scripts/
│   ├── help.sh / setup.sh / lint.sh / lib.sh  # Makefile 入口の実体（help は Make 非依存の一覧）
│   ├── android/                 # Android ビルド・テスト・検証スクリプト
│   │                             # setup・build・verify・計測（フレームレート・メモリ等）
│   ├── apple/                   # Apple（watchOS・visionOS・iOS・macOS）ビルド・Rust ブリッジ
│   ├── audit/                   # コード品質監査（unsafe-audit.sh）・成果物への未選択機能の混入検査（verify-capability-scope.sh）・公開する crate の同梱物の検査（verify-package.sh）・Rust の最低版の検査（check-msrv.sh）
│   ├── build/                   # プラットフォーム横断ビルド・ストア提出パイプライン
│   ├── ios/                     # iOS シミュレータ向けビルド・実描画確認スクリプト
│   ├── device/                  # 端末機能の対応表生成・人手確認の issue 操作・機能 crate への移行ツール（migrate-capability.mjs）
│   ├── metrics/                 # 行数計測・メモリ計測・バイナリサイズ計測（計測専用 Gradle プロジェクト含む）
│   ├── pr/                      # PR マージガード（guarded-merge.sh・merge-guard-hook.sh）
│   ├── release/                 # crates.io への公開（publish-crates.sh。依存の下から流し、止まったら続きから）
│   ├── web/                     # Web（wasm32）ビルド・検証・性能計測スクリプト
│   └── windows/                 # Windows ビルド・計測スクリプト（PowerShell）
│
├── patches/                     # 依存クレートへの upstream 未取り込みパッチ（winit 0.30.13 向け IME 修正、docs/architecture/ime-known-constraints.md §3.6）
│
├── platforms/
│   ├── android/                 # Android Gradle プロジェクト（GameActivity ベース）
│   │   └── app/                 # MainActivity ラッパー + fandhe-gallery cdylib
│   └── apple/                   # watchOS / visionOS / iOS Xcode プロジェクト（XcodeGen SSOT）
│       ├── FandheMemBaselineApp/ # iOS メモリ計測ベースラインアプリ（計測専用）
│       └── FandheMemNativeApp/   # iOS メモリ計測ネイティブ比較アプリ（計測専用）
│
├── benchmarks/                  # Flutter・ネイティブとの比較（表と測り方は README.md、#1971）
│   ├── fandhe-app/              # 比較に使う fandhe 側のアプリ（入口 crate と `#[fandhe::main]` だけで作る）
│   ├── coldstart/               # コールドスタート計測用ネイティブ SDK 比較アプリ
│   │   ├── ios-native/          # SwiftUI 最小アプリ（XcodeGen プロジェクト）
│   │   └── android-native/      # Jetpack Compose 最小アプリ（独立 Gradle プロジェクト）
│   └── memory/                  # React Native / Flutter 実測比較アプリ
│       ├── react-native/        # RN 最小比較アプリ（検証専用フィクスチャ）
│       └── flutter/             # Flutter 最小比較アプリ（検証専用フィクスチャ）
│
├── examples/
│   └── tap-game/                # テスト配布（TestFlight・Play の内部テスト）で確かめる小さなタップゲーム（#2016）
```

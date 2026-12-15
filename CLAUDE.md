# CLAUDE.md

## Overview

fandhe-multi-platform は Rust 製のマルチプラットフォーム対応フレームワーク。iOS / Android / Android TV / iPad / watchOS / Vision Pro / macOS / Windows / Linux / Web へ共通基盤で一括デプロイし、ストア公開用ビルドまで生成することを目指す。

設計思想: (1) ネイティブ同等のパフォーマンス、(2) Rust の特性活用（メモリ安全性・型安全性）、(3) AI 開発への最適化（AI 型安全 DSL）。

仕様書は [Fandhe-AI/fandhe-multi-platform-spec](https://github.com/Fandhe-AI/fandhe-multi-platform-spec) で管理し（非公開）、`docs/spec/` にサブモジュールとして取り込んでいる（アクセス権がある場合のみ `git submodule update --init --checkout docs/spec`。ビルドには不要）。開発は `docs/spec/06-roadmap.md` のマイルストーン M1〜M6 に従う。

## Repository Structure

```
fandhe-multi-platform/
├── CLAUDE.md                    # 開発ガイドライン・委譲方針・規約・subagent 定義
├── README.md                    # プロジェクト概要・セットアップ手順
├── AGENTS.md                    # レビュー観点集（ai-review（codex・antigravity ほか）が PR の base コミットの本書を基準に読む）
├── CHANGELOG.md                 # 利用者に効く変更と移行手順（全 crate で 1 つ。書き方は docs/architecture/versioning-policy.md）
├── skills-lock.json             # 導入スキルの記録（skills add の履歴）
├── Cargo.toml                   # workspace ルート
├── Makefile                     # よく使うコマンドの薄い入口（実体は scripts/ か cargo 1 行。.claude/rules/makefile.md、make skill）
├── lefthook.yml                 # Git hooks 設定（pre-commit・commit-msg）
├── Dockerfile                   # 開発用コンテナ定義（共通コア・Linux・wasm32）
├── compose.yaml                 # docker compose 定義（ローカル開発環境）
├── .editorconfig                # エディタ設定（改行・インデント・末尾空白の統一）
│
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
│
├── .github/
│   └── workflows/               # CI ワークフロー（GitHub ホスト ubuntu-latest、Apple 限定コードの clippy のみ macos-latest〔main への push のみ〕。ai-review の review ジョブ〔codex・antigravity・local LLM〕のみ self-hosted。軽量の job のみ別枠で gha-light-public 可）
│
└── .claude/
    ├── agents/                  # カテゴリ別 subagent 定義ファイル
    │   ├── research/            # explorer, reference-researcher
    │   ├── implement/           # core-builder, platform-builder, web-builder, build-pipeline-builder
    │   ├── testing/             # test-runner
    │   ├── quality/             # reviewer, security-auditor, linter
    │   └── docs/                # docs-writer
    ├── rules/                   # 運用ルール（委譲・Rust・セキュリティ・CI 等）
    ├── skills/                  # 導入スキル（skills-lock.json で管理）
    ├── workflows/               # implement-issue-tree.js（skills への相対 symlink）
    └── settings.json            # Agent hooks（PreToolUse / PostToolUse）
```

## 委譲方針（必読）

main はオーケストレーションに徹し、調査・実装・レビューは subagent へ委譲して main のコンテキスト消費を抑える。詳細は `.claude/rules/delegation.md`（調査・設計）と `.claude/rules/delegation-impl.md`（作成・編集）を参照。パスごとの担当（調査・実装）と model 配分もそこにある。subagent の役割は `.claude/agents/<カテゴリ>/*.md` を参照。

## Rules

規約本体は `.claude/rules/*.md`（`ls` で一覧）。`.claude/rules/` の外にある次の 2 つは、レビューからも読めるよう `docs/` に置いている:

- `docs/architecture/device-bridge-contracts.md` — 端末機能の橋渡し PR の push 前自己点検（類型別のチェック表・使う部品）。`.claude/rules/` には参照だけを残す
- `docs/operations/pr-size.md` — PR の大きさの目安（目的 1 つ・設計が先・目的の外は別 issue。数字は目安で規則ではない）

## Current Skills

`skills-lock.json` で管理。導入元は Fandhe-AI/agent-cli-skills（ワークフロー系）と Fandhe-AI/agent-reference-skills（リファレンス系）。

### ローカル skill（skills-lock.json 管理外）

`expand-capability` — 対応表（`docs/device/capabilities/`）の「できそう」な端末機能を `priority` 順に選び、機能ごとに issue ツリー（(a) で機能 crate `crates/fandhe-cap-<id>/` を新設し、OS ごとの子で埋める）を起票 → implement-issue-tree で実装 → PR 仕上げ → マージ → 表の更新確認まで指定件数ぶん回す。本リポジトリ固有のため upstream へは出さない。

### ワークフロー系

`create-commit` / `create-pr` / `create-issue` / `create-issue-tree` / `create-plan` / `implement-issue` / `implement-issue-tree` / `implement-review` / `implement-review-pr` / `update-issue-tree` / `update-docs` / `update-claude` / `update-reference` / `init-claude` / `comment-code` / `contribute-skill` / `sync-skills-lock`

### リファレンス系

- Rust / フレームワーク: `rust` / `fandhe-backend` / `fandhe-frontend`
- Android: `android-architecture` / `android-background-work` / `android-build-gradle` / `android-compose-components` / `android-compose-graphics-animation` / `android-compose-ui` / `android-data` / `android-media-camera` / `android-navigation` / `android-platform-core` / `android-testing` / `android-wear`
- Apple: `apple-app-services` / `apple-appkit` / `apple-data` / `apple-distribution` / `apple-graphics` / `apple-media` / `apple-ml` / `apple-spatial` / `apple-swift` / `apple-swiftui` / `apple-uikit`
- Windows: `windows-ai` / `windows-app-sdk` / `windows-data-storage` / `windows-design` / `windows-graphics-media` / `windows-interop-modernize` / `windows-packaging-publish` / `windows-platform-integration` / `windows-testing-performance` / `windows-winui-controls` / `windows-winui-ui`
- ツール: `github-docs` / `commitlint` / `lefthook` / `editorconfig`

## Conventions

- **日本語運用**: やりとり・報告・コメントは日本語（`japanese-style.md`）
- **Conventional Commits 厳守**: コミットは create-commit スキル経由。フックの内容は `git-hooks.md`。**`--no-verify` 禁止**
- **旧 Issue 番号**: 初回コミット `chore: 初回公開` に由来するコード・文書中の `#N` は旧リポジトリ（非公開・アーカイブ）の番号で、本リポジトリの Issue を指さない
- **CI は GitHub ホスト（ubuntu-latest）が原則**: self-hosted の例外（ai-review の review ジョブ・軽量 job の `gha-light-public`）の範囲は `ci.md` が正
- **セキュリティレビュー**: PR 作成前に security-auditor（OWASP Top 10）を通す
- **ユーザー承認フロー**: implement-issue は計画承認後に実装。スコープ外 Issue の起票・既存ファイルの上書きは承認後のみ
- **spec 準拠**: 要件・タスクは `docs/spec/`（REQ-N / TASK-N.M）に紐付けて進める。spec の変更はこのリポジトリでは行わない
- **実機検証**: 実機・証明書・外部手続きが必要なタスクは「人間担当」としてユーザーへ明示的に依頼する

## hooks

`.claude/settings.json` を参照（`gh pr merge` は PreToolUse の merge-guard〔`scripts/pr/merge-guard-hook.sh`〕が条件を満たさなければ deny する。`--admin` 等は使えない）。

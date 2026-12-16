# CLAUDE.md

## Overview

fandhe-multi-platform は Rust 製のマルチプラットフォーム対応フレームワーク。iOS / Android / Android TV / iPad / watchOS / Vision Pro / macOS / Windows / Linux / Web へ共通基盤で一括デプロイし、ストア公開用ビルドまで生成することを目指す。

設計思想: (1) ネイティブ同等のパフォーマンス、(2) Rust の特性活用（メモリ安全性・型安全性）、(3) AI 開発への最適化（AI 型安全 DSL）。

仕様書は [Fandhe-AI/fandhe-multi-platform-spec](https://github.com/Fandhe-AI/fandhe-multi-platform-spec) で管理し（非公開）、`docs/spec/` にサブモジュールとして取り込んでいる（アクセス権がある場合のみ `git submodule update --init --checkout docs/spec`。ビルドには不要）。開発は `docs/spec/06-roadmap.md` のマイルストーン M1〜M6 に従う。

## Repository Structure

ソースのツリーの詳細（各 crate・`docs/`・`scripts/`・`platforms/`・`benchmarks/`・`examples/` の配下）は `docs/architecture/repo-structure-details.md` を読む。ここにはトップレベルの 1 行要約と `.claude/` を置く。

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
├── crates/                      # Rust の crate（入口 crate `fandhe`・端末機能 `fandhe-cap-*`・共通コア・OS 別の共通層・描画・ブリッジ・IME ほか）
│   ├── fandhe-core/             # 共通コア（UI DSL・状態管理・AI 型安全 DSL、forbid(unsafe_code)）
│   │   └── src/screens/         # AI が生成した画面モジュールの置き場（`ui/mod.rs` には手を入れない）
│   └── …                        # ほかの crate は docs/architecture/repo-structure-details.md
│
├── docs/                        # 文書（設計・利用者向けの導入手順・開発環境・端末機能の対応表・運用手順・IME・デザイントークン）
│   ├── spec/                    # 仕様書サブモジュール（読み取り専用・別リポ管理）
│   │                             # REQ-N / TASK-N.M・マイルストーン M1〜M6
│   └── …                        # ほかのディレクトリは docs/architecture/repo-structure-details.md
│
├── skills/
│   └── fandhe-app/              # 利用者のアプリへ配る AI スキル（SKILL.md・reference.md。reference.md は fandhe の doctest がコンパイル、#1205）。`.claude/skills/` はこのリポの開発用で別物
│
├── scripts/                     # Makefile 入口の実体と、OS 別のビルド・検証・計測・監査・PR マージガードのスクリプト
│
├── patches/                     # 依存クレートへの upstream 未取り込みパッチ（winit 0.30.13 向け IME 修正、docs/architecture/ime-known-constraints.md §3.6）
│
├── platforms/                   # OS 別のネイティブプロジェクト（Android Gradle・Apple Xcode）
│
├── benchmarks/                  # Flutter・ネイティブとの比較（表と測り方は README.md、#1971）
│
├── examples/                    # テスト配布で確かめる小さなサンプルアプリ（tap-game）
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

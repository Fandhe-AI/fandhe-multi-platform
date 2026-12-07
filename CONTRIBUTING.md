# コントリビューションの手引き

本リポジトリへ変更を送る人向けの手順です。中心は端末機能（カメラ・位置情報など、OS の機能を呼ぶもの）の追加です。

目的によって読む文書が違います。

| やりたいこと | 読む文書 |
| --- | --- |
| 自分のアプリで端末機能を使う | [`docs/guide/getting-started.md`](./docs/guide/getting-started.md) |
| 自分で作った機能を、自分の crate として配る（本リポジトリへの PR は要らない） | [`docs/architecture/capability-crate-contract.md`](./docs/architecture/capability-crate-contract.md) |
| 本リポジトリの標準機能（`crates/fandhe-cap-<id>/`）を足す・直す | 本書 |

## 1. 開発環境の準備

1. README の「[開発環境セットアップ](./README.md#開発環境セットアップ)」に従ってクローンし、`make setup` を実行する
2. lefthook を入れる（コミット時に `cargo fmt --check` と Conventional Commits の形式を検査する）。`--no-verify` で飛ばさない
3. 触る OS の道具を入れる

| OS | 準備 |
| --- | --- |
| macOS・Linux・Windows（デスクトップ）・Web | Rust だけで足りる。Web は `make setup` が `wasm32-unknown-unknown` を足す |
| Android | [`docs/environment/android-ndk-gradle-setup.md`](./docs/environment/android-ndk-gradle-setup.md)（NDK・cargo-ndk・Gradle） |
| iOS・macOS（ObjC・Swift の薄層） | [`docs/environment/apple-developer-setup.md`](./docs/environment/apple-developer-setup.md)（Xcode・署名） |

Android と Apple の道具を入れずに、共通コア・Linux・Web だけを触るなら Docker でも開発できます（README の「Docker による開発」）。

仕様書のサブモジュール（`docs/spec/`）は非公開です。取得できなくてもビルドと開発はできます。

## 2. 機能を足す前に

- 対応表の正は `docs/device/capabilities/<id>.json` です。OS ごとの `status`（`done`・`possible`・`no`・`n-a`）と、
  使う OS の API・注意が書いてあります。足したい機能と OS のセルが `possible` かを先に確かめます
- 着手する前に issue を立てるか、既存の issue にコメントしてください。同じ機能を別の人が進めていることがあります
- PR の大きさは [`docs/operations/pr-size.md`](./docs/operations/pr-size.md) の目安に合わせます。
  1 つの機能を、次の順に OS ごとの PR へ分けます
  1. 機能 crate の新設（契約・失敗の種類・デスクトップの実装・全対象 OS の骨格）
  2. iOS・Android・Web などの OS ごとの実装（1 OS 1 PR）
- 公開入口・待ち合わせ・要求の追跡・状態遷移など、既存の文書に形の無い仕組みが要るときは、
  実装より先にその契約を書く docs の PR を出します（`pr-size.md` の「設計が先」）

## 3. 機能 crate を足す

1 機能は 1 つの crate `crates/fandhe-cap-<id>/` に置きます。`<id>` は対応表の id です。
一から書かず、近い既存の crate（例: `crates/fandhe-cap-clipboard/`）の形をなぞってください。

| 置き場 | 中身 |
| --- | --- |
| `Cargo.toml` | 依存と、権限・説明文のキーなどの宣言 `[package.metadata.fandhe]` |
| `src/lib.rs` | crate の説明・`mod` の並び・公開する型と入口 |
| `src/contract.rs`・`src/error.rs` | 契約（trait・型）と失敗の種類（実装の無い OS が返す `Unsupported` を含む） |
| `src/driver.rs` | 入口 `platform_<stem>()`（`<stem>` は id の `-` を `_` にした名前）と、OS ごとの振り分け |
| `src/<os>.rs` | OS ごとの実装 |
| `ios/`・`macos/`・`build.rs`・`android/java/` | ObjC・Swift・Java の薄層 |

crate の外では、入口 crate `fandhe` の feature と再公開、カタログ（`crates/fandhe-gallery`）への画面の登録などを足します。

守ること・触る箇所の一覧は次の文書が正です。

- [`docs/architecture/capability-crate-contract.md`](./docs/architecture/capability-crate-contract.md): crate の構成・公開 API・宣言・アプリへの組み込み
- [`docs/architecture/capability-declaration.md`](./docs/architecture/capability-declaration.md): 宣言の欄
- [`docs/architecture/device-bridge-contracts.md`](./docs/architecture/device-bridge-contracts.md):
  OS との橋渡しで指摘が出やすい点。push の前に読む
- [`.agents/skills/expand-capability/SKILL.md`](./.agents/skills/expand-capability/SKILL.md) の「機能 crate の足し方」節:
  crate の外で触る箇所の一覧。AI エージェント向けの手順書ですが、人が足すときも同じ箇所を触ります

コードの決まりは次のとおりです。

- `#![forbid(unsafe_code)]` を付ける。FFI で `unsafe` が要る OS だけ緩め、各ブロックに `// SAFETY:` で根拠を書く
  （[`.claude/rules/coding-rust.md`](./.claude/rules/coding-rust.md)）
- 嘘の成功を返さない。実装の無い OS・権限が無いとき・取り消されたときは、それぞれの失敗を返す
- 公開 API・モジュールには日本語のドキュメンテーションコメントを付ける
- 対応表の JSON は、実装した OS のセルだけを `done` にし、`impl` に実装の場所を書く

## 4. 検証

push の前に次を通します。CI に載っていない検査もあります。

| 確認 | コマンド |
| --- | --- |
| 整形と clippy（警告をエラー扱い） | `make lint` |
| テスト | `make test` |
| 宣言（id の一意・crate 名と id の一致） | `cargo run -p cargo-fandhe -- check` |
| 一覧の同期・公開入口の欠け | `node scripts/device/migrate-capability.mjs sync --check` |
| `fandhe` の feature・再公開・登録の足し忘れ | `cargo test -p fandhe --test features` |
| 各 OS の設定の生成 | `bash scripts/build/gen-gallery.sh` |
| 対応表 | `node scripts/device/build-capabilities.mjs --check` |
| unsafe | `bash scripts/audit/unsafe-audit.sh` |
| 触った OS のビルド | `make android`・`make wasm`・`scripts/ios/check-lib.sh`・`make verify-targets` など |

動かして確かめるときは、カタログで足した画面を名前で選んで開きます
（デスクトップは `FANDHE_PROXY_APP=<画面名> cargo run -p fandhe-gallery`。画面名は
`crates/fandhe-gallery/src/screens/registry.rs` に登録した名前）。失敗の経路（権限の拒否・取り消し・非対応の OS）も確かめてください。

## 5. PR の出し方

- ブランチ名は `<type>/<issue 番号>-<要旨>`（例: `feat/1234-clipboard-image-android`）
- コミットと PR のタイトルは [Conventional Commits](./.claude/rules/conventional-commits.md) の形式です。type は英語、説明は日本語で書けます。
  scope にはクレート名から `fandhe-` を除いた部分を書きます（例: `feat(cap-clipboard): Android で画像を貼り付けられるようにする`）
- 利用者のコード・設定・ビルド・動作に効く変更は、同じ PR で [`CHANGELOG.md`](./CHANGELOG.md) に書きます。
  破壊的変更の扱いは [`docs/architecture/versioning-policy.md`](./docs/architecture/versioning-policy.md) のとおりです
- PR の本文に、変更の目的・確かめたこと（上の検証の結果）・関係する issue（`Closes #<番号>`）を書きます
- 必須の検査（CI と自動レビュー）がすべて通り、レビューのスレッドが解決したらマージできます。
  自動レビューの観点は [`AGENTS.md`](./AGENTS.md) にあります。指摘のうち PR の目的の外のものは、別の issue にします
- `.github/`・`Makefile`・`Dockerfile` などの CI・ビルド基盤を触る PR も、同じ条件でマージできます
  （2026-12-08 のオーナー判断で、メンテナの承認必須を外しました）
- 公開リポジトリのため、Issue・PR・コミット・コードに人名・端末の識別子・社内の URL・秘密情報を書きません
  （[`.claude/rules/public-repo.md`](./.claude/rules/public-repo.md)）

## 6. 実機での確認が要る場合

iOS・Android・Windows の実機や実ブラウザでしか確かめられない動作があります。
**実機での確認は PR の完了条件に含めません。** CI とシミュレータ・エミュレータ・デスクトップで確かめられる範囲で PR を出せます。

- 対応表の該当セルは `done` にし、`detail` を「できている（iOS 実機確認待ち）」など（Web は「できている（実ブラウザ確認待ち）」）にします。
  `verified` は付けません
- PR の本文に、実機で確かめていないことと、確かめるときの手順（何を押して何が出れば正しいか）を書きます。
  メンテナが PR に `device-check-pending` を付け、確認用の issue でまとめて追います
- 手元の実機で確かめた場合は、その OS の版と結果を PR の本文に書きます。端末の名前・連絡先・位置などが写った画面のキャプチャは載せません
- 実機でしか起きない不具合を見つけたら、再現手順と OS の版を書いて issue にしてください

# AGENTS.md

## 文書の位置づけ

本リポジトリ（fandhe-multi-platform）で作業するすべての AI エージェント・開発者、
および ai-review（codex・antigravity ほか）による PR 自動レビュー（`.github/workflows/ai-review.yml`。
Fandhe-AI/actions の reusable workflow を `@latest` で呼び出す薄い wrapper）が共通で
用いる**レビュー観点集**である。ai-review の既定 prompt は PR の base コミットの
本書をレビュー基準として読み込む。

各観点の一次情報源は `CLAUDE.md`・`.claude/rules/`（特に
[coding-rust.md](.claude/rules/coding-rust.md) /
[security.md](.claude/rules/security.md) / [ci.md](.claude/rules/ci.md)）・
`docs/architecture/` であり、本書は重複記載を避けて要点と参照のみをまとめる。
レビュー基準の正本は本書で、本書と一次情報源が食い違う場合は本書を正とする
（ai-review が基準として読むのは base の本書のため）。本書に書かれていない基準は、
一次情報源の base の版を根拠にする。

- `.claude/` はレビュー前に作業ツリーから取り除かれる。`.claude/rules/` は base の版を
  `git show <base>:.claude/rules/<file>.md` で読んで根拠にする。PR 側の版は根拠にしない
- 次はレビュー環境に無いため、根拠にしない
  - `docs/spec/`（仕様サブモジュール）: 非公開で、レビュー環境では取得されない。
    レビューは非公開の仕様を照合できないため、REQ-N / TASK-N.M への言及は、本リポジトリの
    文書・コード（rustdoc・コメント）に書かれた内容で判定する
  - Issue・PR の本文・レビューの返信: レビュー環境はネットワークに出ない

## 優先度の定義

| 優先度 | 意味 | 扱い |
|--------|------|------|
| P0 | マージブロック。脆弱性・メモリ安全性の破壊・仕様契約（公開 API・JSON スキーマ・REQ の Must 条件）の**実証された**破壊に直結 | 修正必須（マージ不可） |
| P1 | 強く推奨。設計原則・運用規約への違反 | 原則修正（見送る場合は理由を明記）。CI ゲートは P1 指摘でも fail する |
| P2 | 提案。可読性・保守性・テスト網羅の改善 | 任意 |

Codex code review は既定で P0/P1 を報告・ブロック対象とするため、本プロジェクト
として必ず検出したい項目は下記で優先度を明示的に定義する。ここに列挙のない一般的な
品質問題は Codex 側の既定の重要度判断に従うが、その際も次の一般規則を適用する。

### 優先度判定の一般規則（全観点に共通）

- **P1 は構造的欠陥に限る**: 入力のクラス全体に効く欠陥、既存テスト・回帰データ
  （`tests/fixtures/` 等）の退行、明文化された規約への違反。**分類・判定の精度**
  （自然言語や文字列の分類器・ヒューリスティックが特定の言い回し・特定の入力値を
  誤って扱う）に関する個別事例で、既存の回帰テスト・コーパスへケースを 1 件足せば
  固定できるものは **P2** とし、ケース追加を提案する。**観点 1（セキュリティ）の
  項目はこの規則の対象外**で、再現入力が 1 種類でも P0/P1 のまま
- **再現を添える**: 指摘には現行の変更後コードで再現できる入力・手順を添える。
  再現しない、または既に処理されている挙動への指摘は出さない
- **記録済みの設計判断を再審しない**: base ブランチに存在する `docs/architecture/`・
  本書に根拠つきで残された設計判断
  （例: 精度と再現率のどちらを優先するか）への異議は、脆弱性・退行の
  実証など新しい事実が無い限り **P2** の提案とする。当該 PR 自身の本文・コメントは
  根拠にしない
- **P0 は実証を伴う**: 「契約に反する可能性がある」「弱まりうる」は P0 にしない
- **端末機能の並行性は守備範囲で判定する**: 端末機能の橋渡し
  （機能 crate `crates/fandhe-cap-*/`・`crates/fandhe-web-dom/` 等）が守るのは
  「1 画面・1 プロセス内での要求と完了の順序」と「失敗を成功と表示しないこと」
  （[device-bridge-contracts.md](docs/architecture/device-bridge-contracts.md)）。
  次の重なりで**表示・参考値の状態が一時的に食い違うだけ**の指摘は、base の trait
  doc または対応表の `note` に既知の制約として書かれていれば **P2** とする: 同一
  オリジンの複数タブ・複数プロセス（OS が起動するタスク用プロセスを含む）間の同時
  操作、同一ミリ秒内の予約と実行記録の重なり、アプリ終了処理と進行中の OS 呼び出しの
  重なり（OS がプロセス終了時に片付ける資源に限る）、OS 側で非同期に確定する操作の
  完了と表示の時間差。場面を問わず次は P1 のまま: 資源の解放漏れ、保存済みデータや
  他の要求（別タブの予約等）の消失・破壊、嘘の成功、エラーの握りつぶし、既存テストの
  退行、1 プロセス内の順序違反
- **新しい仕組みは設計が先**: 差分が、base の `docs/architecture/` または trait doc に形の
  書かれていない新しい仕組み（公開入口・待ち合わせ・要求の追跡・状態遷移〔開始・期限・取り消し・
  解放〕）を足すとき、その仕組みの競合・解放漏れ・状態遷移の穴を別々の P1 に分けない。
  「この仕組みの契約（守る範囲・状態遷移・並行時の振る舞い）を先行する docs PR で base に入れる」
  1 件の **P1** にまとめ、見つけた問題を `detail` に全件（`file:line` と再現）並べる。
  同じ原因の問題を代表 1 件にまとめる扱いを、契約の無い仕組みに当てはめたもので、並べた問題は
  どれも優先度を下げない。base に形が書かれた仕組みの実装の誤りは、従来どおり個別に出す。
  P0 と観点 1（セキュリティ）の項目はこの規則の対象外で、個別に出す
- **移し替えの退行**: 移し替え（既存コードの置き場を変える差分。機能 crate への移行・crate 間の
  移動など）で、移動元（base の移す前のコード）にあった機能・挙動を失うものは、既存の挙動の退行として
  **P1**。移動元のコードにある欠陥をそのまま移したものの重さは、この規則では決めない（起点に
  「base から有る」と書く）（根拠: [review-criteria.md](docs/architecture/review-criteria.md) 2.1 節）
- **指摘の起点を書く**: 各指摘の `detail` の先頭に、次のどれか 1 つを書く。
  「差分が作った」（この PR の変更で生じた欠陥）／「差分が広げた」（移動元に無かった機能を
  この PR が新しく足した部分の欠陥）／「base から有る」（移動元・base にも同じ欠けがある）。
  起点は開発者が「この PR で直す・別の PR に分ける」を決める材料で、優先度は変えない

## 観点 1: セキュリティ

本フレームワークは「AI 時代のセキュリティリスク低減」を中核価値とし、セキュリティ
は機能要件と同格以上に扱う（[security.md](.claude/rules/security.md)）。

- **秘密情報の混入**: API キー・トークン・署名鍵（keystore・証明書・provisioning
  profile）・パスワード・`.env` 系ファイルのコード・設定・CI・スクリプト・テスト
  フィクスチャへの混入。ストア提出パイプライン（`scripts/build/build-and-sign.sh`
  等）の署名情報は GitHub Secrets・ローカル環境変数経由のみとし、ログへ出力しない: **P0**
- **`forbid(unsafe_code)` の破壊**: 共通コアのクレート（`crates/fandhe-core` 等）
  への `unsafe` 導入・`#![forbid(unsafe_code)]` の除去。`unsafe` は FFI 境界
  （`fandhe-swiftui-bridge`・`fandhe-web-dom`・`fandhe-winit-ime` 等のプラット
  フォーム統合レイヤ）に限定し、`// SAFETY:` コメントで安全性根拠を明記のうえ安全な
  公開 API でラップする（[coding-rust.md](.claude/rules/coding-rust.md)）: **P0**
  （境界内でも `// SAFETY:` 欠落は **P1**）
- **シェルスクリプトのインジェクション・広域削除**: `scripts/` 配下（android /
  apple / ios / web / metrics / build）での未クォート変数展開による word splitting・
  外部入力のコマンド直接展開・glob や `rm -rf` による意図しない広域削除: **P0**
- **ツール導入のチェックサム検証の欠落・弱体化**: 外部ツール・SDK 導入
  （`scripts/android/versions.env` の SSOT 管理等）における「バージョン固定 +
  チェックサム検証」パターンからの逸脱、検証をスキップする経路の追加: **P1**
- **GitHub Actions の SHA 固定解除**: 第三者・公式 action の `uses:` の `@main`・`@vN` 等ミュータブル参照
  への変更、無検証の SHA バンプ: **P1**。自組織の `Fandhe-AI/actions` の `@latest` 参照は対象外
  （下の「Fandhe-AI/actions の参照方式」）
- **self-hosted runner（ai-review の review ジョブ。codex・antigravity と local LLM）の fork 経路**:
  fork からの pull_request で review 用 self-hosted runner 上に untrusted コードが到達するトリガー・
  permissions 設計。fork PR は呼び出し先の preflight・wrapper の `if`・GitHub の
  承認ポリシーで止める（[ci.md](.claude/rules/ci.md) の fork 対策方針）: **P0**
- **fail-closed 分岐の fail-open 化**: CI 検証・検証スクリプト・環境チェック・
  権限/署名/承認の分岐など、**エラー時に停止する設計の既存分岐**の弱体化・エラー
  握りつぶし: **P0**。判定の精度と再現率のトレードオフを設計文書で決めた分類器
  （「止めたときは必ず正しい」精度優先で、拾いこぼしは後段の処理・人間承認に委ねる
  設計）の「通す側」の挙動はこの項目の対象外で、記録済みの設計判断として扱う
- **PR での重いジョブの省略の例外**（上の「fail-closed 分岐の fail-open 化」「GitHub Actions の SHA 固定解除」
  の対象外。2026-11-28・オーナー判断・組織の CI 方針 Fandhe-AI/actions#227）: `ci.yml` の `changes` ジョブは、
  PR の merge commit が `HEAD^1` との差分で次の許可リストだけのとき `heavy=false` を返し、`clippy`（下の条件）・`test`・`android-env`・
  `android-build`・`android-build` の ABI 別の 3 ジョブ（`android-so-arm64-v8a`・`android-so-armeabi-v7a`・
  `android-so-x86_64`。下の「Android の ABI 別の並列ビルド」）・`clippy-apple` をジョブ単位で skipped にする
  （ジョブ単位の skipped は必須チェックを満たし、`ci-complete` は `heavy=false` のときの skipped と、下の pull_request の `clippy-apple` の skipped だけを許容する）。許可リストは `.claude/`・`.agents/`・
  `docs/{architecture,decisions,environment,operations,ime,verification}/`・`skills-lock.json`・`README.md`・
  `CLAUDE.md`・`AGENTS.md`。ただし `.claude/hooks/`・`.claude/settings*.json` は常に全体を検査する。
  この許可リストを広げる・常に全体を検査するパスを狭める・次の条件を外す変更はこの例外に当たらず **P1**。
  - `clippy-apple`（macOS runner）は `heavy` に依らず pull_request では走らせず、main への push だけで実行する
    （2026-12-08・利用者の決定。PR の CI は ubuntu だけにする）。`ci-complete` は pull_request の `clippy-apple` の
    skipped を許容し、main への push では不合格にする。この扱いは上の P0 の対象外
  - 省くのは PR だけ。main への push では `heavy=true` で全ジョブを実行する。main の失敗は revert を含めて
    直ちに是正する（`main-red-notify.yml` が Issue で知らせる）
  - 差分を判定できないとき（merge commit でない・差分が空・`git diff` の失敗・`grep` の異常終了）は
    `heavy=true`。`changes` ジョブ自体の失敗は `ci-complete` が不合格にする
  - CI 定義・検証スクリプト（`.github/`・`scripts/`・`Makefile`）・ロックファイル
    （`Cargo.lock`・`pubspec.lock` 等）・ツールチェーン（`rust-toolchain.toml`・`scripts/android/versions.env`）・
    チェックサム定義は許可リストに含めない。`docs/tokens/`（`cargo test` が読む）・`docs/ai/SCHEMA.md`
    （`include_str!` で取り込む）・`docs/device/`（`capabilities` ジョブが読む）・`docs/spec/`（サブモジュール）も含めない
  - `skills-lock.json` は Agent Skill の lock であり、ビルド・テストの依存の lock ではない。省くジョブは
    `.claude/`・`.agents/`・`skills-lock.json` を読まない（2026-11-28 に確認。`clippy` は 2026-12-10 に確認）。読むようにするときは、同じ PR で
    許可リストから外す
  - `clippy`（`cargo clippy`。wasm32・windows-gnu の clippy と Rust の最低版の検査を含む）は `heavy=false` の PR で省く
    （2026-12-09・利用者の決定。ホストランナーの同時実行枠を空けるため）。許可リストのファイルは clippy の入力にならない
    （`#[doc = include_str!]` で取り込む `docs/ai/SCHEMA.md`・`skills/fandhe-app/reference.md` は許可リストの外）。
    `ci-complete` は `heavy=false` のときの `clippy` の skipped だけを許容し、この扱いは上の P0 の対象外。
    許可リストに `.agents/`・`skills-lock.json` があるため、スキルの自動更新 PR でも `clippy` が省かれる
    （2026-12-10・利用者が受容）
  - ruleset の strict は無効なので、省いた PR の後で base に入った変更との組み合わせは PR では検査されない。
    main への push の全体実行で拾う前提
  - `fmt`・`capabilities`・`ci-complete`、`ai-review`、チェックサム検証・署名・権限の判定、シンボル検査、
    SHA 固定検査、シークレット・fork 経路に関する検査は PR でも省かない。省くジョブの検査内容は変えない
  - 検査を別のジョブへ置き換えるときは、置き換え前の job 名と検査項目の一覧を PR に示す
- **`ios-py`（`scripts/ios の Python の試験`）の絞り込み**: `changes` の `ios_py` が PR の差分に `scripts/ios/` か
  `.github/workflows/ci.yml` を含むときだけ `true` で、`false` の PR では skipped にし、`ci-complete` はそのときだけ skipped を
  許容する。試験の入力は `scripts/ios/` と python3 の標準ライブラリだけのため。main への push・差分を判定できないとき・
  `grep` の異常終了では `true`。この条件を外す・狭める変更は **P1**
- **公開リポジトリへの記載**: 本リポジトリは公開で、差分もレビューの指摘も外から読める。
  人名・GitHub ユーザー名・会議名・社内 URL・CI runner の実名やホスト名・端末の識別子
  （UDID・シリアル番号・端末の個体名）・非公開リポジトリ（spec 等）の本文の引用や要約を、
  コード・文書・コミットへ書く変更: **P1**（秘密値は上の P0）。GitHub の設定が
  機能として求めるアカウント・チーム名は除く。第三者のライセンスが掲載を義務づける著作権表示・許諾文に
  含まれる著作権者の名前も、次をすべて満たすものに限り除く（根拠:
  [third-party-license-notices.md](docs/architecture/third-party-license-notices.md) 2 節）: 第三者の著作物を実際に
  同梱・翻訳・改変していて、そのライセンスが表示を条件にしている／上流の表示をそのまま写したもので説明を
  足していない／表示専用のファイル（`LICENSE`・`NOTICE`・`third-party-notices.md` など）か、対象ファイルの先頭の
  ライセンス表示に置いている。指摘には見つけた値を引用せず、位置と種類だけを書く
- **依存クレートの無断追加**: ユーザー承認・監査（cargo audit / deny）の考慮なしの
  依存追加、既存依存方針（pure Rust 優先等、ルート `Cargo.toml` のコメント参照）
  からの無説明な逸脱: **P1**

## 観点 2: アーキテクチャ整合（設計・実装の適切さ）

- **クレート責務境界の侵犯**: 共通コア（`fandhe-core`。プラットフォーム非依存）→
  プラットフォーム統合レイヤ（`fandhe-swiftui-bridge` / `fandhe-web-dom` /
  `fandhe-winit-ime` / `fandhe-render-egui` / 機能 crate `fandhe-cap-*`）→ 配布プロジェクト（`platforms/`）の
  層構造に反する依存方向・責務の混入（例: fandhe-core への OS 固有 API・FFI の
  持ち込み）: **P1**
- **`docs/spec/` 準拠**: 仕様（ビヘイビア定義 `04-behavior/`・タスク分解
  `05-tasks.md`・ロードマップ `06-roadmap.md`）と不整合な実装、`docs/spec/`
  サブモジュール自体への直接編集（読み取り専用・別リポ管理）: **P1**。仕様の本文は
  レビュー環境に無いため、整合は本リポジトリの文書・コードに書かれた要件
  （REQ-N / TASK-N.M への言及を含む）で判定し、仕様の本文を指摘に引用・要約しない。
  仕様から来た決定は、`docs/architecture/` に公開できる形で書いたものを基準にする
  （根拠: [review-criteria.md](docs/architecture/review-criteria.md) 2.2 節）
- **SSOT（単一情報源）の破壊**: `scripts/android/versions.env`・
  `scripts/metrics/code-classification.env`・XcodeGen `project.yml` 等、「正」を
  宣言済みの情報の二重管理・ハードコード複製によるドリフト: **P1**
- **計測フィクスチャと配布物の混同**: 計測専用フィクスチャ（`benchmarks/`・
  `scripts/metrics/android-memory/` 等）とストア提出パイプライン（`platforms/`）の
  相互依存・責務混入: **P1**
- **性能ゲートの無視**: コールドスタート・アイドルメモリ・フレームレート・
  バイナリサイズ等の計測基盤（TASK-5.x）を迂回・弱体化する変更、計測条件の無断
  変更による比較可能性の破壊: **P1**

## 観点 3: 再利用・アセット化の適切さ

- **共通コードとプラットフォーム別コードの比率悪化**: 共通化できる処理の
  プラットフォーム別実装への安易な複製（共通/固有比率は
  `scripts/metrics/measure-code-ratio.sh` で計測・追跡している）: **P1**
- **スクリプトの汎用パターン逸脱**: `scripts/` 配下の冪等実行（`--verify-only`
  等）・SSOT 参照・macOS/Linux ガード等の確立済みパターンに従わない新規
  スクリプト: **P2**
- **CI 機構の共通化適性**: 他リポジトリへ転用可能な CI 機構（reusable workflow・
  composite action 化できる汎用処理）を本リポジトリ固有実装として増殖させて
  いないか。Fandhe-AI/actions への切り出し適性がある場合は Issue 化を提案
  （[out-of-scope-tracking.md](.claude/rules/out-of-scope-tracking.md)）: **P2**
- **公開 API 設計・rustdoc**: クレート公開 API の一貫性（Rust API Guidelines 準拠の
  命名・`Result` ベースのエラーハンドリング・日本語 rustdoc 付与）。公開 API の
  rustdoc 欠落は **P2**（メモリ安全性・FFI 契約の記載欠落は **P1**）
- **ドキュメント整備**: 設計判断（採用・不採用の根拠）を `docs/architecture/`・
  `docs/environment/` へ記録せず PR 本文のみに残す変更、
  CLAUDE.md・関連ドキュメントの追随漏れ: **P2**
- **PR の分け方**: 独立に分けられる目的（別の機能・別の組・設計と実装）を 1 PR にまとめた大きな差分には、
  分け方を **P2** で提案する（目安は [pr-size.md](docs/operations/pr-size.md)）。行数・ファイル数は目安で、
  超えたこと自体を P1 にしない

## リポジトリ固有の観点

- **初回コミット由来の `#N`**: 初回コミット `chore: 初回公開` に由来する `#N` は旧リポ
  （非公開・アーカイブ）の Issue 番号で、新リポの Issue を指さない。番号を根拠に新リポの
  Issue を参照・引用しない。
- **CI 規約（[ci.md](.claude/rules/ci.md)）**: GitHub ホスト（`ubuntu-latest`）が原則。
  self-hosted は ai-review の reusable workflow の review ジョブ（codex・antigravity と local LLM）のみ
  （review ジョブの例外とは別枠で、軽量の job〔条件は Fandhe-AI/actions の `docs/runner-policy.md` §3〕の
  単独のラベル `runs-on: gha-light-public` は可。承認済み 2026-12-10。`self-hosted` などほかのセルフホストのラベルは禁止のまま）
  （それ以外のジョブを self-hosted に戻す変更は
  **P1**）。`ci-complete` 集約ジョブ
  への `needs:` 追随漏れ（ジョブ追加時）。グローバル状態を汚す処理の workflow への
  持ち込み: **P1**
- **Android の ABI 別の並列ビルド**（2026-11-30・オーナー判断。[ci.md](.claude/rules/ci.md) の runner 方針）:
  `ci.yml` は release の `fandhe-gallery` の `.so` を ABI ごとの 3 ジョブ（`android クロスビルド (arm64-v8a)`・
  `(armeabi-v7a)`・`(x86_64)`。matrix を使わない）で並列にビルドし、`android クロスビルド` が 3 ジョブの成果物を
  集めて `.aab` を組み立てる。PR でも 3 ABI の release ビルドとシンボル検査を保つ。次の変更は **P1**:
  - ABI 別のジョブで、その ABI の `.so` の固定シンボルの検査・`fandhe-core` の rlib の検査・main への push での
    `target/android-verify` の作り直しの検証を外す
  - `android クロスビルド` で、ABI 別のジョブの出力（成果物のダイジェスト）と受け取った成果物の照合、受け取った
    3 ABI の `.so` の固定シンボルの再検査、3 ABI ちょうどの jniLibs と `.aab` の 3 ABI 収載の検証を外す
  - PR で ABI を絞る（3 ABI より少ない ABI だけをビルド・検査する）
- **テストの `#[ignore]` によるごまかし禁止**: 失敗テストへの `#[ignore]` 追加・
  テストフィルタでの恒久除外による問題の隠蔽: **P1**
- **Conventional Commits（日本語）**: コミット・PR タイトルは
  `<type>(<scope>): <日本語の要約>` 形式
  （[conventional-commits.md](.claude/rules/conventional-commits.md)。scope は
  クレート・領域名）。1 コミット 1 論理変更: **P2**
  （`--no-verify` によるフックバイパスの痕跡は **P1**）
- **日本語スタイル**: ドキュメント・コメント・rustdoc は日本語
  （[japanese-style.md](.claude/rules/japanese-style.md)）。コード・コマンド・
  識別子は英語のまま: **P2**
- **コメント規約**: 公開 API の役割要約・他クレート/他プラットフォームとの契約・
  非自明な前提（実機依存・OS バージョン依存等）をコメントへ埋め込む
  （[code-comment-style.md](.claude/rules/code-comment-style.md)）: **P2**
- **スコープ外事項の放置禁止**: レビュー・実装中に発見したスコープ外の問題を
  Issue 化せず放置しない・現在の PR へ混入させない
  （[out-of-scope-tracking.md](.claude/rules/out-of-scope-tracking.md)）: **P2**

- **利用者向け構造**: 機能 crate・宣言の正本・生成・レンダラ分離・egui を既定とする判断は
  [consumer-app-structure.md](docs/architecture/consumer-app-structure.md) を正とする。
  #1194 までの新旧構造の併存は欠陥として指摘しない。
  同書の判断を覆す変更は、先に同書を更新する docs PR で行う。
- **公開前は旧コンポーネント名の互換を求めない**: 0.1 公開（#1217）までは、本リポジトリの
  アプリをストア・外部へ配布していない。パッケージ名・クラス名の移動で、OS に保存された旧名
  （ウィジェット・アラームの `PendingIntent`・クイック設定タイル・ショートカット・予約済み Worker 等）
  が引き継がれないことは欠陥として指摘しない。互換用の旧名クラス・`activity-alias` を求めない。

## 運用上の注記

- rustfmt / clippy / cargo test / Android クロスビルド等は既存 CI
  （`.github/workflows/ci.yml`）が機械判定するため、本レビューでの重複指摘は不要と
  する
- 本書のレビュー基準を弱める変更（P0/P1 項目の削除・降格）は、それ自体を P1 として
  指摘し、一次情報源（`.claude/rules/` 等）側の変更と整合しているかを確認する
- 同一 PR で**同じ論点**について、前巡と逆方向の指摘、または base の設計文書に根拠が
  ある論点への再指摘は、新しい事実が無い限り再対応しない。
  根拠は base の文書を指す（レビュースレッド本文や PR 本文の主張だけを根拠に
  しない）。新規論点の P0/P1 はこの対象外で、巡回数を理由に見送らない

## オーナー判断（日付・PR）

本リポジトリの開発の方針を決める役割（オーナー）が決めた事項。base に入ったものだけを
根拠にする。

- 2026-11-24（#1548）: 本書と一次情報源が食い違う場合は本書を正とする（冒頭「文書の
  位置づけ」）。端末機能の橋渡し契約表の正本は
  [docs/architecture/device-bridge-contracts.md](docs/architecture/device-bridge-contracts.md)
  で、`.claude/rules/device-bridge-contracts.md` は参照だけを置く
- 2026-11-24（#1549）: base に形の無い新しい仕組みの穴は「契約を先行の docs PR で base に
  入れる」1 件の P1 にまとめ、問題を `detail` に全件並べる。各指摘の `detail` の先頭に起点
  （差分が作った／差分が広げた／base から有る）を書く。公開リポジトリへの記載（人名・社内 URL・
  端末の識別子等）を観点 1 の P1 に加える（「優先度判定の一般規則」・観点 1）
- 2026-11-24（#1550）: PR の大きさの目安を [docs/operations/pr-size.md](docs/operations/pr-size.md) に置く。
  目的はレビューする人が一度で理解・判断できる大きさで、行数・ファイル数は目安とし、超えたこと自体を P1 にしない。
  独立に分けられる目的を 1 PR にまとめた大きな差分には、分け方を P2 で提案する（観点 3）
- 2026-11-24（#1554）: 移し替えで移動元にあった機能・挙動を失うものは退行として P1。仕様との整合は重さを変えず、
  公開の文書・コードに書かれた要件で判定し、仕様由来の決定は `docs/architecture/` に書いたものを基準にする
  （根拠: [review-criteria.md](docs/architecture/review-criteria.md)。「優先度判定の一般規則」・観点 2）。
  害の無い規約違反の P2 化と、移し替えで移動元にも無かった機能の欠けを範囲の外にすることは見送り、今の重さのまま
- 2026-12-22（#2196）: 第三者のライセンスが掲載を義務づける著作権表示・許諾文に含まれる著作権者の名前を、
  「公開リポジトリへの記載」の人名から除く（根拠:
  [third-party-license-notices.md](docs/architecture/third-party-license-notices.md)。観点 1）。
  重さと、社内の関係者の名前・人名以外の項目は変えない

## Fandhe-AI/actions の参照方式（`@latest`）

`Fandhe-AI/actions`（組織内の上流リポジトリ）への `uses:` 参照は、reusable workflow・composite action とも
例外なく可変タグ `@latest` にする（組織方針。当初は commit SHA 固定だったが、2026-12-11 のオーナー判断で
SHA 固定の例外を撤回した）。上流の更新は `latest` タグの付け替えで自動的に反映される。`@latest` 参照を
SHA 固定の解除として指摘しない。`@latest` 参照先の入力契約が変わったのに、各 workflow の検証記録・
`with` / `secrets` を更新していない変更は指摘する。第三者・公式 action は従来どおり commit SHA 固定。

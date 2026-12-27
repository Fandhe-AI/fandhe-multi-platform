---
paths:
  - ".github/workflows/**"
  - ".github/actions/**"
---

# CI 規約

## ランナー（必須）

- GitHub Actions のジョブは GitHub ホストランナー（`ubuntu-latest`）で実行する。public リポジトリでは標準ランナーが無料で、fork PR のコードを社内の runner で動かさないため（組織のランナー方針: Fandhe-AI/actions の `docs/runner-policy.md`）。reviewer / linter が `runs-on` を検査する
- 例外 1: `ci.yml` の `cargo clippy (apple)` ジョブは `macos-latest`。public リポジトリの GitHub ホスト runner のため費用がかからず、Apple 限定コード（`build.rs` が ObjC・Swift をビルドし `xcrun` を要する）の SAFETY lint に macOS が要る。**PR では走らせず、main への push だけで実行する**（2026-12-08 の利用者の決定。PR の CI は ubuntu だけにし、macOS の枠待ちで PR を止めない。Apple 限定コードの lint が PR で検査ゼロになるのは受容済み）。main の失敗は `main-red-notify.yml` が Issue で知らせる。PR では skipped の check-run が残るため、必須チェックからは外さない（下の「必須チェックと集約ジョブ」）
- 例外 2（ユーザー承認済み。codex は 2026-08-07、antigravity は 2026-12-05、local LLM は 2026-12-06）: `ai-review.yml` が呼ぶ `ai-review-multi.yml` の review ジョブ（provider: codex・antigravity・local LLM）のみ。provider ごとの self-hosted 専用ランナー（非 root・sudo なし・docker.sock なし・PAT なし・1 ランナー 1 provider。ラベルは provider 名、local LLM は `llm`）で、呼び出し先の既定で割り当たる。適用条件・例外が及ばない範囲は Fandhe-AI/actions の `ai-review/docs/runner-exception.md` に従い、ここへ書き写さない。例外は review ジョブに閉じる（`preflight`・`post_feedback`・集約の `ai-review-gate` は public リポジトリでは呼び出し先が `ubuntu-latest` に載せる）。wrapper に `runs-on` を書かない。fork PR は呼び出し先の preflight・wrapper の `if`・GitHub の fork PR 承認ポリシー（`all_external_contributors`）で止める。review ジョブの例外としては、これ以外に self-hosted を足さない（軽量の job の `gha-light-public` は次の例外 3 の別枠）
- 例外 3（承認済み 2026-12-10。例外 2 の review ジョブとは別枠）: 軽量の job（`ci.yml` の `changes`・`ci-complete`、`main-red-notify.yml` の `notify`。条件は Fandhe-AI/actions の `docs/runner-policy.md` §3 に従い、ここへ書き写さない。要点: ビルド・テスト・Docker・sudo・apt を使わず、`GITHUB_TOKEN` 以外の secrets を受け取らず、影響の大きい書き込みをしない）の `runs-on` は、単独のラベル `runs-on: gha-light-public` と書いて、資格情報を持たない軽量のセルフホストランナーの public 用（light-public）へ載せてよい。`self-hosted` などほかのセルフホストのラベル・配列（`[self-hosted, gha-light-public]`）は従来どおり禁止。`ai-review.yml` の wrapper には及ばず、wrapper に `runs-on` を書かない。fork PR のコードがこのランナーへ届かないことの前提は、本リポジトリの PR の作成を `collaborators_only`（協力者だけ）にしていること（2026-12-09 適用済み。外す・変えるときは本例外を見直す）

## 運用

- workflow の作成・変更は build-pipeline-builder へ委譲する（delegation-impl.md 参照）
- シークレット・認証情報の取り扱いは security.md に従う（ログ出力禁止・GitHub Secrets 経由のみ）。fork からの pull_request には Secrets が渡らない前提で、Secrets を要するジョブは fork で skip する
- トリガー・permissions は最小権限で設計する（`pull_request_target` で PR 側のコードを実行しない）
- GitHub ホストランナーは毎回まっさらな VM で、ツールチェーン・キャッシュはジョブ間で共有されない。必要なものはジョブ内で導入するか「キャッシュ方針」に従って復元する

## runner 方針

- 本リポジトリは **public**。`ci.yml`・`update-external.yml`・`main-red-notify.yml`・`ai-review.yml` の preflight / post_feedback / ai-review-gate は `ubuntu-latest`（`ci.yml`・`main-red-notify.yml` の軽量の job は上記の例外 3 で `gha-light-public` 可）、ai-review の review ジョブ（codex・antigravity・local LLM）のみ self-hosted（上記の例外 2）
- Windows・macOS の実機が要る確認は CI に置かず、手元で行う
- Windows 専用コードの型検査は `cargo clippy` ジョブの windows-gnu クロス clippy（`--workspace --all-targets`、mingw 導入込み）で行う。実機と MSVC の確認は手元
- Android 限定コードの clippy は `android クロスビルド` ジョブの `cargo ndk clippy` で行う
- Apple 限定コード（macOS ホスト・`aarch64-apple-ios` の既定 feature と `--all-features`。どちらもテストを含む `--all-targets`）の clippy は `cargo clippy (apple)` ジョブ（macOS runner。main への push だけ）で行う
- Android の Java は `android クロスビルド` の `bundleRelease`（`compileReleaseJavaWithJavac` を含む）で検査する
- Android の debug クロスビルド（`scripts/android/build-android.sh`、3 ABI）は `android NDK/Gradle 導入` ジョブで、導入の検証の後に行う（release の `.aab` 生成・検証はこの成果物を使わないため、`android クロスビルド` の直列の経路に置かない）
- release の `fandhe-gallery` の `.so` は ABI ごとの 3 ジョブ（`android クロスビルド (arm64-v8a)`・`android クロスビルド (armeabi-v7a)`・`android クロスビルド (x86_64)`。job id は `android-so-<abi>`）で並列にビルドする（オーナー判断 2026-11-30。PR でも 3 ABI の release ビルドとシンボル検査を保ったまま、`build-aab.sh` の cargo が 3 ABI を順にビルドしていた待ち時間を縮める）。matrix は使わない（job-level の `if` と必須チェックの context 名を固定するため）。3 ジョブは ABI の値のほかは同じ手順にする
  - ABI 別のジョブ: `build-aab.sh` の `.so` だけを作る段でその ABI の `.so` を作り、`verify-android-artifacts.sh` で検査する。PR は `--jnilibs` でその `.so` の実物の固定シンボルと、その ABI の `fandhe-core` の rlib（専用の target-dir で作り直す）を検査する。main への push は `fandhe-core` と `fandhe-gallery` をその ABI について専用の target-dir で作り直す独立した検証を行う。最後に jniLibs のその ABI のディレクトリのダイジェストをジョブの出力に出し、ディレクトリを成果物（`actions/upload-artifact`）として渡す
  - `android クロスビルド`: 3 ジョブを `needs` に取り、成果物（`actions/download-artifact`）を受け取って、ジョブの出力のダイジェストとの照合（3 ABI ちょうど・空や 64 桁の 16 進以外の値は不合格）、受け取った 3 ABI の `.so` の固定シンボルの再検査、`cargo ndk clippy`、`build-aab.sh` の組み立ての段（受け取った jniLibs で `bundleRelease`）、`.aab` の検証（3 ABI の収載）を行う
  - どれかの ABI のジョブが失敗すると `android クロスビルド` は skipped になり、必須チェックの `android クロスビルド` 自体は満たされる。不合格にするのは `ci-complete`（`heavy=true` のときの skipped を許容しない）で、この判定を緩めない
  - どの段も `.so`・固定シンボル・`llvm-nm`・ダイジェストの欠けや食い違いで失敗する（`docs/operations/android-build-pipeline.md` 5 節）
  - 成果物（名前 `android-jnilibs-<abi>`）の保持は 1 日。日をまたいで `android クロスビルド` だけを再実行すると成果物が無く失敗するため、そのときは run の全ジョブを再実行する
- iOS 専用コードの lint は `cargo clippy (apple)` で CI でも見る。リンクを含む型検査は `scripts/ios/check-lib.sh` で手元でも行う（`docs/operations/ios-build-pipeline.md` §8）

## 必須チェックと集約ジョブ

- ruleset `main-protection` の required status checks は次のジョブ名（`name:`）を参照する: `changes` / `capabilities 対応表の検査` / `cargo fmt --check` / `cargo clippy` / `cargo test` / `android NDK/Gradle 導入` / `android クロスビルド (arm64-v8a)` / `android クロスビルド (armeabi-v7a)` / `android クロスビルド (x86_64)` / `android クロスビルド` / `cargo clippy (apple)` / `ci-complete` / `ai-review / ai-review-gate`（`cargo clippy (apple)` は PR では job 単位の `if:` で skipped の check-run になり、skipped は必須チェックを満たす。PR HEAD の check-run がすべて必須であることを autoMerge の G0 が求めるため、必須に残す）
- **ai-review の必須は集約ジョブ `ai-review / ai-review-gate`（integration_id 15368）1 本だけ**（オーナー決定 2026-12-06・12-07）。provider ごとの `ai-review / codex / *`・`ai-review / antigravity / *` と `ai-review / local-llm / *` は必須に入れない（provider の追加・削除は `Fandhe-AI/actions` 側の変更だけで起き、列挙すると追随のたびに ruleset の PUT が要るため。gate は needs の codex・antigravity が通ったときだけ成功し、local LLM は needs の外で gate が最大 30 分待って読み、完走して P0/P1 を出したときだけ gate を失敗させる。未完了・時間切れは未実施として通す。2026-12-10 に multi の固定 SHA を上げて有効）。provider 別を必須に足して G0 を通す運用に戻さない
  - implement-issue-tree の autoMerge G0 は PR HEAD の全 check-run が必須であることを要求する。例外はこの provider 別だけで、args `coveredChecks` で「gate が代表するチェック」として宣言し G0 の判定から外す（Fandhe-AI/agent-cli-skills#1126）。それ以外のジョブを `coveredChecks` で外さない
  - autoMerge で実行するときの宣言: `"externalChecks": []` と `"coveredChecks": [{"gate": {"app": "github-actions", "context": "ai-review / ai-review-gate"}, "covers": ["ai-review / codex / *", "ai-review / antigravity / *", "ai-review / local-llm / *"]}]`
  - 除外が効く条件: gate が必須に App ID 束縛で載り、HEAD で success し、PR が `.github` を変えていないとき。どれかを満たさなければ従来どおり辞退する（fail-closed）。宣言の無い実行と、`coveredChecks` を持たない版の implement-issue-tree でも止まる（スキルは `update-external.yml` の「エージェントスキルを最新に更新」PR で入る）
  - 除外の根拠は人の判断: gate が `needs` で代表するのは codex・antigravity で、local LLM は gate の needs の外で、gate が最大 30 分待って読み、完走して出した P0/P1 だけをマージ条件に入れる（判定は gate が代表する）。gate の `needs` の中身は呼び出し先（`ai-review-multi.yml`）の版で変わり、G0 は検出できない。その変更は Fandhe-AI/actions 側のレビューと `multi-gate.test.mjs` で扱う
  - skip 対象の PR（`ai-review.yml` の `skip-branch-prefixes: chore/skills-update-,chore/submodule-update-`）は、gate が AI レビューなしで success になる。残る防御は CI の必須チェック（AI のスレッドは付かないので、スレッドの解決が効くのは人のコメントがある場合だけ）で、これを承知のうえで 2026-12-07 にオーナーが再受容した（Fandhe-AI/actions の `ai-review/README.md`「`skip-branch-prefixes` の受容済み残留リスク」）
- これらのジョブ名を変える・ジョブを削除するときは ruleset 側の更新が先に必要（人間の作業。勝手に変えるとマージ不能になる）
- ジョブを追加したら `ci.yml` の `ci-complete` の `needs` と判定ループに必ず追加する（skipped は `changes` が `heavy=false` を返した clippy / test / android-*（`android-env`・`android-build`・`android-so-<abi>` の 3 ジョブ）/ clippy-apple と、pull_request の clippy-apple と、`changes` が `ios_py=false` を返した `ios-py` のみ許容）
- ABI 別の 3 ジョブ（`android クロスビルド (arm64-v8a)`・`android クロスビルド (armeabi-v7a)`・`android クロスビルド (x86_64)`）は 2026-11-30 に ruleset の必須チェックへ追加した（main への push の run の成功を確かめてから）。`ci-complete` の `needs` と判定からも外さない

## 発火条件の方針

- `ci.yml` は `pull_request`（base: main）と `push`（main のみ）。同一ブランチの二重実行を作らない
- `ci.yml`（workflow `CI`）の `concurrency` は次の形にする。PR は新しい push で同じ PR の古い run を取り消す（従来どおり）。main への push は実行中の run を取り消さず、実行 1 本＋最新 1 本の待ちにする（待ちの run は、さらに新しい push の run に置き換わる。2026-12-08 の利用者の決定。main への push だけで走る `cargo clippy (apple)` の結果を連続マージでも残すため）。main の失敗は `main-red-notify.yml`（main の最新の push の run が成功以外なら Issue を起票する）が知らせる

  ```yaml
  concurrency:
    group: ci-${{ github.workflow }}-${{ github.event_name == 'pull_request' && format('pr-{0}', github.event.pull_request.number) || github.event_name == 'push' && github.ref || format('run-{0}', github.run_id) }}
    cancel-in-progress: ${{ github.event_name == 'pull_request' }}
  ```

- 実行中の run を取り消してよいのは、上の `ci.yml` の `pull_request` の run だけ（main への `push` の待ちの run が新しい push の run に置き換わるのは GitHub の concurrency の既定の挙動）。`update-external.yml`（schedule・`workflow_dispatch`）・`main-red-notify.yml`（`workflow_run`）・`ai-review.yml` の `concurrency` はこの方針の対象外で変えない。deploy・release・publish・タグ更新・schedule・`workflow_dispatch` の run を取り消す設定は足さない。この条件を外れる取り消し（`ci.yml` 以外の workflow、上の 2 つ以外のイベント、main 以外のブランチへの push）は従来どおり指摘の対象とする
- **必須チェックを含む workflow に workflow 単位の `paths` / `paths-ignore` を付けない**（条件不一致だと check が pending のままマージ不能になる）。絞りたい場合は `ci.yml` の `changes` ジョブのようにジョブ内で変更検知し、ジョブ単位で skipped にして `ci-complete` で許容する。許可リストは「ビルド・テストに影響しないもの」だけを列挙し、判定不能なら重い側に倒す。`grep` の終了状態は 0・1 と 2 以上を見分け、異常（2 以上）を `|| true` で握りつぶさない（出力が空になり軽い側へ倒れる）。`.claude/hooks/`・`.claude/settings*.json`・`.github/` は許可しない。変更ファイルは `git diff --no-renames` で取り、リネームの削除元も判定に含める（`docs/ai/SCHEMA.md` は crates が `include_str!` するため、`docs/tokens/` は `cargo test` の `crates/fandhe-core/tests/token_docgen.rs` がコミット済みの `design-token-reference.md` を読むため含めない）
  - `heavy=false` で省くのは `cargo clippy`・`cargo test`・android の 5 ジョブ（`cargo clippy` は 2026-12-09 の利用者の決定で追加。`AGENTS.md` の「PR での重いジョブの省略の例外」。スキルの自動更新 PR〔`.agents/`・`skills-lock.json` だけ〕でも省かれることは 2026-12-10 に利用者が受容）。`cargo fmt --check`・`capabilities 対応表の検査` は 1 分未満のため省かない
  - ruleset の strict は無効なので、省いた PR の後で base に入った変更との組み合わせは PR では検査されない。main への push の全体実行で拾う前提
- draft PR は skip しない（エージェントが draft で CI を確認する運用があるため）。schedule は `update-external.yml` の日次のみ。頻度を上げない
- `main-red-notify.yml` は `workflow_run`（`CI` の main への push の run の完了）だけで動き、main の最新の run が赤なら Issue を起票し、緑に戻れば close する（Fandhe-AI/actions の `main-red-issue`）。品質ゲートではないため `ci-complete` の `needs` にも必須チェックにも入れない。`concurrency` を付けない（待機枠の置き換えで完了通知を取りこぼす）。権限はジョブの `actions: read`・`contents: read`・`issues: write` だけで、checkout しない。`ci.yml` を作り直して workflow の ID が変わったら `if` と `workflow-id` を、`name: CI` を変えたら `workflows:` と `workflow-name` を同時に直す

## ジョブ・workflow を追加するときのチェックリスト

1. 新しい workflow ファイルを増やさず、既存 `ci.yml` へジョブを追加できないか先に検討する
2. 不要な `needs` を作らない（前提導入は冪等セルフヒールで自己完結させ、並列にする）
3. `ci-complete` の `needs` と判定ループへ追加する。必須にする場合は ruleset 更新をユーザーへ依頼する
4. `actions/checkout` は既存と同じ SHA 固定・`persist-credentials: false`。履歴が不要なら `fetch-depth` は既定（1）のまま。submodule は取得しない
5. ロジックを YAML に書き込まず `scripts/` のスクリプトや `make` ターゲットを呼ぶ（`.claude/rules/makefile.md`）
6. lefthook と同じ検査を二重に置かない（`.claude/rules/git-hooks.md`。CI 側が正）
7. 所要時間の目安: fmt/capabilities は 1 分未満、clippy は約 2〜3 分、test は約 3〜5 分、android クロスビルドは ABI 別のジョブ（1 ABI の release ビルド）と組み立て（clippy・Gradle・`.aab` 検証）を合わせて約 10〜23 分。これを大きく超える追加は理由を PR 本文に書く
8. キャッシュを使う場合は「キャッシュ方針」に従う（効果を実測し、保存は main への push のみ。確認結果を PR 本文に書く）

## キャッシュ方針

現状: android の 2 ジョブ（`android-env`・`android-build`）だけが `actions/cache` で `~/.fandhe/android`（NDK・SDK）を復元する（key は `versions.env` と `setup-android-env.sh` のハッシュ。保存は `android-env` だけ）。ABI 別の 3 ジョブ（`android-so-<abi>`）を足すときも同じ key で復元だけを行い、保存は `android-env` に限る。Rust の依存は `test` と ABI 別の 3 ジョブが `.github/actions/rust-deps-cache` で cache する（registry と `target`。workspace のクレートの成果物は保存前に消す。key はジョブ名・`rustc -vV`・Android は `versions.env`・`Cargo.lock`。復元は全イベント、保存は main への push だけ）。キャッシュを追加する場合は本節に従う。

### 前提（容量と課金）

- リポジトリあたりの上限は 10GB（Org 設定も 10GB）。超えると最終アクセスの古い順に追い出され、7 日間アクセスの無いキャッシュは削除される
- Org の Actions 予算には上限がある（超過時は停止）ため、10GB を超える上限は使えない。上げると 10GB を超えた時点でキャッシュが読み取り専用になる。上限・予算の変更はユーザー判断

### 入れる前に効果を測る

- キャッシュは復元時間がかかり、効果が無い場合がある。他リポの実例: mirror-ui は pnpm キャッシュの復元に 1 ジョブ平均 75 秒かけていたが `downloaded 0` で効果ゼロだったため撤去。team-hub は `Swatinem/rust-cache` が `./target` を保存対象にしていたが runner の `CARGO_TARGET_DIR` が別の場所で registry しか保存されておらず、さらに後処理が共有 `CARGO_HOME` の crate を消していたため撤去
- キャッシュを足す・残す前に、ジョブログで効果を確かめる（`Downloaded` の件数、`Compiling` の件数＝依存の再ビルド数、復元にかかった秒数）。効果が無ければ入れない・残さない

### 保存は main への push だけ

- PR から保存したキャッシュは `refs/pull/<N>/merge` スコープに入り、その PR からしか読めないのに上限を共有して main のキャッシュを追い出す
- `actions/cache` は `actions/cache/restore`（全イベント）と `actions/cache/save` に分け、save には `if: github.event_name == 'push' && github.ref == 'refs/heads/main' && steps.<id>.outputs.cache-hit != 'true'` を付け、`key: ${{ steps.<id>.outputs.cache-primary-key }}` で保存する（`<id>` は restore ステップの `id`）
- `Swatinem/rust-cache` を使うなら `save-if: ${{ github.ref == 'refs/heads/main' }}` を渡す
- Fandhe-AI/actions の `rust-base-ci.yml` を `cache: true` で呼ぶなら `cache-save: ${{ github.ref == 'refs/heads/main' }}` も渡す（共通側の `cache-save` の既定は true で、PR からも保存する）
- `actions/setup-node` の `cache: pnpm` など、`setup-*` 系 action の一体型キャッシュは PR でも保存する。使うなら保存を main に限れる restore / save の分離に置き換える

### キーの設計

- キーは中身のハッシュ（lockfile 等）にする。`github.sha`・`github.run_id` など毎回変わる値は入れない。入れる場合は `restore-keys` の前方一致で直近を拾う設計にし、保存は main に限る
- `hashFiles('**/Cargo.lock')` のような再帰 glob は使わず、ルートの `Cargo.lock`（ビルド対象に本当に入るものだけ）を指定する。本リポにも `.agents/skills/make/samples/projects/` 配下にスキルのサンプル（`Cargo.lock` 3 件・`pnpm-lock.yaml` 2 件）と `benchmarks/memory/react-native/package-lock.json` があり、再帰 glob はこれらを拾う。依存が変わらないのにスキル更新でキーが変わり全キャッシュを作り直す事故が fandhe-browser・fandhe-frontend・fandhe-db・fandhe-container・template-frontend-react_router で起きた
- `target/` などビルド成果物をキャッシュするなら、キーにツールチェーンの版（`rustc -vV` の `release`・`commit-hash`）を入れる。`rust-toolchain.toml` は `channel = "stable"` で版が動くため、キーには実際に使われた `rustc` の値を入れる。版を入れないと toolchain 更新後も古い成果物に exact hit し続け、exact hit では再保存されないため依存を毎回全再ビルドする（fandhe-db で依存 135 crate を毎回再ビルドしていた）
- `restore-keys` で前方一致を許し、キーが変わっても cold にならないようにする

### サイズを抑える

- 1 世代の合計が 10GB に余裕をもって収まるようにする。キャッシュの種類を増やすときは 1 件のサイズ × 種類 × OS・ターゲット（android クロスビルド等）を見積もる
- `target/` を保存するなら、保存前に workspace メンバーの成果物を prune し、`CARGO_INCREMENTAL=0`、CI 限定で `CARGO_PROFILE_DEV_DEBUG=line-tables-only` 等で縮める
- 上限に達しても、毎回読まれる main の最新キャッシュは最後まで残る（LRU）。キーの切り替えで古い世代が追い出されても新しい世代が保存済みならミスにならない。この状態を保てていれば上限を上げる必要はない

### 計測

```bash
gh api repos/Fandhe-AI/fandhe-multi-platform/actions/cache/usage                      # 件数・合計サイズ
gh cache list -R Fandhe-AI/fandhe-multi-platform -L 100                                # key・サイズ・最終アクセス
gh cache list -R Fandhe-AI/fandhe-multi-platform -L 100 --json id,key,ref,sizeInBytes  # ref（main か PR か）
```

- ジョブログの `Cache restored from key:`（primary key と一致なら exact、それ以外は partial）・`Cache not found`・`Cache saved with key:` で hit / miss と保存を確かめる
- 不要なキャッシュは `gh cache delete <id>` で消せるが、共有状態なので対象（key・ref）を確認してから消す

### PR のチェックリスト

ワークフローにキャッシュを追加・変更する PR では、次を確認したことを PR 本文に書く。

- [ ] 効果を実測した（復元秒数・依存の再ビルド数。効果が無ければ入れない・残さない）
- [ ] 保存は main への push に限っている
- [ ] キーはルートの lockfile のハッシュで、成果物を含むならツールチェーンの版を含み、`restore-keys` がある
- [ ] 1 世代の合計サイズを見積もり、10GB に余裕をもって収まる

## 計測方法と棚卸し結果

```bash
gh run list --workflow ci.yml --limit 30 --json databaseId,conclusion,createdAt,updatedAt,event
gh run view <run-id> --json jobs --jq '.jobs[]|[.name,.conclusion,.startedAt,.completedAt]|@tsv'
```

GitHub ホストランナーへの移行後（2026-10、main への push と PR の 2 回）の実測は `ci.yml` 全体 約 18〜20 分。クリティカルパスは `android クロスビルド`（約 17〜19 分）で、`cargo test` 約 3 分・`cargo clippy` 約 2 分。移行前の self-hosted では中央値 約 9.8 分・最大 約 25 分。

2026-11-26〜27 の実測（成功した run）では `android クロスビルド` が PR 約 27〜37 分・main への push 約 22〜37 分に伸びていた。内訳は debug クロスビルド 約 3 分、`cargo ndk clippy` 約 0.5 分、`build-aab.sh` の cargo（release・3 ABI を順に）約 11〜15 分、Gradle 約 2〜3 分、`.aab` 検証の `fandhe-gallery` の作り直し 約 11〜15 分（シンボルと `.aab` の構造の検査は 1 秒未満）。debug クロスビルドを `android NDK/Gradle 導入` へ移し、PR の `.aab` 検証では作り直さずに jniLibs の実物を検査するようにした。

2026-11-28 の PR の run では、`build-aab.sh` の cargo が 3 ABI を順に 1 ABI 約 4.5〜5 分でビルドし（合計 約 14 分）、Gradle が 約 2.3 分だった。2026-11-30 のオーナー判断で、release の `.so` を ABI 別の 3 ジョブへ分けて並列にする（3 ABI のビルドとシンボル検査は PR でも保つ）。

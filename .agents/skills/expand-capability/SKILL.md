---
name: expand-capability
description: 対応表（`docs/device/capabilities/`）の「できそう」な端末機能を priority 順に自動で消化する自律ループ。issue ツリー起票（1 レイヤ = 1 子 issue = 1 PR、大きさは `docs/operations/pr-size.md` の目安）→ implement-issue-tree で実装 → PR 仕上げ → マージ → 次の機能、を指定件数ぶん回す。「端末機能を進めて」「対応表を回して」「次の 3 件だけやって」「tts を実装して」で使用（件数を省くと 5 件）。実装そのものは implement-issue-tree へ委譲する。
model: opus
user-invocable: true
---

# expand-capability

端末機能の対応表を「できそう」から「できている」へ上げるループを、**人間の起動 1 回で指定件数ぶん自律的に**回します。

対象の選定・並列度の判断・マージまでを自動で行い、**止まる条件に当たったときだけ人間へ戻します**。

**このリポジトリ専用のローカル skill です。** upstream 由来ではないため `skills-lock.json` には登録しません
（`sync-skills-lock` の対象外）。

## 前提

- SSOT は `docs/device/capabilities/<id>.json`（1 機能 1 ファイル）。`_meta.json` は共通定義
- `docs/device/capabilities.md` と `capabilities.html` は生成物で、**git に入れない**（並列の PR どうしの競合を避けるため）。
  見るときは `node scripts/device/build-capabilities.mjs` で手元に生成する。CI は `--check` で SSOT を検査する
- 機能ごとの実装 issue は親なしで置く（目印 `<!-- capability: <id> -->` で探す）。**1 機能 = 1 issue ツリー**（親 = 機能、子 = レイヤ）で、
  **1 子 issue = 1 PR** とし、大きさは `docs/operations/pr-size.md` の目安に揃える
  （数字は目安で規則ではない。Phase 10 の #827 配下 #828〜#832 が前例）
- 着手順は各機能ファイルの `priority`（昇順）。**`priority` が無い機能は後回し判断済みで候補外**
- `bundle` は橋渡し経路の束（下敷きの提示に使う）。`_meta.json` の `bundleLabels` が取り得る値
- `order`（表示順）/ `priority`（着手順）/ `bundle`（束）はいずれも計画用メタデータで、生成物へは出さない
- 起動前に `caffeinate -dims -t 43200` を Bash の `run_in_background` で回し、Mac のスリープを止める
  （スリープで実装 agent が "computer went to sleep" で止まり、子が `failed` になる。9 周目に 2 回）。全 run が終わったら TaskStop で止める

## 設計方針

**実装そのものをこの skill で行いません。** worktree 隔離・push 前 review・CI 監視は
`implement-issue-tree` の実績ある機構へ委譲します。この skill が担うのはその前後
（対象選定・起票・PR 仕上げ・マージ・表の更新確認）です。
並列度も implement-issue-tree に任せます（子 issue の `dependsOn` で順序が決まる）。

## 機能 crate の足し方

1 機能は 1 つの機能 crate `crates/fandhe-cap-<id>/` に置きます。`<stem>` は id の `-` を `_` にした名前です。
契約（構成・公開 API・宣言・teardown 登録）の正は `docs/architecture/capability-crate-contract.md`、宣言の欄は
`docs/architecture/capability-declaration.md`、置き場の根拠は `docs/architecture/consumer-app-structure.md` の 7 節・8 節です。
Step 2 の子 issue と、implement-issue-tree へ渡す指示はこの節を前提にします。

機能 crate の中身（`crates/fandhe-cap-<id>/`）:

| 置き場 | 中身 |
| --- | --- |
| `Cargo.toml` | 依存と宣言 `[package.metadata.fandhe]`（`id`・OS ごとの権限・usage description のキー・framework・Android の `java`・`components`）。workspace の `members` は glob で拾うので足さない |
| `src/lib.rs` | crate doc・unsafe の属性（`forbid`、FFI のある OS だけ `deny`）・`mod` 列・crate ルートの再公開（契約と、画面の状態型に依存しない入口だけ） |
| `src/contract.rs`・`src/error.rs` | trait・型と、失敗の種類 `<Pascal>Error`（`Unsupported` を含む） |
| `src/driver.rs` | 入口 `pub fn platform_<stem>()`（OS ごとの dispatch）・画面の effect・片付けが要るとき（crate ルートから `shutdown`・`reset_*`・`stop_shared_*` を出すとき）は `register_teardown()`・wasm32 の effect（`Applier` 版）。画面の状態型（`fandhe_core::screens`）を参照してよいのはここだけ |
| `src/<os>.rs` | OS 実装（`android`・`apple`・`ios`・`macos`・`windows`・`web`） |
| `ios/`・`macos/`・`apple/`・`build.rs` | ObjC・Swift の薄層。`build.rs` は `fandhe_platform_apple::build` の `compile_objc`（ObjC）・`compile_swift`（Swift、`SwiftLib`）で組む。Swift・弱リンクは `links` と `export_link_args()` で最終成果物へ出し直す（契約 5.4 節） |
| `android/java/com/fandhe/platform/` | `<Pascal>Helper.java`（JNI の static 入口。Rust 側は `fandhe_platform_android::with_activity_class` で呼ぶ）。Activity のライフサイクルに参加するなら `FeatureLifecycleProvider` を継承した非公開 provider を宣言の `components` に書く |

機能 crate の外で触る箇所:

| 置き場 | 中身 |
| --- | --- |
| `crates/fandhe-core/src/screens/<screen>.rs`・`screens/mod.rs` | カタログ用の画面の状態型と `pub mod <screen>;` |
| `crates/fandhe-gallery/src/screens/registry.rs` | `generated_screens!` に 1 件（4 行: `effect`・`#[cfg(not(target_arch = "wasm32"))]`・`"<screen>" => fandhe_core::screens::<screen>::current_screen,`・`fandhe_cap_<stem>::driver::<effect>,`）を足す |
| `crates/fandhe-gallery/Cargo.toml` | 機能 crate の依存と `fandhe` の feature の一覧。`node scripts/device/migrate-capability.mjs sync` が書き直す（手で編集しない） |
| `crates/fandhe/Cargo.toml`・`crates/fandhe/src/lib.rs` | feature `<id>`・optional 依存・`pub mod <stem>` の再公開（`docs/operations/capability-crate-migration.md` §30） |
| `crates/fandhe/src/entry/lifecycle.rs` | 起動前の登録 `register` を crate ルートから出すときだけ、`before_launch` に feature 付きで足す（契約 3.3 節） |
| `Cargo.toml`（ルート） | `[workspace.dependencies]` に機能 crate の path と版（`docs/operations/capability-crate-migration.md` §30） |
| `crates/fandhe-web-dom/Cargo.toml` | 機能 crate への依存（`fandhe-cap-<id> = { workspace = true }`。前例は `fandhe-cap-eye-dropper`・`fandhe-cap-http-get`） |
| `crates/fandhe-web-dom/src/demo.rs` | Web の確認用マウント（`#[wasm_bindgen]` の `mount_<名前>_screen`）。effect は機能 crate の `driver` を渡す |
| `crates/fandhe-web-dom/web/index.html` | マウント関数の import と、画面名での呼び出し（`screen === "<名前>"` の分岐） |
| `docs/device/capabilities/<id>.json` | 実装した OS の `status`・`impl`。既存の機能 crate に入れる機能は `crate` キーでその id を指す |

- Web の実装も機能 crate に置く。ブラウザ API の呼び出しは `src/web.rs`、wasm32 の effect は `driver.rs` の
  `fandhe_platform_web::Applier` 版、マウント破棄時の解放は `fandhe_platform_web::on_mount_release`
  （consumer-app-structure.md 7 節。前例は `fandhe-cap-network-status`・`fandhe-cap-eye-dropper`）。
  **Web の完了条件**: `platform_<stem>()` の wasm32 分岐（`#[cfg(target_arch = "wasm32")]` で `web.rs` の実装を返す）、
  または wasm32 の begin / poll があり、`#[fandhe::main]`（egui の canvas）の Web から呼べること。
  `Applier` 版の effect は DOM 出力（`fandhe-web-dom`）の画面にしか届かないため、effect だけでは `done` にしない（#1456）。
  対応表に既にある「DOM 出力のみ」の `done` は、機能 crate への移行までの経過措置（#1456 の後続）で、新しい機能では使わない。
  `fandhe-web-dom/src/<stem>.rs` に Web の本体が残る機能は移行の残り（移すときは移行手順書 §7）で、新しい機能の手本にしない
- 終了処理・画面の破棄・Android の再生成時の破棄が要る機能（crate ルートから `shutdown`・`reset_*`・`stop_shared_*` を出す機能）は、
  `driver.rs` の `register_teardown()` で `fandhe_runtime::teardown` の登録表へ登録し、公開の入口・effect・
  公開型のメソッドの先頭で呼ぶ（契約 3.4 節・移行手順書 §34）。`cargo test -p fandhe --test features` はそれらを出す crate だけを検査する。
  入口 crate の `lifecycle.rs` には足さない
- OS の結果がコールバックで非同期に届き同期の入口では実機能に届かない OS がある機能と、同期の入口が OS の完了まで待つ機能は、
  begin / poll / discard の入口（`begin_<stem>`・`poll_<stem>`・`discard_<stem>`）も crate ルートから出す。部品は
  `fandhe_runtime::request_slot` の `RequestSlot`・`SlotOwner`・`PublicEntry`（契約 3.2 節・移行手順書 §32・§33）
- `node scripts/device/migrate-capability.mjs scaffold` は旧構造からの移行専用で、新しい機能には使えない
  （移す元が無いと止まる）。既存の機能 crate（例: `crates/fandhe-cap-clipboard/`）の形をなぞって手で作る

push 前の検査（CI に無いものを含む）:

| 確認 | コマンド |
| --- | --- |
| 宣言（id の一意・crate 名と id の一致） | `cargo run -p cargo-fandhe -- check` |
| 一覧の同期・公開入口 `platform_<stem>()` の欠け | `node scripts/device/migrate-capability.mjs sync --check` |
| `fandhe` の feature・再公開・起動前の登録・teardown 登録の足し忘れ | `cargo test -p fandhe --test features` |
| カタログの各 OS の設定の生成（`cargo fandhe gen`。説明文の欠けで止まる） | `bash scripts/build/gen-gallery.sh` |
| 対応表 | `node scripts/device/build-capabilities.mjs --check` |
| unsafe | `bash scripts/audit/unsafe-audit.sh` |
| iOS の cfg（CI では検査されない） | `scripts/ios/check-lib.sh` |

選ばなかった機能の宣言が成果物に混ざらないことは、成果物を組んだときに
`scripts/audit/verify-capability-scope.sh`（`cargo fandhe verify-scope`）で確かめます（必須 CI には載っていない）。

### iOS のアプリ拡張を持つ機能

Widget Extension（ウィジェット・コントロール）や Share Extension のように、本体の外のプロセスで動く拡張が要る機能の足し方です。
前例は `crates/fandhe-cap-home-widget/`（Widget Extension）と `crates/fandhe-cap-share-receive/`（Share Extension）です。
拡張は機能の宣言から `cargo fandhe run|build --os ios` が組み、`.app` の `PlugIns/` に入れます
（仕組みは `docs/architecture/run-build-cli.md` の「iOS（シミュレータ）」、宣言の欄は `docs/architecture/capability-declaration.md` 2.1 節）。
`platforms/apple/project.yml` と `scripts/ios/build-simulator-app.sh` には足しません。
そこに載る拡張はカタログを xcodebuild で組む経路の分で、足さなければその経路のカタログでは `Unsupported` になります（home-widget と同じ）。

置き場（機能 crate の中）:

| 置き場 | 中身 |
| --- | --- |
| `ios/<dir>/`（例 `ios/widget/`・`ios/extension/`） | 拡張の Swift。入口の `@main`（`WidgetBundle` 等）を 1 つ持つ。macOS と共用する部分は `apple/<dir>/` に置き、`sources` に両方を書く（home-widget） |
| `Cargo.toml` の `[[package.metadata.fandhe.ios.extensions]]` | `name`・`bundle-suffix`・`deployment-target`・`sources`・`frameworks`・`app-groups`・`info-plist`（`NSExtension` は必須） |
| `Cargo.toml` の `[package.metadata.fandhe.ios]` | 本体の `app-groups`（拡張と同じ記号名）と、本体の薄層が使う `frameworks` |
| `ios/*.swift` か `ios/*.m` と `build.rs` | 本体の薄層。共有コンテナの場所を Rust へ返す（home-widget は Swift、share-receive は ObjC） |

```toml
[package.metadata.fandhe.ios]
app-groups = ["share"]

[[package.metadata.fandhe.ios.extensions]]
name = "FandheShareExtension"   # 全機能で一意。.appex の名前・実行体名になる
bundle-suffix = "share"         # bundle id は <アプリの bundle-id>.<bundle-suffix>。全機能で一意
deployment-target = "17.0"      # 拡張が使う API の最小 OS。本体（17.0）より新しい API はここで縛る
sources = ["ios/extension"]
frameworks = ["UIKit", "UniformTypeIdentifiers"]
app-groups = ["share"]
info-plist = { NSExtension = { NSExtensionPointIdentifier = "com.apple.share-services", NSExtensionPrincipalClass = "FandheShareViewController" } }
```

- `AppIntent` を使う拡張（コントロール等）は `frameworks` に `AppIntents` を書く。`cargo fandhe` はそれを見て
  App Intents のメタデータを `.appex` に入れる。書かないとシステムが intent を引けず、操作が拡張へ届かない
- 拡張は機能ごとに別に作る。ほかの機能の拡張（`FandheTextWidget` 等）の `@main` に相乗りしない。
  `extensions` は `name` で統合し内容が違えばエラーになるうえ、相乗りすると選んだ機能だけを `.app` に入れられない
- 本体の最小 OS より新しい API を使う拡張（コントロールの `ControlWidget` は iOS 18）は、本体側も OS の版で
  `Unsupported` を返す（macOS の quick-settings-tile の `supports_controls` と同じ考え）

App Group の ID（固定値を書かない）:

- 宣言には記号名だけを、本体と拡張の両方の `app-groups` に書く。正式 ID `group.<app-group-prefix>.<記号名>` は、
  gen が entitlements と Info.plist の `FandheAppGroups`（記号名 → 正式 ID の辞書）へ出す。アプリには
  `[package.metadata.fandhe-app] app-group-prefix` が要る（無いと gen が止まる）
- 本体の薄層と拡張の Swift は、ID を `FandheAppGroups` から引いて共有コンテナを開く

  ```swift
  guard
      let id = (Bundle.main.object(forInfoDictionaryKey: "FandheAppGroups") as? [String: String])?["share"],
      let dir = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: id)
  else { return nil }  // 本体は Unsupported、拡張は失敗の表示へ。成功に見せない
  ```

- `group.com.fandhe.…` の字面や `FandheAppGroupIdentifier` を、iOS の `info-plist`・Swift・Rust に書かない。
  `app-group-prefix` を変えたアプリで entitlements と食い違い、コンテナが取れなくなる（#2037）
- 記号名は Swift・ObjC と宣言の 2 か所に書くので、`Cargo.toml` の宣言の横に「Swift と揃える」旨の 1 行を残す
- 試験: `crates/cargo-fandhe/tests/gen.rs` に、`app-group-prefix` を `com.example` にしたアプリで、本体と拡張の
  entitlements・`FandheAppGroups` が同じ ID になり、Swift が表の記号名を引くことを確かめる試験を足す
  （前例 `home_widget_ios_app_group_follows_the_prefix`）

表示名:

- gen は拡張の Info.plist に `CFBundleDisplayName` を出す。値はアプリの `[package.metadata.fandhe-app.ios] display-name`
  （無ければ拡張の `name`）。iOS は表示名の無い Share Extension を入れない
- 拡張の `info-plist` に `CFBundleDisplayName` を書かない。共有シートやウィジェットの一覧に出る名前はアプリが決める
  （カタログは `crates/fandhe-gallery/Cargo.toml` の `display-name = "Fandhe"`）

組んで確かめる（シミュレータ）:

1. `cargo run -p cargo-fandhe -- build --os ios --manifest-path crates/fandhe-gallery/Cargo.toml` でカタログを組む
2. `target/fandhe/fandhe-gallery/ios/fandhe-gallery.app/PlugIns/<拡張の name>.appex` があり、その `Info.plist` に
   `CFBundleDisplayName` と `FandheAppGroups` があること（`plutil -extract FandheAppGroups json -o - <Info.plist>`）、
   `target/fandhe/fandhe-gallery/ios/gen/ios/extensions/<name>/<name>.entitlements` と `gen/ios/App.entitlements` に
   同じ App Group があることを `plutil -p` で見る（entitlements は署名ではなく実行体に埋めるので `codesign -d` には出ない）。
   選ばないアプリ（`benchmarks/fandhe-app`）の成果物に拡張が出ないことは `tests/gen.rs` の既存試験が見る
3. 起動中のシミュレータ（iOS 17 以上を 1 台）へ、1 の `build` を `run` に替えて入れる。拡張を動かして（ウィジェットを置く・共有シートで選ぶ・コントロールを置いて押す）、
   本体の画面に反映されることを確かめる
4. 実機向け（`--device`）は拡張ごとのプロファイル `FANDHE_IOS_PROVISIONING_PROFILE_<bundle-suffix>` で拡張を署名して入れる
   （`docs/guide/getting-started.md` 8.5）。本体は `.app` に拡張が無ければ `Unsupported` を返す
   （`builtInPlugInsURL` に `<name>.appex` があるかを見る。前例 `crates/fandhe-cap-share-receive/ios/fandhe_ios_share_receive.m`）

## 完了済みの機能で保留の欄を 1 つ再開する

ほかの OS は済んで機能の親 issue が閉じた後に、`deferred` の欄（例: 有料登録待ちの iOS）を 1 つだけ再開するときの短い道です。
Step 2〜8 の issue ツリーと implement-issue-tree の run は使いません。`capability-child-issues.mjs` は layout を `a` から始めることを求め、
閉じた親には子を作れないためです。前例は #2047（app-attest）・#2048（wifi-info）・#2049（wifi-connect）です。

1. 再開を決めた issue（例 #1218）を参照元にし、新しい子 issue は作らない。1 欄 1 PR で、PR 本文は `Refs #<再開の issue>`（閉じない）
2. 機能 crate で、その OS を cfg に足す。保留の OS は (a) の骨格に入っておらず、スタブも無い。
   `driver.rs` の `platform_<stem>()` の分岐と fallback の `not(any(...))`、`lib.rs` の `mod` 列と再公開、
   宣言の OS 節 `[package.metadata.fandhe.<os>]`、`contract.rs` の対象 OS の記述を広げる
3. 画面・契約の文言の「iOS は保留中」などを直す（`crates/fandhe-core/src/screens/<screen>.rs` と trait doc）
4. 対応表 `docs/device/capabilities/<id>.json` のその OS から `deferred` を外し、`status`・`impl`・`implStatus` を書く
5. 人手の確認の issue（`<!-- human-check: <id> -->`）に、その OS の節を足す。下の「既存の確認用 issue に OS の節を足す」の手順で行う
6. push 前の検査（「機能 crate の足し方」節の表）と、下の「iOS シミュレーターで確かめる」を通す。マージは Step 4・Step 8 と同じ

既存の確認用 issue に OS の節を足す:

- `human-check-issue.mjs` は足りない項目を見出しなしで本文の末尾へ足すので、節（`### iOS 実機` 等）は使わない。
  open な確認用 issue があれば本文を手で直し、無ければ `human-check-issue.mjs` で節ごと起票する
- 冒頭の説明（「iOS は保留」「iOS は対象外」など）も同じ編集で直す。スクリプトは冒頭を書き換えない
- 書き戻す前に、本文が空でなく目印が残っていることを確かめる（取得に失敗した本文で上書きすると項目が消える）

```bash
# CHECK は確認用 issue の番号、SCRATCH は作業用の一時ディレクトリ（リポジトリの外）
gh issue view "${CHECK}" --json body -q .body > "${SCRATCH}/check.md" || exit 1
# check.md を編集: 冒頭の「<OS> は保留」を直し、「## 確認すること」の中に `### iOS 実機` とチェック項目を足す
grep -q "<!-- human-check: ${ID} -->" "${SCRATCH}/check.md" || exit 1
gh issue edit "${CHECK}" --body-file "${SCRATCH}/check.md"
node scripts/device/human-check-add-pr.mjs "${CHECK}" "${PR}" "<OS>、#<再開の issue> の再開。実機で見ること" || exit 1
```

スクリプトに節を足させる直しは、この手順とは別の issue で扱う。

## iOS シミュレーターで確かめる

`cargo fandhe run --os ios` は、起動中の iOS シミュレーターが 1 台でなければ止まり、並行の作業が使う端末と取り合いになる。
自前の端末を作り、`FANDHE_IOS_SIMULATOR` にその UDID を渡して選ばせ、終わったら消す。

```bash
udid=$(xcrun simctl create "fandhe-${ID}" "iPhone 17e" com.apple.CoreSimulator.SimRuntime.iOS-26-5) || exit 1
xcrun simctl boot "${udid}" && xcrun simctl bootstatus "${udid}" -b
xcrun simctl privacy "${udid}" grant location com.fandhe.iosapp   # 許可のダイアログを押さずに状態を作る（revoke・reset もある）
FANDHE_IOS_SIMULATOR="${udid}" SIMCTL_CHILD_FANDHE_PROXY_APP=<画面名> \
  cargo run -p cargo-fandhe -- run --os ios --manifest-path crates/fandhe-gallery/Cargo.toml
xcrun simctl io "${udid}" screenshot "${SCRATCH}/<id>.png"
xcrun simctl shutdown "${udid}"; xcrun simctl delete "${udid}"
```

- 端末の型と runtime は `xcrun simctl list devicetypes`・`xcrun simctl list runtimes` で手元にあるものを選ぶ
- `SIMCTL_CHILD_` を付けた環境変数は `simctl launch` がアプリへ渡す。カタログは `FANDHE_PROXY_APP` の画面で起動する
- 作りたての端末は、拡張（Apple 製を含む）が起動しないことがある（chronod のログに `Failed to create process identity`）。
  `xcrun simctl shutdown` → `boot` で起動し直してから拡張を確かめる
- 拡張が動いたかはログで見る。`log show` の predicate が `log` 自身に当たらないよう除く:
  `xcrun simctl spawn "${udid}" log show --last 5m --predicate 'eventMessage CONTAINS "<拡張の name>" AND NOT process == "log"'`
- シミュレーターの画面を押す道具（Simulator.app の操作・idb）は無く、新しく入れない。ボタンを通す経路は、コミットしない一時パッチで確かめる。
  例: 画面の最初の描画でボタンと同じメッセージを 1 回送る。拡張の操作（コントロールを押す等）は、拡張の入口
  （`WidgetBundle` の `init` 等）で操作と同じ書き込みを 1 回起こし、本体の画面に出ることを見る。確かめたら `git checkout -- <file>` で戻し、`git status` で消えたことを見てからコミットする。
  PR 本文の試験の欄に「押す操作は一時パッチで代えた（コミットしていない）」と書く
- File Provider の拡張は、ファイルアプリを押さずに確かめられる。シミュレーターの端末のフォルダ
  `~/Library/Developer/CoreSimulator/Devices/${udid}/data/Library/CloudStorage/<ドメインの UUID>/` がファイルアプリの場所そのもので、
  ホストからここへ書く・上書きする・消すと拡張の作成・書き換え・削除が呼ばれ、`cat` すると読み出しが呼ばれる。
  先に `xcrun simctl launch "${udid}" com.apple.DocumentsApp` でファイルアプリを 1 度起動する（URL で先に開いた回は、
  ドメインが無効のままで書き込みが止まった。`fileproviderctl dump` に `user-disabled` が出ないことを見る）。
  撮るときは `xcrun simctl openurl "${udid}" "shareddocuments://<そのフォルダの絶対パス>/"` でその場所を開く
- 片付けは、アプリを `simctl uninstall` → `simctl shutdown` → `rm -rf` で `CloudStorage/<ドメインの UUID>` を消す →
  `simctl delete` の順。場所を残したまま消すと `Operation not permitted` で止まり、中身が実体化されていない場所は
  ホストから消せず、端末が削除済みのまま残る
- スクリーンショットは scratchpad に置き、リポジトリ・PR・外部に置かない（`.claude/rules/public-repo.md`）

## 引数

| 指定 | 挙動 |
|------|------|
| なし | `priority` 昇順に **5 件**（既定） |
| 数値（例 `5`） | その件数 |
| `all` | 候補が尽きるまで |
| 機能 id（例 `tts`） | その 1 件だけ |
| 機能 id のカンマ区切り（例 `url-scheme,contacts,calendar`） | その機能だけ。3 件までは同時に回す（Step 3「機能をまたぐ並列」） |

件数指定（数値・`all`・既定）のときも、同時に回すのは 3 件までです。

## ループ構造

```text
対象を選ぶ → 起票 → implement-issue-tree → PR 仕上げ → マージ → 表の更新確認
   ↑                                                              ↓
   └────────────────── 件数に達するまで繰り返す ──────────────────┘
```

各機能について Step 1〜8 を回し、件数に達するか**止まる条件**に当たるまで続けます。
1 機能は 3〜5 本の PR になり、Step 4〜8 は **子 issue の PR ごと**に行います。
**機能は最大 3 件まで同時に回せます**（Step 3「機能をまたぐ並列」）。
終了時は「報告の形式」の節に従って一覧で報告します。

### 止まる条件

| 事象 | 挙動 |
|------|------|
| **P0・セキュリティ・設計変更を伴う指摘・PR の目的の外の作業を求める P1・fix ループが直せず残った指摘** | **止めて人間へ報告**（自己解決しない）。目的の外の作業は `docs/operations/pr-size.md` の「目的の外は別の issue に」に従い、PR の中で作らない |
| P1（上記に当たらないもの） | fix ループに任せる。直近 28 PR で codex 指摘 92 件中 78 件が P1 で、大半は自動修正で解消した（#940） |
| codex が 5 巡しても収束しない | 止める。「巡」は Step 4 でこの skill が行った push の回数（既に直っていてスレッドを resolve するだけのものは数えない）。5 回 push しても未解決スレッドが残るなら 6 回目を push せず止める。implement-issue-tree 内の fix ループは自身の上限（6 回）で止まるので別勘定 |
| CI が落ち続ける・実装が詰まる | 止める |
| 連続 2 件失敗 | 止める（implement-issue-tree の halt と同じ思想） |
| `.github/` を触る PR | **マージせず**次の機能へ進む（報告に残す） |
| 人手の確認（Mac 目視・実機）が要る | **止めない**。Step 7 の確認用 issue（Step 2 で先に起票、実装ツリーの外）に溜めて次へ |
| 兄弟 PR との競合が base 取り込みの上限（implement-issue-tree の `baseMergeCount` 3 回）に達した | 止める（以後は自動で取り込まれない。Step 4「兄弟 PR の競合」） |
| 残置 worktree の容量・ディスク空きのゲートで新規着手が止まった | Step 9 の片付けをしてから同じ `parent` で再実行する。片付けても止まるなら止める |
| 指定件数に達した / 候補が尽きた | 正常終了 |

## フロー

### Step 1: 対象を選ぶ

機能 id を渡された場合はそれを使います。指定がなければ **`priority` 昇順で未完了のもの**を取ります。

「未完了」= `possible` の OS が 1 つ以上残っている機能です。`approval`（OS ベンダーへの申請・承認が要る）
が付いたセルは数えません（`deferred`＝⏸保留、依存・提供状況の都合で止めているセルも同じ）。申請できる状態になったら、生成した `capabilities.md` の「申請待ち」節から見直して `approval` を外します（保留は「保留」節から見直して `deferred` を外し、別枠は「別枠」節から見直して `parked` を外す）。`priority` が無い機能は
後回し判断済み（2 OS しか揃わない・別 Extension が要る・上流待ち 等）なので候補に入れません。

```bash
python3 -c "
import json, glob
rows = []
for f in sorted(glob.glob('docs/device/capabilities/[!_]*.json')):
    d = json.load(open(f))
    if 'priority' not in d: continue
    todo = [k for k, v in d['platforms'].items() if v.get('status') == 'possible' and not v.get('approval') and not v.get('deferred') and not v.get('parked')]
    if todo: rows.append((d['priority'], d['id'], d.get('bundle', '(束なし)'), todo))
for p, i, b, todo in sorted(rows):
    print(f'{p:3} {i:20} {b:18} {len(todo)} OS {todo}')
"
```

**2 周目以降は、Step 9 で保持した「見送り済み」id を候補から除きます。**
`.github/` ガード等でマージを見送った機能は main 上で `possible` のまま残るため、
除外しないと毎周回そのまま再選択されます。
またこの一覧はローカルの JSON を読むので、**Step 9 で main を取り込んだ後**に実行します。

後回しにした機能へ着手したくなった場合は、**先に `priority` を付ける**こと
（その判断自体が着手順の変更なので、対応表に残す）。

### Step 2: issue ツリーを起票する

**`priority` が付いている機能は着手順が承認済み**なので、個別の承認は取らずに起票します
（`priority` を付ける行為そのものが着手の承認にあたる）。
候補外（`priority` 無し）の機能へ着手する場合のみ、ユーザーへ確認します。

**親 = 機能 issue、子 = レイヤ issue** の 2 階層で起票し、`sub_issues` API で紐付けます。

**親（機能 issue）は先に起票済みのことがあります。** 本文に `<!-- capability: <id> -->` を持つ
親 issue があれば、新しく作らずにその本文を下記「親 issue に含めるもの」で書き足し、
子だけを起票して紐付けます。親は他の issue の子にしません。2 件以上見つかったら取り違えの恐れがあるので止めて人間へ戻します。
無ければ、タイトル `feat(device): <機能名> を使えるようにする（<id>）`（末尾の `（<id>）` で下の検索が引く）、
本文先頭に `<!-- capability: <id> -->`、続けて「親 issue に含めるもの」を書いて、親なしで起票します。

```bash
# タイトル末尾の（<id>）で候補を引き、本文の目印で完全一致を確かめる（無ければ空）
gh issue list --state open --search "${ID} in:title" --limit 30 --json number,body \
  | jq -r --arg m "<!-- capability: ${ID} -->" '.[]|select((.body // "")|contains($m))|.number'
```

5 OS を 1 PR に詰めると diff が 20 ファイル超になり codex の指摘が積まれる（#860 は 23 ファイル・5 件）ため、
**1 子 issue = 1 PR** で切り、大きさは `docs/operations/pr-size.md` の目安に揃えます（目安で規則ではない）。

既定の分割（`possible` でない OS と、`approval` 付きの申請待ちセル・`deferred` 付きの保留セル・`parked` 付きの別枠セルは含めない）:

| 子 | 中身 | 担当 builder | JSON の更新 | 依存 |
|----|------|-------------|------------|------|
| (a) コア + デスクトップ | 機能 crate `crates/fandhe-cap-<id>/` の新設（契約・失敗型・`platform_<stem>()`・デスクトップ実装・宣言・片付けが要るときの `register_teardown()`）+ `fandhe` の feature と再公開 + 型サンプル画面（`fandhe-core` の画面とカタログの `registry.rs`）+ **失敗系テスト**（Mac 目視とキャプチャは Step 7 の確認用 issue） | platform-builder が主担当（画面の部分は core-builder へ分けて委譲） | macos / windows → `done` | — |
| (b) モバイル | 機能 crate の iOS（ObjC + `extern "C"`、`ios.rs`）と Android（`<Pascal>Helper.java` + JNI、`android.rs`）の橋渡しと、その OS の宣言 | platform-builder | ios / android → `done` | `dependsOn: (a)` |
| (c) Web | 機能 crate の `src/web.rs`（`platform_<stem>()` の wasm32 分岐が返す実装、または wasm32 の begin / poll）・`driver.rs` の wasm32 版 effect と、`fandhe-web-dom` のマウント（`Cargo.toml` の依存・`src/demo.rs`・`web/index.html`）。`#[fandhe::main]` の Web から呼べることが `done` の条件 | web-builder | web → `done` | `dependsOn: (a)` |

(c) は **JS API 1 つを呼ぶだけで済む**機能（例: `navigator.clipboard`）なら (a) へ併合してよい。
(b) は**既定で iOS と Android に分けます**（PR が小さいほど codex の往復が減る。7 周目は 3 機能とも分けて
iOS / Android とも 1 PR 3〜4h に収まった）。両方とも数行で済む機能だけ 1 本にまとめます。
Windows がプロセス間転送・レジストリ等で目安を明らかに超える場合は (a) から分けます。
判断はここで行い、子 issue の本文に「(c) を (a) へ併合」等と残します。

**(a) が目安を超える見込みのときは、契約の docs PR を先に分けます。** 目安を超えやすいのは、base の
`docs/architecture/` や trait doc に形の無い新しい仕組み（公開入口・待ち合わせ・要求の追跡・状態遷移〔開始・期限・取り消し・解放〕）を
足す機能です（`pr-size.md` の「設計が先」）。docs の子 issue で、`docs/architecture/` にその機能の契約（守る範囲・状態遷移・
並行時の振る舞い）を書き、(a) はその契約に合わせて実装と trait doc を書きます。docs の子は目印
`<!-- capability-child: ... -->` を持たないので、`capability-child-issues.mjs` の照合の対象外です。

```bash
# docs の子を起票して親の子にする（本文は「契約の docs PR だけを出す・コードは触らない」と、書く項目）
DOCS_URL=$(gh issue create --title "docs(device): ${NAME} の契約を書く（${ID}・docs）" --body-file "${DOCS_BODY_FILE}") || exit 1
DOCS=${DOCS_URL##*/}
gh api -X POST "repos/{owner}/{repo}/issues/${PARENT}/sub_issues" \
  -F sub_issue_id="$(gh api "repos/{owner}/{repo}/issues/${DOCS}" --jq .id)" || exit 1
# 下の capability-child-issues.mjs で (a) を起票した後（A は最終行 `a=#N` の番号）、(a) の本文に docs の子への依存を足す
# 取得に失敗した・本文が空のまま書き戻すと目印と受け入れ条件が消えるので、取得を確かめてから更新する
A_BODY=$(gh issue view "${A}" --json body --jq .body) || exit 1
[ -n "${A_BODY}" ] || { echo "(a) #${A} の本文が空。更新しない"; exit 1; }
printf '%s\n\ndependsOn: #%s\n' "${A_BODY}" "${DOCS}" | gh issue edit "${A}" --body-file - || exit 1
```

親 issue に含めるもの:

- 対象 JSON の現状（各 OS の `status` / `api` / 注意）を転記する。権限は JSON に書かない（crate の宣言から生成する）
- 実装方針は `_meta.json` の `notes.implementationSteps`（5 段）を参照させ、
  **何段目を新たに踏むか**を書く（描画プリミティブ追加が不要なら明記する）
- 同じ `bundle` の実装済み機能を**下敷きとして明示**する（例: `one-shot` なら `clipboard` の
  `crates/fandhe-cap-clipboard/`）。横展開であることを実装側へ伝えるため
- 「機能 crate の足し方」節（置き場・teardown 登録・begin / poll / discard の要否・push 前の検査）を参照させる。
  非同期の入口が要るかどうかはここで判断して書く（OS の結果がコールバックで届く・同期の入口が OS の完了まで待つ機能）
- **人手の確認（Mac 目視・iOS / Android / Windows の実機確認）は完了条件に含めない**ことを明記する。
  Step 7 の確認用 issue（実装ツリーの外）で追う
- 契約表 `docs/architecture/device-bridge-contracts.md` の該当類型を参照させる（転記しない。
  `.claude/rules/` には参照だけを置き自動注入されないため、子 issue の本文で読ませる）

各子 issue に含めるもの:

- 対象レイヤと対象 OS。受け入れ条件は「**`possible` かつ `approval`・`deferred`・`parked` なしだった対象 OS だけ** を `done` に更新し `impl` に
  実装パスを入れる」「他の OS のセル（申請待ちを含む）は触らない」「`--check` が通る」
- (b)(c) は本文に **`dependsOn: #<(a) の番号>`** を明記する（implement-issue-tree が読む）
- **子より先に Step 7 の確認用 issue を起票**し、その番号を下の `implStatus` と `dependsOn` に使う。
- (a) には失敗系テストを受け入れ条件に含める
- 実装した OS のセルは、人手の確認が済むまで表のセルで確認前だと分かるようにする。`detail` を「できている（<待ち>）」、
  `implStatus` を「<待ち>（#<確認用 issue>）」とする。<待ち> は macOS が「Mac 目視待ち」、iOS・Android・Windows が
  「<OS> 実機確認待ち」、Web が「実ブラウザ確認待ち」。確認が済んだら確認用 issue 側で両方を書き直す
- 人手の確認が済まないと着手できない子があれば、その子の本文に `dependsOn: #<確認用 issue>` を書く
  （implement-issue-tree はツリー外の open な issue に依存する子だけを `blocked` で飛ばし、残りを進める）

**兄弟 PR が同じ行を触らないための条件**（7 周目の手作業の競合 5 件のうち 4 件は、iOS と Android の PR が
共通ファイルの `#[cfg(any(target_os = ...))]` と fallback 行をそれぞれ広げたものだった）:

- (a) は **全対象 OS の骨格を先に置く**。機能 crate（`fandhe-cap-<id>`）の dispatch（`driver.rs` の `platform_<stem>()` の `#[cfg(...)]` の分岐・
  `not(any(...))` の fallback 行と、`lib.rs` の OS 別 `mod` 列）を全対象 OS の最終形で書き、まだ実装しない OS は
  `<Pascal>Error::Unsupported` を返す薄い関数 1 つのスタブを OS 別モジュールに置く。Web が対象なら、dispatch の
  `#[cfg(target_arch = "wasm32")]` の分岐（fallback 行の `not(any(...))` にも `target_arch = "wasm32"` を足す）と `web.rs` のスタブも置く。
  後続の子は自分の OS のモジュールだけを埋め、dispatch・fallback 行・`mod` 列を触らない。
  機能 crate の新設に伴う `fandhe` の feature・再公開・起動前の登録（`entry/lifecycle.rs`）・`registry.rs`・
  `sync` の一覧・`register_teardown()` も (a) で済ませ、後続の子は触らない（後続が触るのは自分の OS のモジュール・薄層・宣言の OS 節 `[package.metadata.fandhe.<os>]`・
  その OS の依存だけ）。例外は 2 つ。Android の子は、再生成時の破棄（`reset_*`）を足すなら `register_teardown()` の
  `#[cfg(target_os = "android")]` 付きの `.on_android_recreate(...)` 1 行と、`lib.rs` の Android 限定の再公開を足してよい
  （(a) にスタブを置かせるより衝突が少ない）。Web の子は、`driver.rs` の wasm32 版 effect と `fandhe-web-dom` のマウント
  （`Cargo.toml` の依存・`src/demo.rs`・`web/index.html`）を足してよい。begin / poll を出す機能の Web の子は、その入口の
  wasm32 の分岐も足してよい。Web の子の完了条件は、`#[fandhe::main]` の Web から `platform_<stem>()` か begin / poll で実機能に届くこと（#1456）。
  スタブは嘘の成功ではない（明示の `Unsupported` を返す）。スタブの OS は対応表で `possible` のまま、`impl` に書かない。
  スタブを置いた OS のクロスビルド（`cargo build --target ...` / `cargo ndk`）を (a) の受け入れ条件にする
  （CI が見るのはホスト・Android・Windows で、iOS のスタブは CI で検証されない）
  `deferred` の OS は骨格に入れない。後で再開するときは「完了済みの機能で保留の欄を 1 つ再開する」節で cfg を広げる
- (a) は **共通コア画面（`crates/fandhe-core/src/screens/`）の状態・定数・文言を全対象 OS 分**定義する。
  OS 固有の操作 UI（登録・解除ボタン等）も含む。後続の子は共通コア画面を触らない
  （url-scheme では Windows と Web が別設計の登録状態を同時に足して衝突した。#1241）
- Android の子は Java を機能 crate の `android/java/com/fandhe/platform/<Pascal>Helper.java`（static 入口）に置き、
  `platforms/android` の `MainActivity.java` を触らない。Activity のライフサイクルへの参加は `FeatureLifecycleProvider` を
  継承した非公開 provider を宣言の `components` に書く（機能をまたいだ競合は、共有の `MainActivity.java` と `android.rs` の
  追記だった。機能 crate へ移した後は Java の受け口が機能ごとに分かれている。#1257・#1354）

子 issue の起票・既存の使い回し・親への紐付けは `scripts/device/capability-child-issues.mjs` が行います。
本文の目印 `<!-- capability-child: <id>/<層> -->` で既存を探すので、何度呼んでも同じ番号を返します。
分け方（上の判断）はスクリプトに持たせず `--layout` で渡し、対象 OS を漏れなく・重複なく覆っていなければ止まります。
上の受け入れ条件はスクリプトの本文テンプレートに入っています。**先に Step 7 の確認用 issue を作っておく**こと
（スクリプトはその番号を本文に埋める）。

```bash
node scripts/device/human-check-issue.mjs "${ID}" "${BODY}" || exit 1          # 確認用 issue（Step 7）
node scripts/device/capability-child-issues.mjs "${ID}" --layout a,b-ios,b-android,c --dry-run
node scripts/device/capability-child-issues.mjs "${ID}" --layout a,b-ios,b-android,c || exit 1
```

### Step 3: implement-issue-tree で実装する

**`parent` には、Step 2 で起票した機能 issue（親）の番号を渡します。**

```json
{
  "scriptPath": ".claude/skills/implement-issue-tree/scripts/implement-issue-tree.js",
  "args": {
    "parent": "<Step 2 で起票した機能 issue の番号>",
    "branch": "main",
    "parallel": 3,
    "externalChecks": [],
    "autoMerge": false,
    "repo": "Fandhe-AI/fandhe-multi-platform"
  }
}
```

機能 issue は子（レイヤ）を持つので **verify-close ノード**になり、子が `implement` として走ります
（`scripts/implement-issue-tree.js` の `kind: children.length > 0 ? 'verify-close' : 'implement'`）。
順序は子 issue 本文の `dependsOn` で決まり、(a) 完了後に (b)(c) が並列に走ります。
**`parallel: 3` は固定**でよく、並列度をこの skill で判断する必要はありません。

#### 機能をまたぐ並列（最大 3 機能）

複数の機能を同時に回すときは、**機能ごとに別の implement-issue-tree を同時に起動**します（`parent` は各機能 issue）。
機能 issue は親なしなので、複数機能を束ねる親は作りません。
状態ファイル（`_/issue-trees/<parent>.json`）は `parent` ごとなので衝突しません。7 周目（url-scheme・contacts・
calendar、12 PR）は直列の見込み 12h 超に対し約 7h50m で終えました。

- **同時に回すのは 3 機能まで**
- **残置 worktree の容量上限を引数で上げる**。implement-issue-tree の容量ゲートは、兄弟 run の worktree も数えたうえで
  新規着手 1 件ごとに約 25 GiB を予約する。実消費は 1 worktree 約 5.6 GB で、既定の 50 GiB では 3 run 目が必ず止まる
  （7 周目で 1 run が空振りした）。同時に回す機能数に応じて `maxResidualWorktreeBytes` を渡す。
  run の実行中にマージする（Step 8）と worktree が 16 個前後まで増え、9 周目は 150 GiB でも予約が上限に当たった
  （実使用は 24 GiB）。
  skill 本体は変えない（共有の upstream skill のため）

  | 同時に回す機能 | `maxResidualWorktreeBytes` |
  |---------------|---------------------------|
  | 1 | 指定しない（既定 50 GiB） |
  | 2 | `107374182400`（100 GiB） |
  | 3 | `214748364800`（200 GiB） |

  ディスクの実空き容量のゲートは別にある。実空きが足りないなら上げても止まるので、`df -h .` で 200 GiB 以上空いていることを先に確かめる
- **run が終わるたびに Step 9 の手順で worktree を片付けてから**、次の run を起動する
- マージは機能をまたいで 1 本ずつ行い、そのたびに他の open な PR の `mergeable` を見る（Step 8）
- **run の終了通知を待たずにマージする**（Step 8「マージ待ち」）。run 側は外でマージされた PR を MERGED と見て
  正常に終える（already-merged 経路）ので、run の実行中にマージしてよい

複数機能を束ねる親を渡すと、implement-issue-tree はルート配下の**全子孫**を再帰取得して実装するため、
別機能の open issue もすべて巻き込まれます（`parallel` は同時実行数であって
対象件数の制限ではありません）。「1 機能を選び、その対象と方針の承認を得る」という
この skill の契約が壊れます。

`implement-issue` ではなく implement-issue-tree を使うのは、worktree 隔離・push 前 review・
CI 監視・fix ループ・`dependsOn` の順序制御を再実装せずに済むためです。

**`autoMerge: false` では全件 `blocked` で終端するのが正常です。** 失敗ではありません
（マージは Step 8 でこの skill が行う設計）。レポートの `blocked` を見て異常と判断しないでください。

(b)(c) は (a) のマージ後にしか着手できません（trait と画面が main に無いため）。run は (a) のマージを 2 通りで検知します。
(a) の PR を監視中なら監視自身が MERGED を見て (a) を完了にし（already-merged 経路）、
(a) が `blocked` で終わった後は、他の子が走っている間は折々に（最短 60 秒間隔・`PREREQ_RECHECK_MIN_MS`）、
実行中の子が 0 件になった時点でもう一度だけ、前提の完了を確かめます（`scripts/implement-issue-tree.js` の
`if (running.size === 0) break` の直前）。それでも未マージなら run は終わります。したがって:

- **(a) を run の実行中に Step 8「マージ待ち」でマージすれば、同じ run のまま (b)(c) へ進みます。**
  (b)(c) も条件を満たした PR から run の実行中にマージし、全子が run の終了前に merged になれば verify-close が
  親も閉じます（10 周目の device-info #1131 は run 1 本で親まで閉じた）。1 機能につき run は 1 回です
- (a) のマージが間に合わず、run が (a) の PR を `blocked` で返して終わったら、(a) をマージしてから
  **同じ `parent` で implement-issue-tree を再実行**します（closed の子は自動でスキップされ、(b)(c) だけが走る）

run の終了通知を待ってマージすると、(a) のマージが必ず間に合わず run が 2 回になり、先に揃った (b)(c) の PR も待たされます。

run が終わった時点で未マージの子が残っていれば（最後の PR を run の終了後にマージした等）、親は open のまま残ります。
**親は追加の run を起動せず、次の手順でこの skill が閉じます**（verify-close の中身は子の closed 確認・
完了条件のチェック・サマリーのコメント・close の gh 操作だけで、追加の run は 1 回で 20 agent 超・
100 万 token 超を使う。8 周目の実測）。

1. `gh api "repos/{owner}/{repo}/issues/${FEATURE}/sub_issues" --jq '[.[]|.state]'` で子がすべて `closed` か確かめる
   （取得に失敗したら閉じない）
2. Step 9 の手順で main を取り込んでから（取り込まないとローカルの JSON は `possible` のまま）、Step 5 の確認
   （対象 OS が `done`・`impl` あり・`--check` 通過）を行う
3. 親本文の完了条件にチェックを付け、マージ済み PR の一覧をコメントしてから `gh issue close ${FEATURE}` する

子の数が 4〜5 本（(b) を iOS / Android に分けた・Windows を分けた）でも、(a) のマージ後に残りが並列に走るので、
1 機能につき run は 1 回、(a) のマージが間に合わなければ 2 回です（競合の解消・Review の不収束で再実行した分は除く）。

**機能 id を指定されたランは、指定された機能だけ**を回します（候補一覧から足さない）。

### Step 4: PR を仕上げる

Step 4〜8 は **子 issue の PR ごと**に行います（1 機能で子の数だけ。3〜5 回）。

implement-issue-tree は CI 通過後の codex-review 指摘を残したまま終わるため、ここを引き取ります。

**CI の pass だけで判断しません。** 未解決レビュースレッドも必ず見ます。

```bash
gh pr checks <N> --json name,bucket --jq '.[]|"\(.bucket)\t\(.name)"'
```

レビュースレッドは **`hasNextPage` が false になるまで全ページ取得**します。先頭 50 件だけを見ると、
解決済みが溜まった PR で 51 件目以降の未解決を取りこぼし、「未解決 0」と誤報告します。

```bash
cursor=""
while :; do
  page=$(gh api graphql -f query='
    query($o:String!,$r:String!,$n:Int!,$c:String){repository(owner:$o,name:$r){pullRequest(number:$n){
      reviewThreads(first:100, after:$c){
        nodes{id isResolved path line comments(first:1){nodes{author{login} body}}}
        pageInfo{hasNextPage endCursor}}}}}' \
    -F o={owner} -F r={repo} -F n=<N> -F c="${cursor}") || { echo "スレッド取得に失敗"; exit 1; }
  # `echo` ではなく `printf '%s'` を使う。レビュー本文に含まれる `\n` を echo が
  # 実際の改行へ展開してしまい、JSON が壊れて jq が parse error になる。
  printf '%s' "${page}" | jq -r '.data.repository.pullRequest.reviewThreads.nodes[]|select(.isResolved==false)'
  # pageInfo はパスを明示する（`..` の再帰探索は他の箇所を拾い得るうえ、式を誤ると
  # 空文字になって「全ページ取得済み」と誤判定する）。取得・解析に失敗したら
  # 完了扱いにせず異常終了する（未解決の取りこぼしを "0 件" と誤報告しないため）。
  info=$(printf '%s' "${page}" | jq -r '.data.repository.pullRequest.reviewThreads.pageInfo
    | .hasNextPage, (.endCursor // "")') || { echo "pageInfo の解析に失敗"; exit 1; }
  has=$(printf '%s\n' "${info}" | sed -n 1p)
  cursor=$(printf '%s\n' "${info}" | sed -n 2p)
  case "${has}" in
    true)  ;;
    false) break ;;
    *)     echo "pageInfo.hasNextPage が想定外: ${has}"; exit 1 ;;
  esac
done
```

指摘は **コードで裏を取ってから** 直します。指摘の前提そのものが誤っていることがあり、
前ラウンドで既に直っていてスレッドだけが残っている場合もあります。

修正 → push → `resolveReviewThread` → CI 再待ち を、CI 全 pass かつ未解決 0 になるまで繰り返します。

**P0・セキュリティ・設計変更を伴うもの・PR の目的の外の作業を求める P1（別の機能の公開入口を足せ、別の issue の範囲の処理を足せ等）・
fix ループが直せず残ったものは人間へ上げて止まります。**
それ以外の P1（修正方針が明確で設計変更を伴わないもの）は裏取りのうえ自己判断で直して構いません。

#### 兄弟 PR の競合

生成物をコミットしなくても、兄弟 PR は共通ファイルで競合します。Android の Java の受け口・Rust 側は機能 crate ごとに
分かれたので、`platforms/android` の `MainActivity.java` と機能 crate の `android.rs` は競合の元になりません。
今の構成で同じ行を触りうるのは次のファイルです（Step 2 の (a) の骨格で減らせるのは同じ機能の分だけ）。

| 兄弟 | 競合しうるファイル |
| --- | --- |
| 同じ機能の別 OS | 機能 crate の `Cargo.toml`（宣言の OS 節・OS 別の依存）・`lib.rs`（Android 限定の再公開）・`driver.rs`（Android の `.on_android_recreate(...)`・Web の wasm32 版 effect）、`Cargo.lock` |
| 機能をまたぐ (a) どうし | `crates/fandhe` の `Cargo.toml`（feature 一覧）・`src/lib.rs`（再公開）・`src/entry/lifecycle.rs`（起動前の登録）、`crates/fandhe-gallery` の `Cargo.toml`（`sync` の一覧）・`src/screens/registry.rs`、`crates/fandhe-core/src/screens/mod.rs`、`Cargo.toml`（workspace の依存を足すとき）、`Cargo.lock` |
| 機能をまたぐ Web の子どうし | `crates/fandhe-web-dom` の `Cargo.toml`・`src/demo.rs`・`web/index.html`、`Cargo.lock` |

1 本マージするたびに、残りの open な PR の `mergeable` を確かめます（`UNKNOWN` は数十秒で確定する）。

`CONFLICTING` になったら **main で手で解かず、その機能の `parent` で implement-issue-tree を再実行**します。

- 再開の条件は、状態ファイルの項目が `blocked`（または `monitoring`）で `pr` と `branch` を持っていること。
  **状態ファイルの項目とその worktree を消さずに**再実行する（消すと再開できず、実装からやり直しになる）
- 再開した監視が競合を見つけると base 取り込みを試み、解けない競合は fix 担当へ回して解消・ビルド・テスト・push まで行う。
  fix の回数（上限 6）を 1〜2 回使う
- base の取り込みは PR ごとに 3 回まで（`baseMergeCount`）。上限に達したら止まる条件に当たる
- 解消の push で codex が PR 全体を見直し、新しい指摘が出ることがある（7 周目の #1235）。fix ループがそのまま引き取る
- **同じ `parent` の run が実行中なら、終わるのを待ってから再実行する**。状態ファイル `_/issue-trees/<parent>.json` に
  多重起動の排他は無く、並行させると書き込みがぶつかる。実行中の run が競合した PR を監視していれば、その run が
  base 取り込みで解くこともある（8 周目の #1260 は待ち時間 約 2h）。待つ間は、その PR を Step 8 の待機スクリプトの
  `KNOWN_CONFLICTING` に入れて回し直す（入れないと同じ `CONFLICTING` がすぐ出て終わる。入れても、run が競合を解いて
  条件を満たせば `READY` は出る）
- **人の判断待ちで止めた子（状態 `failed`）は、再実行で実装から着手し直される**。再実行の前に、その子の本文に
  `dependsOn: #<判断を追うツリー外の open な issue>` を書いて `blocked` で飛ばさせる（本文の「実装しない」等の
  文言は Plan が命令として扱わないため保証にならない）。判断で見送ると決めたら、子は not planned で閉じ、
  後続の調査はツリー外の別 issue にする（open のままだと verify-close が親を閉じない。8 周目の #1253 → #1267）

手で解くのは、再実行が止まる条件に当たったときだけです。その場合は解消後に、対象の全ターゲットで
clippy（ホスト・`aarch64-apple-ios`・`cargo ndk`・Windows・wasm32 のうち触ったもの）と、
Java を触ったら `gradle :app:compileDebugJavaWithJavac` を通してから push します（Gradle は機能 crate の Java を
`cargo fandhe gen` の出力から取り込むため、先に `bash scripts/build/gen-gallery.sh` を実行する）。
宣言・一覧を触ったら「機能 crate の足し方」節の push 前の検査も通します。

### Step 5: 表の更新を確認する

`no` / `n-a` の OS と `approval` 付きの申請待ちセル、`deferred` 付きの保留セル、`parked` 付きの別枠セルは**対象外**です（申請待ち・保留・別枠は `possible` と `approval` / `deferred` / `parked` を保ったまま残す）。`done` になっているべきなのは、**その子 issue の対象 OS** だけです
（(a) なら macos / windows。(a) の PR で ios が `possible` のままなのは正常だが、(b) の PR で ios が
`possible` のままなら実装漏れ）。

マージ前に見るので、**ローカルの作業ツリーではなく PR の head** の JSON を読みます（run の実行中は
ローカルの main に PR の変更が無く、対象 OS も `possible` のままに見える）。

```bash
# PR の head を専用の ref に取る（FETCH_HEAD は複数 ref を取ると先頭の main を指すため使わない）
git fetch -q origin main "+pull/<N>/head:refs/remotes/pr/<N>" || exit 1
head=$(git rev-parse "refs/remotes/pr/<N>") || exit 1

# 各 OS の状態と impl。対象 OS が done か、それ以外が書き換わっていないかを見る
git show "${head}:docs/device/capabilities/<id>.json" | python3 -c "
import json, sys
d = json.load(sys.stdin)
for k, v in d['platforms'].items():
    print(k, v['status'], v.get('impl', '(impl なし)'))
"

# no / n-a のセルが書き換わっていないことを、main との merge-base からの差分で確認する
git diff "$(git merge-base origin/main "${head}")" "${head}" -- docs/device/capabilities/<id>.json
```

SSOT の検査（スキーマ・実装パス・crate の宣言との id の結合。別名の crate は `crate` キーで指し、crate を持たない基盤の機能は `"crate": null`）は、CI の必須チェック「capabilities 対応表の検査」が PR の head で
`node scripts/device/build-capabilities.mjs --check` を実行しています。生成物はコミットしません。

### Step 6: キャプチャを保存する

人間が表を見るだけで「この機能で何ができるか」を掴めるようにするため、Mac の正常系を 1 枚残します。
**Mac 目視と同じときに、Step 7 の確認用 issue で撮ります**（実装の PR では撮らない。目視を待って止めないため）。
目視・キャプチャ・`implStatus` の書き直しを 1 本の小さな PR にまとめ、確認用 issue の Mac の項目に
チェックを付けます。**確認用 issue を閉じるのは、チェックリストの全 OS が済んだときだけ**です
（`dependsOn` でこの issue を待つ子は、閉じた時点で着手されるため）。

- 置き場は `docs/device/captures/<id>.png`。**幅 800px 程度**に抑える（1 枚 50〜150KB が目安。
  100 機能で 5〜15MB に収めるため）
- 型サンプルが動いている画面を撮る。`sips -Z 800 <元> --out docs/device/captures/<id>.png` で縮小できる
- `docs/device/capabilities/<id>.json` に `capture` を足す（値は `captures/<id>.png`）。
  任意フィールドなので、撮れない機能があっても検証は通る

```bash
sips -Z 800 /tmp/shot.png --out docs/device/captures/<id>.png
ls -lh docs/device/captures/<id>.png   # 50〜150KB に収まっているか
node scripts/device/build-capabilities.mjs
```

棚用 HTML にはサムネイルが出て、クリックで原寸を開けます。**画像は base64 埋め込みせず相対参照する**ため
（100 機能で HTML が 10MB を超えるため）、HTML を配る際は `captures/` ディレクトリを添えてください。
md 側はリンクになります。

### Step 7: 人手の確認を実装ツリーの外へ切り出す

**Step 2 で子 issue を起票する前に**、その機能の人手の確認を **1 機能 1 issue** で起票します
（(a) の `implStatus` と、確認待ちの子の `dependsOn` がこの番号を参照するため、先に番号を確定させる）。
親なしで起票し（`device-check-pending` ラベルでまとめる）、
**機能 issue の子にはしません**（子にすると verify-close が確認を待ち、機能のクローズが止まる）。
起票は **1 機能につき open なもの 1 件だけ**です。本文の目印 `<!-- human-check: <id> -->` で open な既存を探し、あれば使い回します
（閉じた後に対象 OS が増えたときは新しく起票する）
（Step 4〜8 は子 PR ごとに繰り返すが、そこでは確認用 issue に PR 番号を書き足すだけ）。

- タイトル: `chore(device): <機能名> の人手の確認（<id>）`、ラベル `device-check-pending`
  （ラベルはリポジトリに先に作っておく。無いと起票が失敗して止まる）
- 本文: 先頭に目印 `<!-- human-check: <id> -->`（スクリプトが足す）。対象 OS（Step 2 で `possible` かつ `approval`・`deferred`・`parked` なしの OS）の分だけ
  チェックリストを持つ
  - [ ] Mac 目視（正常系・失敗系。契約表の 6 類型）とキャプチャ保存（Step 6）
  - [ ] iOS 実機 / [ ] Android 実機 / [ ] Windows 実機
- 各子の PR をマージしたら、確認用 issue に PR 番号を書き足す。(b) モバイルの PR には従来どおり
  `device-check-pending` ラベルを付ける。書き足しは `scripts/device/human-check-add-pr.mjs` で行う
  （本文を手で上書きしない。同じ PR を二度呼んでも行は増えない）

```bash
node scripts/device/human-check-add-pr.mjs "${CHECK}" "${PR}" "(b) iOS、#${CHILD}。実機で見ること" || exit 1
```

確認は `/shoot` の人間束で、open な確認用 issue（`gh issue list --label device-check-pending --state open`）を上から順にまとめて処理します。

起票・使い回し・不足したチェック項目の追記は `scripts/device/human-check-issue.mjs` が行います。何度呼んでも同じ番号を返し、
gh の取得に失敗したら起票せずに止まります。本文ファイルにはチェックリストだけを書きます（目印はスクリプトが足す）。

```bash
node scripts/device/human-check-issue.mjs "${ID}" "${BODY}" --dry-run   # 何をするかだけ見る
n=$(node scripts/device/human-check-issue.mjs "${ID}" "${BODY}") || exit 1   # 標準出力の最終行が番号
```

### Step 8: マージする

**次の 4 条件をすべて満たしたらマージします。** 満たさなければマージせず、止まる条件に従います。

| 条件 | サーバー側の強制 | 確認 |
|------|----------------|------|
| CI にブロッカーなし（fail / pending / cancel が 0 件） | ruleset（required status checks 10 件） | 下記 `checks` |
| 未解決レビュースレッド 0 | ruleset（`required_review_thread_resolution`） | Step 4 のページング手順 |
| P0・セキュリティ・設計変更を伴う指摘・fix ループで直せず残った指摘が出ていない | **なし** | Step 4 の判断 |
| `mergeable == MERGEABLE`（main との競合なし） | なし | 同スクリプト |

条件確認は `scripts/pr/guarded-merge.sh <PR 番号>` で行います。**このスクリプトはマージを実行しません。**
`sha=... checks=... unresolved=... mergeable=...` を出し、条件を満たせば実行すべき
`gh pr merge <番号> -R <repo> --squash --delete-branch --match-head-commit <sha>` を最終行に出します。
すべての確認を同一 head SHA に束縛し、取得失敗は fail-closed で「条件未達」にします。手順は SKILL.md に
二重管理せず、スクリプトを SSOT とします。

マージはその `gh pr merge` を**そのまま直接打ちます**（変数展開・行継続・別オプションを混ぜない）。
`.claude/settings.json` の `PreToolUse` hook がそれを検知し、**origin/main にある** `guarded-merge.sh`
で再検証して、条件未達・`--match-head-commit` の SHA 不一致・許可外のオプション（`--admin` 等）・
`-R` の不一致は deny します。作業ツリーのスクリプトを書き換えても hook 側の判定は変わりません。

#### マージ待ち（run の終了を待たない）

run を起動したら、その run の子 issue 番号で `scripts/device/wait-pr-ready.sh` を **Bash の `run_in_background`** で回します。
子に紐づく open な PR を 60 秒ごとに `guarded-merge.sh` で確かめ、条件を満たした PR（`READY`）・main と競合した PR
（`CONFLICTING`）・チェックが失敗した PR（`FAILED`）が出た時点で 1 行ずつ出して終わります。終わったら通知が来ます。

```bash
scripts/device/wait-pr-ready.sh 1247 1248 1249                 # 機能をまたぐときは全機能の子をまとめて渡す
KNOWN_CONFLICTING="1260" scripts/device/wait-pr-ready.sh 1247 1248 1249  # 報告済みの競合を出し直さない（Step 4）
```

- `READY` が出たら、Step 4 の判断（P0・セキュリティ・設計変更の指摘が出ていないか）と Step 5（表の更新確認）を
  済ませてから、`guarded-merge.sh <PR>` をもう一度実行し、最終行の `gh pr merge` を直接打つ。
  Step 6 のキャプチャと Step 7 の確認用 issue への追記はマージ後でよい
- CI はホスト・Android・Windows（windows-gnu の clippy）をビルドするが、iOS はビルドしない。PR が iOS の cfg を触っていれば、
  マージ前に PR の head を一時 worktree（`git worktree add --detach <W> refs/remotes/pr/<N>`）へ取り、
  その worktree の `scripts/ios/check-lib.sh` で通す（PR head に無い古いブランチは main を取り込んでから）。fix ループが指摘を直した push も iOS は CI で検証されない
- `READY` 直後の `guarded-merge.sh` が一度だけ「条件未達」を返すことがある（10 周目に 3 回。数十秒後の再実行で通った）。
  数十秒おいて `guarded-merge.sh` を再実行する。続けて未達なら、出力の内訳（`checks=` 等）を見て止まる条件に従う
- `CONFLICTING` が出たら Step 4「兄弟 PR の競合」
- `FAILED #<PR> <チェック名>` は現在の head でチェックが fail / cancel（終了 3。pending が残る間は出ない）。
  原因を直して push してから待機を回し直す（直さずに回すと同じ FAILED ですぐ戻る）
- hook が checks の pending（チェックの再実行など）でマージを止めたら、`gh pr checks <PR> --watch` で終わるのを待ってから
  `guarded-merge.sh` をやり直す。deny は安全側の正常動作
- 処理したら同じコマンドで回し直す。**run の終了通知では子を外さない**（run は `blocked` で終わるのが正常で、
  その時点の未マージの PR こそマージ待ちの対象）。マージ・クローズ済みの PR は open でなくなるので自然に外れる。
  子をすべて閉じたら回さない（回していれば TaskStop で止める）。競合を待っていた run が終わったら、その PR を
  `KNOWN_CONFLICTING` から外して回し直す（残すと、run の外で再び競合しても `TIMEOUT` まで気づけない）
- `TIMEOUT`（既定 4 時間）は回し直す。`GH_FAILED` は `gh auth status` を確かめてから回し直す
- **このスクリプトはマージしない。** マージを待機側のコマンドへ書かないこと（hook は Bash で直接打った `gh pr merge` しか検査しない）。
  待機のコマンド文（コメントを含む）に `gh` と `merge` の語を並べて書くと、hook がマージとみなして止める
- run の実行中に外でマージしても、run 側は MERGED を見て merged で終える。fix の push とマージがすれ違うと、
  `--delete-branch` で消えたブランチが origin に作り直されて残ることがある。Step 9 の片付けで
  `git ls-remote origin 'refs/heads/*'` を見て、マージ済み PR のブランチが残っていれば消す

マージは機能をまたいでも 1 本ずつ行います。マージで生じた残りの PR の競合は、回し直した待機スクリプトが
`CONFLICTING` で拾います（Step 4「兄弟 PR の競合」）。共通ファイルに触る範囲が狭い PR（iOS・Windows・macOS の子。
自分の機能 crate だけを触る）から先に入れると、後続の競合が減ります。(a) と Web の子は機能をまたいで共通ファイルを触ります。マージしたら、確認用 issue に PR 番号を書き足します（Step 7）。

#### サーバー側で強制される条件と CODEOWNERS 条件の廃止

main の ruleset（`main-protection`・`enforcement: active`・`bypass_actors` 空）は
required status checks 10 件と `required_review_thread_resolution: true` を**サーバー側で強制**します。
したがって CI と未解決スレッドの 2 条件は、この skill の判定を誤っても GitHub がマージを拒否します。

**サーバーが見ていないのは P0 / P1 の判断だけ**です。ここは skill 側の判断が最後の砦になるため、
迷ったらマージせず人間へ回します。

CODEOWNERS 対象パス（`/Dockerfile`・`/compose.yaml`・`/Makefile`・`/.github/`・`/scripts/pr/`・
`/.claude/settings.json`）を変更した PR を人間へ回す条件は、2026-12-08 のオーナー判断で外しました
（`.github/CODEOWNERS` も削除）。エージェントによる自動開発を優先し、CI・ビルド基盤の変更も
上の 4 条件で自動マージします。PR 内で CI の検査を緩めて green にできるリスクの上昇は受容済みです。

### Step 9: main を最新化して次の機能へ

件数に達していなければ **main を取り込んでから** Step 1 へ戻ります。

```bash
git fetch origin main && git checkout main && git merge --ff-only origin/main
```

再取得しないと、直前にマージした機能がローカルの JSON では `possible` のままに見え、
**同じ機能を重複起票します**。

あわせて、**このループで処理した機能 id を保持**します。main 再取得だけでは足りません。
`.github/` ガード等でマージを見送った機能は main 上で `possible` のまま残るため、
Step 1 が毎周回そのまま再選択してしまいます。

| 記録 | 意味 | 次周回の扱い |
|------|------|------------|
| 完了 | マージ済み | main 再取得で `possible` が消えるため自然に候補外 |
| 見送り | `.github/` ガード等でマージしなかった | **id を保持して候補から除外**し、報告に残す |
| 失敗 | 止まる条件に当たった | ループ自体を終了する |

Step 1 の候補一覧から、保持した「見送り」id を除いて次の対象を選びます。

#### 終わった run の worktree を片付ける

implement-issue-tree は、`blocked` で終わった項目の worktree を残します。この skill が外でマージして issue が
closed になると、次の run はその項目を `skipped` にして状態を更新しないため、worktree は誰も消さずに残り続けます
（7 周目は 3 run で 35 GiB を超え、容量ゲートに当たった）。**完了通知が来た run の worktree** を次の条件で消します。

- 対象は `.claude/worktrees/<その run の Run ID>-*` だけ。実行中の run・手で作った worktree は触らない
- 状態ファイルに記録された worktree で、その issue が open なら残す（再実行で監視を再開するときに使う）
- `--force` を付けない。未コミットの変更がある worktree は削除に失敗して残る
- 状態ファイルを読めない・issue の状態が取れないときは残す（取得失敗を「記録なし」や closed と取り違えない）

```bash
RUN="wf_xxxxxxxx-xxx"   # 完了通知が来た run の Run ID
# グロブを使わず find で列挙する。zsh はグロブの一致が無いと `no matches found` で止まり、
# nullglob を付けると状態ファイルのグロブまで空になって jq が標準入力を待ったまま止まる
states=$(find _/issue-trees -maxdepth 1 -type f -name '[0-9]*.json') || states=""
find .claude/worktrees -maxdepth 1 -type d -name "${RUN}-*" | while IFS= read -r w; do
  # 状態ファイルが無い・読めなければ残す（jq の失敗を「記録なし」と取り違えて消さない）
  [ -n "${states}" ] || { echo "keep ${w}（状態ファイルが無い）"; continue; }
  n=$(printf '%s\n' "${states}" | xargs jq -r --arg p "${PWD}/${w}" \
    '.items|to_entries[]|select(.value.worktree==$p)|.key') \
    || { echo "keep ${w}（状態ファイルを読めない）"; continue; }
  n=$(printf '%s\n' "${n}" | sed -n 1p)
  if [ -n "${n}" ]; then
    st=$(gh issue view "${n}" --json state --jq .state </dev/null) || { echo "keep ${w}（#${n} の状態を取れない）"; continue; }
    [ "${st}" = OPEN ] && { echo "keep ${w}（#${n} は open）"; continue; }
  fi
  git worktree remove -- "${w}" </dev/null && echo "removed ${w}"
done
du -sh .claude/worktrees
```

### Step 10: 指摘を契約表へ還流する

ループ終了時に、その周の PR に付いた ai-review（codex・antigravity）の指摘を
`docs/architecture/device-bridge-contracts.md` の類型へ当てはめます。

契約表に無い類型、または同じ類型が 2 機能以上で再発したものがあれば、契約表を更新する PR を出します
（レビュー基準として ai-review が読む文書なので、人間が確認してマージします）。

## 報告の形式

ループ終了時、次を一覧で出します。

```markdown
## 回した機能（N 件）

| 機能 | 子 | issue | PR | 所要 | 状態 |
|------|----|-------|----|------|------|
| tts | (a) コア+デスクトップ | #863 | #866 | 1h40m | マージ済み |
| tts | (b) モバイル | #864 | #867 | 2h10m | マージ済み |
| tts | (c) Web | #865 | #868 | 0h50m | マージ済み |
| file-picker | (a) | #869 | #870 | — | **止まった: P1 指摘 2 件** |

所要は PR の作成からマージまで（大きさの目安は `docs/operations/pr-size.md`。継続して超えるレイヤは Step 2 の分割を見直す）。

## 止まった理由

（止まった条件と、人間に判断してほしいこと）

## 人手の確認に溜まったもの（`device-check-pending` の open issue）

| 確認用 issue | 機能 | 必要な確認 |
|-------------|------|-----------|
| #870 | tts | Mac 目視・キャプチャ / iPhone・Android で音が出るか |

## 対応表の現在地

できている N / 全 M 機能（`node scripts/device/build-capabilities.mjs` の集計）

契約表への還流: あり（PR #N）/ なし
```

所要時間は次で取ります。

```bash
gh pr view <N> --json createdAt,mergedAt --jq '[.createdAt,.mergedAt]|map(fromdate)|(.[1]-.[0])/60|floor|"\(./60|floor)h\(.%60)m"'
```

## 実装時に必ず伝えること

implement-issue-tree へ渡す issue・指示には、契約表 `docs/architecture/device-bridge-contracts.md`
を参照させます（失敗系テスト・Mac 目視・FFI 対称性・文書化した契約の遵守は契約表側にある）。
置き場・登録・検査は「機能 crate の足し方」節と `docs/architecture/capability-crate-contract.md` を参照させます
（旧構造の `fandhe-device` の trait・`fandhe-egui-proxy`・`MainActivity` への追記を前提にした指示を書かない）。
iOS のアプリ拡張（Widget Extension・Share Extension 等）が要る OS の子 issue には、「機能 crate の足し方」節の
「iOS のアプリ拡張を持つ機能」を参照させます（App Group の ID・表示名・組んで確かめる手順）。

## よくある失敗

| 問題 | 回避策 |
|------|--------|
| `autoMerge: false` の `blocked` を失敗と誤認する | implement-issue-tree 側はマージしない設計。マージは Step 8 でこの skill が行う |
| run の終了通知を待ってからマージする | 先に条件を満たした PR が 12〜54 分待たされ、その間に兄弟 PR との競合が増える（8 周目。#1260 は 3h48m）。Step 8「マージ待ち」で条件を満たした時点でマージする |
| CI が全 pass なのでマージ可能と判断する | 未解決レビュースレッドを GraphQL で必ず併せて確認する |
| codex の指摘を鵜呑みにして直す | 指摘の前提をコードで裏取りする。既に直っていてスレッドが残っているだけのことがある |
| 生成物（`capabilities.md` / `.html`）をコミットする | 生成物は git に入れない（`.gitignore`）。SSOT は `capabilities/<id>.json` だけ |
| 生成物をコミットしないので兄弟 PR は競合しないと考える | 共通ファイル（同じ機能では機能 crate の `Cargo.toml`・`lib.rs`・`driver.rs`、機能をまたぐと `crates/fandhe` の feature 一覧・カタログの `registry.rs`・`fandhe-web-dom` のマウント、どちらも `Cargo.lock`）で競合する。一覧は Step 4「兄弟 PR の競合」。(a) で骨格を先に置き（Step 2）、残った競合は再実行で解かせる（Step 4） |
| 競合した PR の状態ファイル項目を消して再実行する | 再開できず実装からやり直しになる。`pr` と `branch` を持つ項目は残す（Step 4） |
| 終わった run の worktree を放置して次の run を起動する | 容量ゲートで新規着手が止まる。Step 9 の手順で片付けてから起動する |
| 再実行が `state-unverified` で全件空振りする | 状態ファイルの項目の照合（読み込み時のハッシュ）が 2 巡しても合わなかった。7 周目は、容量ゲートで止まった run が長い note 付きで書いた未着手項目が原因だった。`cp` で控えを取り、**`pr` が 0 か無く・`branch` が空で・worktree の実体が無い項目だけ** `jq 'del(.items["<n>"])'` で消して再実行する。ファイル全体の照合が合わないと言われた場合（implement-issue-tree は `mv <file> <file>.aside` を指示する）は、退避すると open な PR を持つ項目の記録も失われるため、止めて人間へ報告する |
| 正常系だけ確認して完了にする | 失敗系（OS 機能が使えないとき）を確認しないと、嘘の成功を返す実装が通る |
| 人手の確認（Mac 目視・実機）を待って PR を止める | 完了条件に含めない。Step 7 の確認用 issue（`device-check-pending` ラベル）に溜め、まとめる前に `/shoot` で処理する。確認用 issue を機能 issue の子にしない |
| OS 単位で issue を切る | 機能単位の縦串（1 機能 = 1 issue ツリー）で切る。OS 単位だと iOS だけ進む |
| 5 OS を 1 PR に詰める | diff が 20 ファイル超になり codex 指摘が積まれる（#860 は 23 ファイル・5 件）。レイヤ（コア+デスクトップ / モバイル / Web）で子 issue に割り、1 PR を `docs/operations/pr-size.md` の目安に収める |
| (b)(c) を (a) のマージ前に走らせる | trait と画面が main に無く実装できない。run の実行中に (a) を Step 8 でマージすれば同じ run が (b)(c) へ進む。run が終わっていれば同じ `parent` で implement-issue-tree を再実行する |
| 最後の子 PR をマージして機能を完了扱いにする | 親（verify-close）は全子の完了を待つので open のまま残る。Step 3 の手順（子の closed 確認 → Step 5 の確認 → チェックとコメント → `gh issue close`）で親を閉じる |
| P0・セキュリティ・設計変更を伴う指摘・PR の目的の外の作業を求める P1 を自己判断で処理する | 人間へ上げて止まる。目的の外の作業を PR の中で作ると、足したコードに次の巡で P1 が続く（#1343 では、目的の外を求める P1 4 件に応えて足したコードに P1 が 10 件続いた）。それ以外の P1 は裏取りのうえ直してよい |
| `parent` に複数機能を束ねる親を渡す | 配下の全子孫が実装対象になる。Step 2 で起票した機能 issue（親）の番号を渡す |
| `no` / `n-a` の OS まで `done` にする | 対象は着手時に `possible` だった OS だけ。非対応 OS の実装を試みない |
| レビュースレッドを先頭 50 件だけ見る | `hasNextPage` が false になるまで全ページ取る。解決済みが溜まると未解決を取りこぼす |
| キャプチャを原寸のまま入れる | 幅 800px・50〜150KB に抑える。100 機能でリポジトリが肥大する |
| `gh pr checks` の `skipping` を失敗として扱う | `bucket` は pass / fail / pending / skipping / cancel。skipping まで数えると skipped のチェックがある PR で件数が 0 にならず永久にマージへ到達しない。ブロッカーは fail / pending / cancel のみ |
| ガード・前提条件をそれが守るコマンドより後に書く | **skill の手順は書いた順に実行される。** ガードは前に置き、できれば分岐の中へ入れて到達不能にする。後ろに置くと、ガードが唯一の強制点の場合に素通りする |
| 1 周したら main を取り込まずに次の対象を選ぶ | 直前にマージした機能がローカルでは `possible` のままで重複起票する |
| 見送った機能を候補から外さない | 止まる条件等で見送った機能は main 上でも `possible` のまま。id を保持して除外しないと毎周回再選択される |
| ガードが迂回できる形で書く | ガードは (a) **守る対象を漏れなく列挙する** — 設定ファイル（CODEOWNERS 等）から動的に読み、解釈できない入力は fail-closed で「対象」へ倒す。(b) **確認時点の状態に束縛する** — 確認とコマンド実行の間に状態が変わる余地を残さない（head SHA を固定し `--match-head-commit` へ渡す）。(c) **判断材料が PR 側で改変されうるなら base 側から取る** — CODEOWNERS を PR の作業ツリーから読むと、PR がそれを空にしてガードを緩められる。`git show <固定した base の SHA>:<path>` で取り、取得できなければ停止する。変更ファイル一覧も同様に固定 SHA 間の `git diff` から取る。ただし取り方も正確に: **`git diff -z --no-renames` を使い、事前に base を fetch する** — `--name-only` はシェル経由で非 ASCII パスを引用符付きで出し、リネームは移動先しか返さず、古い remote-tracking ref は merge-base をずらす（`gh pr view --json files` は cli が `files(first:100)` 固定で 101 件目以降を落とすため使わない） |
| `priority` の無い機能へ勝手に着手する | 後回し判断済みの候補外。着手するならまず `priority` を付け、その判断を対応表に残す |
| スニペットを実行せずに SKILL.md へ載せる | 三点リーダの誤記や `echo` による JSON 破壊が混入し、読んだ側は失敗に気づけないまま先へ進む。載せる前に実データで走らせて確認する |

## 関連

- `implement-issue-tree` — 実装の実行機構（この skill が呼び出す）
- `create-issue` — issue 起票の規約
- `/shoot` — `device-check-pending` ラベルに溜めた人手の確認をまとめて処理する

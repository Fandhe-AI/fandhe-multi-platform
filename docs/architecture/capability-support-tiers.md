# 機能と OS ごとの対応水準（段階）

状態: 実装済み（#1719）。生成と検査は `scripts/device/build-capabilities.mjs`、試験は同じ場所の `build-capabilities.test.mjs`。
対応: REQ-21 / TASK-21.6、Issue #1220（段階）・#1221（保証）。上位の方針は `consumer-app-structure.md` の 6.2 節。

## 1. 目的

対応表の「できている」には、実機で確かめたものと、実装しただけのものが混ざっています。
利用者が機能を選ぶときにこの差が見えるよう、機能と OS の組み合わせ（以下、セル）ごとに段階を付けます。

段階は対応表（`docs/device/capabilities/*.json`）と CI の検査範囲から生成します。JSON に段階を手で書く欄は作りません。
手で書くと、実機確認や CI の範囲が変わったときに段階だけが古いまま残るためです。

## 2. 段階

| 段階 | 意味 | 条件 |
| --- | --- | --- |
| Tier 1 | 実機確認済みで、CI でも検査している | 実装済み・実機確認の記録あり・CI 検査あり・実験的の指定なし |
| Tier 2 | 実装済みだが、実機確認はまだ | 実装済み・実機確認の記録なし・CI 検査あり・実験的の指定なし |
| Tier 3 | 実験的 | 実装済みで、実験的の指定があるか、CI 検査がない |
| 段階なし | 未対応 | 実装していない（`done` 以外） |

段階が示すのは、確かめた範囲です。段階ごとの保証は次のとおりです（#1221）。

| 段階 | 保証 |
| --- | --- |
| Tier 1 | 公式に保証する。不具合は直す |
| Tier 2 | 不具合の報告は受け付ける。直す約束はしない |
| Tier 3 | 保証しない（実験的） |

公式に保証するのは Tier 1 だけです。確かめた範囲を超えて約束しないためです。
Tier 2 は実機で確かめていないので、報告で不具合の所在を知るところまでを受け持ちます。
サポート期間と版ごとの約束は本書では決めません。版と互換性は `versioning-policy.md` が扱います（#1224）。

## 3. 判定に使う欄

| 入力 | 置き場所 | 読み方 |
| --- | --- | --- |
| 実装済み | セルの `status` | `done` のときだけ実装済み |
| 実機確認の記録 | セルの `verified` | `true` のときだけ記録あり。欄が無い・`true` 以外は記録なし |
| 実験的の指定 | セルの `experimental`（新設） | 空でない文字列（理由）があれば指定あり |
| CI 検査 | CI の検査範囲（§5） | その OS の CI のジョブが、セルの実装をコンパイルしているか |

`verified` の意味は `_meta.json` の `verifiedDefinitions` に従います。実機は、Web では実ブラウザです。
シミュレータ・エミュレータでの確認は実機確認に数えません。

`experimental` は、実装はあるが利用者に勧められないセルに付けます。例: 実機で見つかった不具合が直っていない、
OS の提供状況が不安定。`approval`・`deferred`・`parked` と同じく理由を文字列で書き、`status=done` のセルにだけ書けます
（それらは `possible` のセル用で、`experimental` と同時には付きません）。

## 4. 判定の順

上から順に見て、最初に当てはまった段階に決めます。

1. `status` が `done` でない → 段階なし
2. `experimental` がある → Tier 3
3. CI 検査がない → Tier 3
4. `verified` が `true` → Tier 1
5. それ以外 → Tier 2

実機で確かめていても CI 検査のないセルは Tier 3 です。回帰を止める仕組みが無いと、確認した時点の動作を保てないためです。

## 5. CI の検査範囲

CI 検査は、そのセルの OS の target 向けに、CI がセルの実装を `-D warnings` でコンパイルしていることを指します。
CI が見るのはコンパイルと警告までで、端末での動作は見ません。動作は `verified` が受け持ちます。
ホストでの `cargo test`（契約の試験）は OS を問わず走るため、OS ごとの判定には数えません。

現在の範囲（`.github/workflows/ci.yml`）:

| OS | ジョブ | 範囲 |
| --- | --- | --- |
| iOS | `cargo clippy (apple)` | workspace 全体を `aarch64-apple-ios` 向けに clippy（build script が ObjC もコンパイルする） |
| Android | `android クロスビルド` | workspace 全体を `cargo ndk` の arm64-v8a 向けに clippy。機能 crate の Java は `.aab` の生成でコンパイルする |
| macOS | `cargo clippy (apple)` | workspace 全体を macOS ホスト向けに clippy |
| Windows | `cargo clippy` | workspace 全体を `x86_64-pc-windows-gnu` 向けに clippy |
| Web | `cargo clippy` | `fandhe-web-dom` とその依存だけを `wasm32-unknown-unknown` 向けに clippy |

Web は workspace 全体を見ていません。`fandhe-web-dom` の依存に入らない crate の Web 実装は、CI 検査なしです。

生成は次を守ります。

- 範囲は生成スクリプトの 1 か所（`CI_SCOPE`）に持つ。OS ごとに、ジョブとそのジョブにそろうべきコマンドを書く
- `ci.yml` に該当のコマンドが見つからない OS は、すべてのセルを CI 検査なしにする
- 結合先の crate を持たない機能（`crate: null` の基盤）は、セルの `impl` に書いたパスから実装の crate を読み取る。
  書かれた crate がすべて範囲に入るセルだけを CI 検査ありにする
- セルの実装を持つ crate が範囲に入るか判定できないときは、CI 検査なしにする。
  `impl` にパスが無い基盤のセルや、`crates/` の外のコードを含む基盤のセルはこれに当たる

どれも、判定できないときに Tier 1・2 へ上げないためです。

## 6. 守ること

- `verified` が `true` でないセルは Tier 1 にならない
- CI 検査のないセルは Tier 1・2 にならない
- `done` でないセルは段階を持たない
- 段階は生成のたびに出し直し、JSON にも生成物の git 管理にも残さない（生成物は従来どおり git 管理外）

最初の 2 つは #1719 のテストで確かめます。

## 7. やらないこと

- サポート期間と版ごとの約束。版と互換性は `versioning-policy.md`（#1224）が扱います
- 実機確認の自動化。実機確認は従来どおり人が行い、`verified` に記録します
- ブラウザごとの段階。Web は 1 セルで扱い、確かめたブラウザは `note`・`safari` 欄に書きます
- 実機確認の鮮度。作り替えたあとに確認し直したかは段階に反映しません

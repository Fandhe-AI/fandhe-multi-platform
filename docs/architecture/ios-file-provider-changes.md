# iOS の file-provider の変更の返し方（拡張 → ファイルアプリ）

- 対応: Issue #2135（画面から消した書類がファイルアプリに残る。実装は別 PR）
- 対象: `fandhe-cap-file-provider` の拡張 `ios/provider/FandheFileProvider.swift` の変更列挙
  （`enumerateChanges`・`currentSyncAnchor`）と、OS に項目を渡す操作（一覧の列挙・作成）
- 上位の決まり: `crates/fandhe-cap-file-provider/src/contract.rs` の契約（「iOS」節）と
  [device-bridge-contracts.md](device-bridge-contracts.md)。この文書は、拡張が OS へ変更を返す手順を足す

## 1. 困りごと

拡張は書類の写しを持たず、毎回フォルダを読む。変更列挙で「前の anchor のときに何があったか」が分からないため、
今は一覧の指紋が変わると `syncAnchorExpired` を返して OS に取り込み直させている。取り込み直しでは、
端末に中身の写しがある書類が消えずに残る。OS へ消えた書類を知らせる手順は
`didDeleteItems(withIdentifiers:)`（[Apple のドキュメント][did-delete]）で、知らない ID を渡しても何も起きない
（SDK の `NSFileProviderEnumerating.h`「No-op if the item was unknown」）。

## 2. 変更の正は working set の列挙

複製型（`NSFileProviderReplicatedExtension`）では、OS へ変更を届ける経路は working set の列挙器 1 つとする。
ルートの列挙器の変更列挙は補助で、取りこぼしても working set の列挙で揃う。根拠は SDK のヘッダの 2 か所。

- `NSFileProviderManager.h`（`signalEnumeratorForContainerItemIdentifier:`）: 複製型では working set だけを
  通知し、ほかの ID は無視される。working set の変更は OS が画面へ自動で反映する
  （「only call this method with NSFileProviderWorkingSetContainerItemIdentifier. Other container identifiers are
  ignored. The system will automatically propagate working set changes to the UI」）
- `NSFileProviderReplicatedExtension.h`（working set の節）: working set の消費者は 1 つで、同時に 2 つの列挙は無く、
  前にしか進まない。変更は最後に尋ねた anchor か最後に返した anchor からしか尋ねない
  （「a single consumer for the working set ... will always do forward progress: the system will only ask for
  changes from the last requested sync anchor or the last returned sync anchor」）。同じ節に、working set の
  anchor の期限切れは OS が知る全項目の高価な走査になる、ともある

## 3. 形: 渡した ID の記録

拡張は、OS に渡した書類の ID を共有コンテナ直下の `file-provider-known`（拡張だけが読み書きする。
`file-provider/` の外なので本体の一覧には出ない）に記録する。1 行 1 項目で、行は 3 種類。

- `<id>`: OS に渡した、消えたと分かっていない ID（渡した順）
- `-<n>:<id>`: 変更列挙で消えたと分かった ID。`n` は見つけた変更列挙の通し番号（1 回の変更列挙で 1 つ進む）
- `=<n>`: 間引いた通し番号の最大（無ければ 0。下の「間引き」）

記録の最新番号は、`-<n>` と `=<n>` の `n` の最大（無ければ 0）。

- **記録する時**: OS へ項目を渡す前。一覧の列挙（ルート・working set）と変更列挙は今の全書類の ID、
  作成は新しい ID を足す。OS が ID を知る経路はこの 3 つだけで、ほかの操作（項目の取得・中身の取り出し・
  書き換え）は OS が既に知る ID しか受けない
- **消えた ID は戻らない**: 一覧から消えた ID が同じ ID で一覧に戻る経路は無い。記録も `-<n>:<id>` を `<id>` に戻さない
  （戻すなら、どの列挙器へ削除を渡し済みかを番号で見て、削除と再登場を同じ変更列挙で返さない形が要る）。
  経路が無いのは次の 3 つによる
  - 作成: 拡張・本体とも新しい ID を `mkdir`（本体は `create_dir`）で作る。既にある ID は使わない
  - 書き換え: フォルダ直下の一時ファイルと書類のファイルを `renamex_np(RENAME_SWAP)` で入れ替える。書類のファイルが
    無ければ（消えた・ファイルを消した後でサブフォルダを消す前）`ENOENT` で失敗し、作り直さない。`rename` は
    作り直すので使わない（削除と重なると、消えた扱いにした ID の書類が戻る）
  - 更新日時: 書類のファイルの属性だけを変える。ファイルが無ければ失敗する
- **anchor**: 番号（8 バイト。変更列挙の終わりでは記録の最新番号）と一覧の指紋（ID・サイズ・更新時刻の SHA-256）をつないだもの。
  形の違う anchor（この形より前の拡張が返した指紋だけの anchor を含む）は番号 0・指紋なしとして読む
- **今の anchor**（`currentSyncAnchor`）: 番号は最新番号でなく `=<n>` の `n`（無ければ 0）。最新番号にすると、
  ほかの列挙器の変更列挙が記録しただけでこの列挙器へまだ返していない削除を飛ばす
- **変更列挙**（anchor の番号を `a` とする）
  - `a` が記録の最新番号より大きい、または `=<n>` より小さいときは `syncAnchorExpired` で終える
    （記録が失われた・返すべき削除を間引いた）。記録は変えない
  - それ以外は、記録の `<id>` のうち今の一覧に無いものを新しい番号の `-<n>:<id>` へ移し、
    番号が `a` より大きい `-<n>:<id>` を `didDeleteItems` で返す
  - 指紋が anchor のものと違えば、今の全書類を `didUpdateItems` で返す（OS が版を見て要るものだけ取り込む）
  - working set の列挙器のときだけ、番号が `a` 以下の `-<n>:<id>` を間引く（§4）。ルートの列挙器では間引かない
  - 今の最新番号と指紋の anchor で終える。何も変わっていなければ同じ anchor になる
- 本体（Rust）は記録に触れない。本体が消した書類も、通知（`signalEnumerator(.workingSet)`）の後の
  変更列挙で記録との差分として返る

## 4. 間引き・共有・失敗

| 項目 | 決まり |
| --- | --- |
| 間引き | working set の列挙器が anchor `a` から変更を尋ねたときだけ、番号が `a` 以下の `-<n>:<id>` を消し、`=<n>` を `a` にする。`a` は working set の唯一の消費者が受け取った anchor で、消費者は `a` より前へ戻らない（§2）ので、消した行を working set へ返す時はもう来ない。件数の上限は設けない |
| 列挙器の間 | ルートと working set の列挙器が同じ記録を使う。ルートの古い anchor が間引き済みの番号を指せば `syncAnchorExpired` を返し、OS に取り込み直させる。ルートは補助なので、そこで写しが残っても working set の列挙が消えた書類を返している |
| 排他・書き換え | 読みから書きまでを専用のロックファイル `file-provider-known.lock` の `flock` の中で行う。一覧（フォルダ）の読みもこの中で行う（外で読むと、読んだ後に作成が足した ID を消えた扱いにする）。記録は一時ファイルに書いて `rename` で置き換える（途中で止まっても前の記録が残る）。拡張のスレッド間・プロセス間で行を失わない |
| 記録の失敗 | 読めない・書けないときは、その列挙（一覧・変更）・作成を失敗にする（列挙は OS が後で尋ね直す。作成は作った書類を消してから失敗を返す）。記録の無い ID を OS に渡さない |
| 形式の外 | 3 種類の形を通らない行（ID の規則〔英数字・64 文字まで〕・番号の 10 進）は読み飛ばす。記録の行はパスに使わない |

working set が `syncAnchorExpired` を受けるのは、記録が失われたときだけ（番号が戻る）。

### 件数の上限を設けない理由

working set の変更列挙は、拡張が `signalEnumerator(.workingSet)` を呼んだ後に来る（SDK の `NSFileProviderManager.h`
「The system enumerates the working set after the extension calls 'signalEnumeratorForContainerItemIdentifier'」）。
本体は置く・消すのたびに通知するが、拡張は OS からの作成・削除・書き換えでは通知しない。本体が置く・消すをしない間は、
working set の変更列挙が来ず、間引きも起きない状態が続きうる。

それでも記録は次の数で抑えられる。

- 1 つの ID は記録に高々 1 行。`Known.add` は live と消えた ID の既出を足さず、消えた ID は一覧に戻らない（§3）
- 行数は「今の書類の数」と「working set が最後に変更を尋ねた anchor より後に消えた書類の数」の和（と `=<n>` の 1 行）を
  超えない。それより前に消えた書類の行は、その変更列挙が間引いている
- 変更列挙はどのみち今の一覧（書類の数に比例）を読む。記録を読む量は、それに消えた書類の数を足した程度

上限の 2 案はどちらも採らない。

- 消えた ID の行数に上限を決めて古い行を間引く: working set の anchor が間引き済みを指すと `syncAnchorExpired` になり、
  OS が知る全項目の高価な走査になる（§2）。行を減らす代わりに、working set の取り込み直しを起こす
- ルートと working set が受け取った番号の小さい方までを間引く: 今より間引く量が減るだけで、行は減らない
  （ルートの古い anchor が取り込み直しになるのを避ける案で、増え方の対策にならない）

## 5. 守らない範囲

- この形より前の拡張が OS に渡したまま消えた書類（記録に無い）。アプリを消すとドメインごと消える
- 変更列挙ごとに今の全書類を返す量（一覧の件数に比例する）。書類の件数に上限は設けない
- working set の変更列挙が来ない間に増える、消えた ID の行（上の「件数の上限を設けない理由」）
- 記録が失われたときに OS が持ち続ける写し（取り込み直しになる）
- 消えた書類の反映が、通知から OS の変更列挙までの間に遅れること（`contract.rs` の「守らない」と同じ）

## 6. 試験

`crates/fandhe-cap-file-provider/tests/ios_provider.rs` が、拡張の Swift と `tests/provider_changes.swift` を
macOS でコンパイルして変更列挙を確かめる（実機は要らない）。`cfg(target_os = "macos")` なので、PR の CI
（ubuntu）では走らず、main への push の `cargo clippy (apple)` ジョブ（macOS）で回る。

- 回す契機: 拡張 `ios/provider/FandheFileProvider.swift`・試験の Swift・この文書の決まりを変える PR は、push の前に手元の macOS で回す
- 手順: `cargo test -p fandhe-cap-file-provider --test ios_provider`（Xcode の `xcrun swiftc` を使う）

[did-delete]: https://developer.apple.com/documentation/fileprovider/nsfileproviderchangeobserver/diddeleteitems(withidentifiers:)

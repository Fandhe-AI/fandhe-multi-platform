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

## 2. 形: 渡した ID の記録

拡張は、OS に渡した書類の ID を共有コンテナ直下の `file-provider-known`（拡張だけが読み書きする。
`file-provider/` の外なので本体の一覧には出ない）に記録する。1 行 1 ID、渡した順。

- **記録する時**: OS へ項目を渡す前。一覧の列挙（ルート・working set）と変更列挙は今の全書類の ID、
  作成は新しい ID を足す。OS が ID を知る経路はこの 3 つだけで、ほかの操作（項目の取得・中身の取り出し・
  書き換え）は OS が既に知る ID しか受けない
- **変更列挙**: 渡された anchor に依らず、次を返して今の指紋の anchor で終える
  - 記録にあって今の一覧に無い ID を `didDeleteItems` で返す
  - anchor が今の指紋と違えば、今の全書類を `didUpdateItems` で返す（OS が版を見て要るものだけ取り込む）
  - anchor が今の指紋と同じで、消えた ID も無ければ、何も返さず同じ anchor で終える
- **anchor**: 今と同じ一覧の指紋（ID・サイズ・更新時刻の SHA-256）。anchor ごとの一覧は覚えない
- **`syncAnchorExpired` は返さない**: どの anchor から尋ねられても、消えた書類は記録との差分で返せる。
  古い anchor の一覧が無くなって取り込み直しへ戻る、という経路が無い
- 本体（Rust）は記録に触れない。本体が消した書類も、通知（`signalEnumerator(.workingSet)`）の後の
  変更列挙で記録との差分として返る

## 3. 世代・共有・失敗

| 項目 | 決まり |
| --- | --- |
| 保持する量 | 今ある書類の ID は消さない。消えた ID は新しい順に 1024 件まで残し、それより古いものを間引く |
| 列挙器の間 | ルートと working set の列挙器が同じ記録を使う。記録は追記と間引きだけで、どちらの列挙も相手の結果を変えない（消えた ID は間引くまで毎回返す） |
| 排他 | 記録の読み書き（追記・間引き）は記録ファイルの `flock` の中で行う。拡張のスレッド間・プロセス間で行を失わない |
| 記録の失敗 | 読めない・書けないときは、その列挙（一覧・変更）・作成を失敗にする（列挙は OS が後で尋ね直す。作成は作った書類を消してから失敗を返す）。記録の無い ID を OS に渡さない |
| 形式の外 | ID の規則（英数字・64 文字まで）を通らない行は読み飛ばす。記録の行はパスに使わない |

間引かれた ID を OS がまだ持ち続けるのは、その書類が消えてから 1024 件の削除が起きる間に、一度も変更列挙が
無かったときだけ。

## 4. 守らない範囲

- この形より前の拡張が OS に渡したまま消えた書類（記録に無い）。アプリを消すとドメインごと消える
- 変更列挙ごとに今の全書類を返す量（一覧の件数に比例する）。書類の件数に上限は設けない
- 消えた書類の反映が、通知から OS の変更列挙までの間に遅れること（`contract.rs` の「守らない」と同じ）

[did-delete]: https://developer.apple.com/documentation/fileprovider/nsfileproviderchangeobserver/diddeleteitems(withidentifiers:)

# iOS の App Attest の鍵の扱い（1 度だけ attestation、以後は assertion）

- 対応: Issue #1218 の app-attest（iOS の保留の再開）。実装は 9 節の 4 本
- 対象: `fandhe-cap-app-attest` の iOS 経路（`src/ios.rs`・`src/ios_key.rs`・`ios/*.m`）と、
  契約の型（`contract.rs`）・effect ドライバ（`driver.rs`）・画面（`fandhe-core` の `app_attest_show`）
- 上位の決まり: `crates/fandhe-cap-app-attest/src/contract.rs` の契約（嘘の成功の禁止・期限は Rust のドライバ・
  秘密値）と [device-bridge-contracts.md](device-bridge-contracts.md)。この文書は、要求より長く生きる鍵
  （プロセスをまたいで残り、消す API が無い）の持ち方と状態遷移を足す

## 1. 前提（Apple の文書で確かめたこと）

| 事実 | 根拠 |
| --- | --- |
| 鍵は `generateKey` で Secure Enclave に作る。keyId を失うと鍵は二度と使えず、後から keyId を得る方法も無い。永続の置き場（ファイル等）に記録する | [generateKey][gen]・[Establishing your app's integrity][est] |
| 鍵を消す API は無い（`DCAppAttestService` の操作は `isSupported`・`generateKey`・`attestKey`・`generateAssertion` だけ） | [DCAppAttestService][svc] |
| attest 済みの鍵へ `attestKey` を呼ぶと `invalidKey`。attest していない鍵へ `generateAssertion` を呼んでも `invalidKey` | [DCError.invalidKey][invalid] |
| `attestKey` が `serverUnavailable` なら、同じ鍵・同じ `clientDataHash` で後で再試行する。それ以外の失敗は keyId を捨て、次に試すときに新しい鍵を作る | [attestKey][attest]・[DCError.serverUnavailable][unavail]・[est] |
| サーバーが attestation を検証できなければ keyId を捨てる。検証できたら keyId を残し、以後は assertion を作る。assertion の回数に制限は無い | [attestKey][attest]・[est] |
| 鍵はアプリの更新では残るが、再インストール・端末の移行・バックアップからの復元では残らない。新しい鍵を作るのはこれらと利用者の追加のときに限り、端末上の鍵の数を少なく保つ | [est] |
| 利用者アカウントごとに別の鍵を作ることが推奨（1 つの鍵を複数の利用者で使い回さない） | [generateKey][gen]・[est] |
| `attestKey` は Apple のサーバーへ通信し、流量の制限がある。通常は利用者・端末ごとに 1 回 | [Preparing to use the App Attest service][prep] |
| Mac では `isSupported` が `false`（[isSupported][sup]）。拡張で使えるのは、[isSupported][sup] では watchOS 9 以上の拡張だけ、[est] では action・extensible SSO・watchOS の拡張で、2 つの文書の記述が揃っていない（どちらにしても本範囲は本体アプリだけ） | [isSupported][sup]・[est] |
| 端末内の検証結果は改ざんされたアプリが偽れるため、attestation・assertion はサーバーで検証する | [attestKey][attest]・[Validating apps that connect to your server][val] |

[svc]: https://developer.apple.com/documentation/devicecheck/dcappattestservice
[gen]: https://developer.apple.com/documentation/devicecheck/dcappattestservice/generatekey(completionhandler:)
[attest]: https://developer.apple.com/documentation/devicecheck/dcappattestservice/attestkey(_:clientdatahash:completionhandler:)
[assert]: https://developer.apple.com/documentation/devicecheck/dcappattestservice/generateassertion(_:clientdatahash:completionhandler:)
[sup]: https://developer.apple.com/documentation/devicecheck/dcappattestservice/issupported
[invalid]: https://developer.apple.com/documentation/devicecheck/dcerror-swift.struct/invalidkey
[unavail]: https://developer.apple.com/documentation/devicecheck/dcerror-swift.struct/serverunavailable
[est]: https://developer.apple.com/documentation/devicecheck/establishing-your-app-s-integrity
[val]: https://developer.apple.com/documentation/devicecheck/validating-apps-that-connect-to-your-server
[prep]: https://developer.apple.com/documentation/devicecheck/preparing-to-use-the-app-attest-service

## 2. 形

- 1 インストールに鍵は 1 つ。最初の要求で鍵を作って attestation を返し、その後の要求は同じ鍵の assertion
  （[generateAssertion][assert]）を返す。同じ鍵へ `attestKey` を 2 回呼ばない
- 要求ごとの `clientDataHash` は challenge の SHA-256（attestation・assertion とも）。ハッシュは ObjC 層の
  `CC_SHA256` で取り、新しい依存は足さない
- 契約の型を次のように変える（Android にも効く公開 API の変更。名前は `Proof`・`Assertion`・結果の `Attested`・
  鍵の番号の `KeyNumber`・検査の `check_proof`）
  - `attest` の結果を `Proof`（`Attestation(Attestation)` か `Assertion(Assertion)`）にする。iOS の attestation
    object は `Attestation` の 1 要素、assertion object は `Assertion` の 1 つのバイト列。中身は解釈しない。
    空・上限超過は成功にしない（`check_result` と同じ）
  - `Attestation` の doc を「OS が返した証明データ（Android は DER の証明書チェーンで葉から順、iOS は CBOR の
    attestation object 1 つ）」に書き換える。件数の上限（`MAX_CERTS`）は iOS では 1 件なので効かず、合計バイトの上限は両方に効く
  - 結果に**鍵の番号**（プロセス内で鍵が替わるたびに進む数。keyId ではない。画面の要求の世代とは別物）を付ける。
    番号は、保存から鍵を読んだとき・鍵を作ったときに新しく振る
  - 鍵を捨てる入口を 2 つ足す。`discard_key(番号)` は今の鍵が同じ番号のときだけ捨て、`discard_current_key()` は
    今の鍵を捨てる。どちらも保存を消し、状態を「なし」へ移す
  - Android は要求ごとに鍵を作って消すため、常に `Attestation` を返し、捨てる入口は何もしない
- **呼び出し側の約束**（Apple の「サーバーが検証できなければ keyId を捨てる」）: 結果（attestation・assertion）の鍵を
  サーバーが登録していない・拒んだときは、その番号で `discard_key` を呼ぶ。attestation をサーバーへ送れなかった
  （送信の失敗・送る前の終了）ときも同じ。失敗が続いて番号の付いた結果が無いときは `discard_current_key` を使う。
  捨てると次の要求で新しい鍵を作るため、端末上の鍵の数が増える。いつ捨てるかは呼び出し側（とそのサーバー）が決める
- 画面は種類（attestation か assertion か）とバイト数だけを出す。カタログの画面にはサーバーが無いため、
  画面に適用した attestation を「渡せた」とみなし、以後は assertion を出す（5 節）。TestFlight の版は本番の環境で
  鍵を作る（[prep]）

## 3. keyId の保存

- 置き場はアプリのコンテナの Application Support の下の決まった名前のファイル 1 つ。中身は keyId と
  「attest 済みか」の印だけ
  - 書き込みは原子的（`NSDataWritingAtomic`）で、保護は `NSDataWritingFileProtectionCompleteUntilFirstUserAuthentication`
  - 置き場のディレクトリに `NSURLIsExcludedFromBackupKey` を付ける。鍵はバックアップからの復元・端末の移行で
    残らないため、keyId もバックアップに入れない。付けられなければ書かない（保存の失敗として扱う）
- `NSUserDefaults` は使わない（バックアップに入り、復元先で使えない keyId が残る。アプリの他の設定と同じ
  plist に入る）。キーチェーンも使わない（アプリを消しても残り、再インストール後に使えない keyId が残る）
- 読むのはプロセス内の最初の要求のとき 1 回（以後はメモリの状態が正）。結果は 4 つに分ける
  - ファイルが無い: 状態「なし」
  - 読めた: 状態「生成済み」か「attest 済み」
  - 読めない（I/O の失敗・保護で開けない）: 要求を `Internal(KEYSTORE)` で失敗させ、状態は未読込のまま。
    **鍵を作らない**（既にある鍵を見失ったまま作ると、使えない鍵が増える）
  - 中身が壊れている: ファイルを消して「なし」として扱う（中の鍵は使えないまま残る。起きにくい経路として受け入れる）
- 保存（書き込み・削除）に失敗したときはメモリの状態を正として続ける（このプロセスの間は同じ鍵を使う）。
  再起動後に何が起きるかは 4 節の表の下に書く

## 4. 状態と遷移

状態は「未読込・なし・生成済み（keyId）・attest 済み（keyId）」の 4 つと、OS の操作が走っているかの印（実行中）。
状態・実行中の印・鍵の番号・鍵を作った回数は 1 つのロックで守り、プロセス全体で 1 つ（static）。画面の破棄では消さない。

| 今の状態 | OS の操作 | 結果 | 次の状態 | 返す値 |
| --- | --- | --- | --- | --- |
| なし | `generateKey` | 成功 | 生成済み（保存し、鍵の番号を振る）。同じ要求のまま次の行へ | — |
| なし | `generateKey` | `featureUnsupported` | なし | `Unsupported` |
| なし | `generateKey` | それ以外の失敗 | なし | 6 節の写像 |
| 生成済み | `attestKey` | 成功 | attest 済み（保存してから返す） | `Proof::Attestation` |
| 生成済み | `attestKey` | `serverUnavailable` | 生成済み（同じ鍵を残す） | `Internal(SERVER_UNAVAILABLE)` |
| 生成済み | `attestKey` | それ以外の失敗（`invalidKey` を含む） | なし（保存を消す） | 6 節の写像 |
| attest 済み | `generateAssertion` | 成功 | attest 済み | `Proof::Assertion` |
| attest 済み | `generateAssertion` | `invalidKey` | なし（保存を消す） | `Internal(KEYSTORE)` |
| attest 済み | `generateAssertion` | それ以外の失敗 | attest 済み（鍵は残す） | 6 節の写像 |

- 1 つの要求で作る鍵は高々 1 つ。失敗の後に同じ要求の中で作り直さない（作り直すのは次の要求）
- `serverUnavailable` の後の再試行は、同じ鍵に**次の要求の** challenge の hash を使う。Apple は同じ hash での
  再試行を指示するが、challenge は呼び出し側が要求ごとに渡すもので、古い challenge に結び付いた attestation を
  新しい要求の結果として返せないため。hash が違うと通らない場合は `invalidKey` 等の失敗になり、上の表で
  「なし」へ移るので鍵の使い回しは起きない（10 節の未決 1）
- attest 済みの印の保存に失敗したまま再起動すると、ファイルは「生成済み」のままで、次の要求が同じ鍵へ `attestKey` を
  呼ぶ。Apple の文書どおり `invalidKey` になり、上の表で「なし」へ移る（鍵が 1 つ増えるだけで止まる）
- 生成済みの保存に失敗したまま再起動すると、その鍵は見失う（使えない鍵が 1 つ残る）
- 保存の削除（「なし」へ移るとき）に失敗すると、次に鍵を作ったときの書き込み（上書き）で置き換わる。置き換わる前に
  再起動すると古い状態が戻る。attest 済みなら assertion をサーバーが拒み、呼び出し側が捨て直す
- 再インストール・移行・復元の後に古い keyId が残ることは 3 節の置き場で起きない。それでも残った場合、Apple は
  `invalidKey` を「鍵の生成・取得・使用の失敗」とするが、鍵が無いときのコードを明示していない。`invalidKey` なら
  「なし」へ移る。それ以外の失敗が続くときは、呼び出し側が `discard_current_key` で捨てる（未確認）
- `isSupported` が `false` なら、状態を読まずに `Unsupported` を返す

## 5. 期限と同時の要求

PR #2047 で通らなかった 2 点（期限でロックを放したため次の要求が別の鍵を作れた、期限後の完了がロックの外で保存を
書いた）を、次の決まりで塞ぐ。

- **OS の操作は期限で手放さない**: 期限は待つ側（要求）だけが持つ。OS の操作は Rust が持つ専用のスレッドで
  完了まで待ち（ObjC 層に期限を持たせない）、完了の反映（状態の遷移・保存）は、待つ要求が期限で戻った後でも
  そのスレッドがロックを取って行う
- **実行中は次の操作を始めない**: 要求はロックの中で実行中の印を見て、立っていれば自分の期限まで待つ。
  期限が来たら OS を呼ばずに `Internal(TIMEOUT)` を返す。印が下りたら、その時点の状態で 4 節の表を引く。
  これで、鍵の生成が期限切れになっても、次の要求は生成の完了を待ち、別の鍵を作らずに同じ鍵へ進む
- **残り時間 0 なら何も始めない**: 実行中の印を立てる前に残り時間を見て、0 なら `Internal(TIMEOUT)`。
  ミリ秒への切り捨ては無い（期限は `Duration` のまま Rust で比べる）
- **鍵を作る回数に上限を置く**: 期限に間に合わない `attestKey` が続くと、「鍵を作る → 期限後に attestation →
  捨てる（下の決まり）」が要求のたびに繰り返され、#2047 と同じく鍵が増え続ける。これを 2 つで止める
  - `attestKey` は、残り時間が下限（仮に `ATTEST_DEADLINE` の半分。実機で見直す）以上のときだけ始める。
    足りなければ OS を呼ばずに `Internal(TIMEOUT)`。鍵の生成からの続きでも同じで、生成済みのまま次の要求へ回す
  - 1 プロセスで鍵を作るのは 2 回まで（最初の 1 本と、作り直し 1 回）。超えたら OS を呼ばずに
    `Internal(KEY_LIMIT)`（新しい識別子）。数えるのは `generateKey` の成功（OS が作った鍵の keyId を受け取れなかったものを含む）で、
    プロセスの再起動で数え直す
- **渡せなかった attestation の鍵は捨てる**: attestation は 1 つの鍵で 1 回しか取れない。呼び出し側へ渡せなかった
  attestation の鍵は、サーバーへ登録できないまま assertion にしか使えなくなるため捨てる
  - iOS 層: 待つ要求が期限で戻ったことと、完了の受け渡しを、同じロックの中で判定する。要求が既に戻っていれば
    「attest 済み」へ進めず「なし」へ移す（保存を消す）。受け渡しを済ませた結果は、その後に期限が来ても要求が返す
  - 呼び出し側: `attest` が返した attestation をサーバーへ届けられなければ、2 節の約束で捨てる
  - ドライバ（カタログの画面）: 「渡せた」は、`finish_attest` が画面へ適用したこと。適用しないまま落とす経路は、
    期限後の判定（`run_worker`）・スロットへの配送が先に期限で空けられて失敗したとき・画面の破棄と Activity の
    作り直し（`reset_pending_tracking`）・`finish_attest` が世代の違いで適用しないときと複数ある。経路を並べて
    1 か所ずつ呼ぶのではなく、attestation の結果に「適用されないまま捨てられたら、その番号で `discard_key` を
    呼ぶ」持ち主を 1 つ付け（`Drop` で捨てる型など。ドライバの内部に閉じ、公開しない）、適用したときだけ外す
  - assertion・鍵の生成は捨てても鍵は使い続けられるため、状態は変えない
- **捨てる入口は待たない**: 実行中なら「この番号（`discard_current_key` なら走っている操作の鍵）を捨てる」印を付けて
  戻り、走っている操作の完了の反映で捨てる
  - 印の付いた鍵の操作が成功しても、待つ要求へ `Proof` を渡さず `Internal(KEYSTORE)` を返す。捨てた鍵の
    attestation をサーバーへ登録させると、サーバーの鍵と端末の鍵が食い違うため。失敗はその写像のまま返す。
    完了を反映した後、待つ要求が受け取る前に捨てたときも同じ
  - 鍵の生成が走っている間は今の鍵が無いため、`discard_current_key` は何もしない
  - 未読込のときの `discard_current_key` は、保存を読まずに消して「なし」へ移す（読めない保存でも捨てる意図を通す）。
    `discard_key` は番号の付いた鍵が無いため何もしない
  - 保存の削除は呼び出したスレッドでロックの中で行う（短いファイルの操作で、OS の操作は待たない）
- **完了が返らない場合**: OS が完了を返さないと実行中の印が下りず、以後の要求はすべて期限切れになる。
  プロセスの再起動で戻る。期限で印を下ろして次の操作を許すと、別の鍵を作る経路が戻るため、こちらを選ぶ
  OS の操作を呼ぶ Rust の層が panic したときは「それ以外の失敗」として完了を反映し、印を残さない

## 6. 失敗の写像

`contract.rs` の写像表の iOS 欄はこの表に従う。

| 状況 | 返す値 |
| --- | --- |
| `isSupported` が `false`・`featureUnsupported` | `Unsupported` |
| `invalidInput` | `InvalidInput` |
| `invalidKey`・保存の読み込みの失敗・捨てた鍵の結果（5 節） | `Internal(KEYSTORE)` |
| 鍵を作る回数の上限（5 節） | `Internal(KEY_LIMIT)` |
| `serverUnavailable` | `Internal(SERVER_UNAVAILABLE)` |
| 期限切れ（待ちを含む） | `Internal(TIMEOUT)` |
| 空の結果・上限超過 | `Internal(EMPTY)`・`Internal(TOO_LARGE)` |
| それ以外（`unknownSystemFailure` を含む） | `Internal("app_attest")` |

## 7. 秘密値と識別情報

- keyId は端末上のインストールを指す識別子として扱う。ログ・画面・`Debug` に出さず、Rust では値を伏せる型に
  包む。呼び出し側へも返さない（10 節の未決 3）
- challenge・hash・attestation object・assertion object も出さない（既存の契約表 8）
- 鍵の番号はプロセス内の数で、keyId にも端末にも結び付かない

## 8. 範囲外

- **サーバー側の検証**（attestation・assertion・receipt・リスク指標）: フレームワークの範囲外。端末上の検証は
  改ざんされたアプリが偽れるため意味が無く（1 節）、検証と「keyId を捨てるか」の判断は利用者のサーバーの責務。
  フレームワークは結果を解釈せずに渡し、捨てる入口（`discard_key`）だけを持つ
- 利用者アカウントごとの鍵（10 節の未決 2）
- App Clip と本体での鍵の共有（共有コンテナへの保存）、アプリ拡張、複数プロセス
- 開発環境（`appattest-environment` が development）と本番環境の鍵の取り違え。配布版は常に本番で、開発版の鍵は
  本番で使えない。同じインストールが環境をまたいだ場合はサーバーの検証が拒み、`discard_key` で捨てる
- `attestKey` の流量の制限への対処（再試行の間隔の制御）。鍵を作る回数の上限（5 節）はプロセスごとで、
  再起動をまたいだ回数は数えない

## 9. 実装の分け方

4 本に分け、この順に main へ入れる。どれも Refs #1218 で、#1218 は閉じない。#2047 は 3・4 本目として作り直す。

1. **契約の型の変更**（全 OS、Rust のみ）: `Proof`・`Assertion`・鍵の番号・捨てる入口 2 つ・`KEY_LIMIT` を足し、
   `Attestation` の doc を直し、Android を追随させる（常に `Attestation`・捨てる入口は何もしない）。ドライバに
   「適用しないまま落とした attestation の鍵を捨てる」持ち主（5 節）を足し、画面に種類を出す。公開 API の変更のため
   `CHANGELOG.md` に書く。作り替えの前に、今の挙動（成功・失敗の写像・期限後の成功を捨てる）を固める試験を先に足す
2. **鍵の状態機械**（Rust、`src/ios_key.rs`。`cfg(any(target_os = "ios", test))`）: 3〜5 節を、OS の操作と保存を
   差し替えられる形で書き、ホストで試験する。試験は完了をチャネルで手で進める偽物を使い、固定の sleep を使わない。
   少なくとも次を確かめる
   - 2 回目の要求は `generateAssertion` を呼び、`attestKey` を呼ばない
   - 鍵の生成が期限切れでも、次の要求は `generateKey` を呼ばずに完了を待ち、同じ鍵で attest する
   - 待つ要求が戻った後に届いた attestation は渡さず、鍵を捨て、次の要求は新しい鍵を作る
   - 期限超過が続いても `generateKey` は 1 プロセスで 2 回を超えない。残り時間が下限未満なら `attestKey` を呼ばない
   - `serverUnavailable` の後は同じ鍵で attest し直す。assertion の `invalidKey` で「なし」へ移る
   - 残り時間 0 で OS を呼ばない。保存が読めないときに鍵を作らない
   - `discard_key` は番号が違えば何もせず、実行中なら完了の反映で捨てる
3. **iOS の OS 層**: ObjC の薄い層（`generateKey`・`attestKey`・`generateAssertion` の呼び出し、SHA-256、保存の読み書き、
   `DCError` のコードへの写像）・FFI（`src/ios.rs`）・`build.rs`。2 本目の状態機械につなぐ。iOS シミュレータでは
   `isSupported` が `false` の経路と保存の読み書きを確かめる
4. **宣言と記述**: `[package.metadata.fandhe.ios]` の DeviceCheck と entitlement（`appattest-environment`）、
   `contract.rs` の iOS の記述と `docs/device/capabilities/app-attest.json` の iOS 欄をこの文書に合わせ、状態を
   `done`（iOS 実機確認待ち）にする。成功の経路は実機の人手確認（#674）に積む
   - `appattest-environment` は機能の宣言で development に固定する。Xcode で capability を足したときの既定と同じで、
     TestFlight・App Store・Enterprise の配布版は値によらず production を使う（[prep]）。アプリの追記で別の値を書くと
     統合の食い違いでエラーになり、開発版で本番の環境を試す形は持たない
   - 署名（`cargo fandhe run|build --os ios --device`・`submit`）は、宣言の値をプロファイルが許さず値が 1 つなら、
     プロファイルの値で署名する（App Store 用のプロファイルとの食い違いを避ける。[run-build-cli.md](run-build-cli.md)）

## 10. 未決

1. `serverUnavailable` の後に、同じ鍵へ別の hash で `attestKey` が通るか（公式は同じ hash を指示）。通らなくても
   4 節の表で新しい鍵へ移るため安全側だが、鍵が 1 つ増える。実機で確かめる
2. 利用者アカウントごとの鍵（公式の推奨）を API に入れるか。今の API に利用者の概念が無いため、1 インストール 1 鍵で
   始める。入れるなら鍵の置き場を名前つきにする追加の変更になる
3. keyId を呼び出し側へ返すか。サーバーが 1 利用者に複数の端末の鍵を持つと、assertion だけではどの公開鍵で
   検証するかを選べない（attestation からは keyId をサーバーが取り出せる）。返すなら値を伏せる型で返す
4. OS が完了を返さないときに、プロセスの再起動まで以後の要求がすべて期限切れになる扱い（5 節）を受け入れるか
5. 期限 30 秒（`ATTEST_DEADLINE`）と `attestKey` を始める残り時間の下限（その半分）が、Apple のサーバーへ通信する
   `attestKey` に足りるか。実機で確かめる

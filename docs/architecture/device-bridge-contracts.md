# 端末機能の橋渡し契約表

自動レビュー（ai-review。codex・antigravity ほか）は `AGENTS.md` を基準に PR を見る。実装者と push 前 reviewer は
同じ基準で先に自己点検し、指摘の往復を減らす。本表は直近 28 PR の指摘 172 件の類型（#940）から
作った。mic-record の 5 PR（#959〜#963、36 件）で 2 類型を追加した（#953）。
システムトレイ・バックグラウンド処理の 5 PR（#1041・#1049〜#1052）で並行性の守備範囲を追加した。
電源状態・画面スリープ抑止の 3 PR（#1290・#1296・#1297、23 件）で、既存の問いで拾えなかった指摘を問いにした。
経過時間の計測に壁時計を使う指摘が 2 機能で再発したため（#1324・#1349）、類型 3 に問いを足した。
取れない・欠けた OS の結果を成功に畳む指摘が 2 機能で出たため（画面キャプチャ #589・スペルチェック #597）、類型 6 に問いを足した。
OS API の前提条件・副作用を取り違える指摘が 2 機能で出たため（motion-raw-sensors #909・#921、file-preview #932）、類型 5 に問いを足した。
解放処理そのものの失敗を握りつぶす指摘が 2 機能で出たため（画像生成 #979・スキャナー #986）、類型 9 に問いを足した。
動画の変換・印刷・AR カメラ・ファイル画面の 4 機能（#1021〜#1035、40 件）で、OS 資源を読み終える前に手放す・定数を両側に複製する
指摘が 2 機能ずつ出たため類型 5 に、解放呼び出しの失敗の見落としが再発したため類型 9 に問いを足した。
NFC 読み取り・メール添付の 5 PR（#1047・#1048・#1050〜#1052、18 件）で、共有の一時置き場の回収を巡る指摘が 6 巡続き（#1048）、
OS の null を空と失敗のどちらへ写すかが 2 回反転し（#1050）、対応表の note と実装の食い違いが 2 機能で出たため、類型 9・6・7 に問いを足した。
保留を外した 8 機能の 14 PR（#1067〜#1091、9 件）で、実行時の可否判定はあっても古い SDK でコンパイルできない指摘が出たため（#1087）、類型 7 に問いを足した。
依存を足した 4 機能の PR（#1103〜#1112、31 件）で、Windows の 2 機能（BLE 周辺機器役 #1105・カメラ映像 #1110）がワーカー上で WinRT の完了を待つ形のまま
自動修正の往復が収束せず作り直したため（#1109・#1112）、類型 11 に問いを足した。
権限・GMS の保留を外した Android 5 機能の 10 PR（#1132〜#1141、27 件）で、後から実行される権限要求・画面起動の直前に状態を見直さない指摘が 4 機能で出たため類型 2 に、
未解放資源を回収し直す入口が終了後・Idle で塞がる指摘が 2 機能で出たため類型 9 に問いを足した。
**本表を使う前に `AGENTS.md` を必ず読むこと。**

## 使う部品

端末機能は 1 機能 1 crate（`crates/fandhe-cap-<id>/`）に置く。構成・公開 API・宣言・登録の契約は
`docs/architecture/capability-crate-contract.md`、足す手順は expand-capability の「機能 crate の足し方」節が正。

request/response 型（要求 1 件を出して 1 件の結果を待つ橋渡し）は、同じ仕組みを新しく書かず
次を使う。

- Rust 側の要求追跡: `crates/fandhe-runtime/src/request_slot.rs` の `RequestSlot` /
  `poll_and_finish`（#943）。画面と公開入口が同じ受け口を使うときは `SlotOwner` と `poll_and_finish_owned`
- 画面の状態型に依存しない begin / poll / discard の入口: 同じファイルの `PublicEntry`
  （公開入口の poll・discard・同期の待ち。#1304、契約 3.2 節）
- Android 側の要求 id 追跡:
  `crates/fandhe-platform-android/android/java/com/fandhe/platform/RequestTracker.java`（#944、共通層へ移した #1257）
- 終了処理・画面の破棄・Android の再生成時の破棄: `crates/fandhe-runtime/src/teardown.rs` の登録表。
  機能 crate が `register_teardown()` で登録し、公開の入口・effect・公開型のメソッドの先頭で呼ぶ（#1453、契約 3.4 節）。
  入口 crate の `lifecycle.rs` には足さない
- OS コールバックからの再描画: `fandhe_runtime::request_repaint()`

継続配信型（location / gamepad / tilt のように結果が繰り返し届く機能）と camera は別型として扱う
（採用しない理由は各モジュールの doc コメントを参照）。

## チェック表

push 前に自己点検する。各項目は実装者が○×を付けられる問いにしてある。

### 1. ライフサイクル境界（46 件、file-picker → location → biometric → secure-credential で再発）

- Activity 再生成・`onPause` / `onDestroy`・bfcache 復帰で、保留中の要求をどうするか
  （破棄 / 永続化 / 確定）を決めて実装したか
- 切断・破棄後に、最後に届いた値を返し続けていないか
- 通知・オブザーバーの登録トークンを握り続けているか（ARC / Drop で即解放され、登録が無効になっていないか）
- 権限ダイアログの応答とライフサイクルイベント（`onPause` / 背景遷移 / Inactive）の到着順が入れ替わっても、正常な許可を中断扱いにせず、背景での録音開始も防いでいるか
- 同じ出来事から届く複数の通知（`visibilitychange` と wake lock の `release` 等）が逆順に届いても、
  保持中の参照の有無ではなく実際の状態（`released` 等）を見て判断しているか（screen-wake-lock #1297）
- リスナーの登録から参照の保存までの間に届いた通知を落としていないか（screen-wake-lock #1297）

### 2. 並行性・世代（42 件）

- 判定（現在の要求か・完了済みか）と状態更新は同じロックの内側で行っているか
- 起動済みの要求を二重にワーカーへ渡していないか
- 古い世代（キャンセル済み・差し替え済みの要求）の完了通知を照合して捨てているか
- 結果を届ける前に対応する状態を確定させているか（届けた後で片付ける順序になっていないか）
- `await` / 非同期コールバックの再開後に、要求がまだ現在のものかを再確認しているか
- 同じ要求の希望状態を複数箇所（画面側とドライバ側等）に持つとき、失敗・取り消し・解除失敗の確定で
  全箇所を同じ値へ揃えているか（screen-wake-lock #1297）
- 処理中（busy・保留中の Promise）に届いたイベントを黙って捨てず、完了時に現在の状態で一度評価し直しているか（screen-wake-lock #1297）
- main へ積んだ処理・非同期コールバックが権限ダイアログや OS の画面を起動する直前に、要求の世代と Activity の状態（`RESUMED`・`isFinishing`・破棄済み）を見直しているか。
  起動前の 1 回の確認だけで、積んでから実行されるまでに停止・背景遷移・破棄が済んでいないか
  （ble-peripheral #1133・document-scan #1139・activity-recognition #1140・payment-request #1141）

### 3. 期限・キャンセル（40 件）

- Rust 側の期限と OS 側の期限（UI キューでの遅延を含む）が一致しているか
- キャンセルが起動中の全ワーカーへ伝わるか
- 期限切れ・割り込みで失敗を確定した後に、UI キューへ投げた適用処理が走って OS の状態を変えていないか。
  開始済みで中断できないなら完了を待って実結果を返し、未開始なら開始と取り消しを排他にしているか（screen-wake-lock の Android #1290）
- 期限の起点を呼び出しの開始に取っているか。固定間隔の sleep で期限を超えて待っていないか。期限を過ぎてから届いた結果を成功として受け取っていないか（pedometer #1265）
- 期限・間隔・録画時間などの経過時間を、壁時計（`NSDate`・`Date::now()`・`SystemTime`）ではなく
  単調時計（`CACurrentMediaTime` / `mach_absolute_time`・`performance.now()`・`Instant`）で測っているか。
  システム時刻の変更で 0 や負の値にならないか（accessibility-prefs の Web #1324・screen-capture の macOS #1349）
- 期限切れ・キャンセルで戻る前に、登録したリスナー・非同期操作の解除が済んでいるか（UI キューへ解除を post しただけで戻っていないか。pedometer #1265）
- 「まだ要るか」の判定と OS の開始・画面の表示を、ロックを外した後の判定結果で行っていないか。同じロックの中で
  「待ち → 開始済み」へ移せたときだけ開始し、期限切れの確定も同じロックで行い、開始の後に期限が切れた結果は捨てているか
  （game-center の iOS。形は `crates/fandhe-cap-game-center/src/contract.rs` の「同時の呼び出しと状態」）

### 4. ポーリング・再描画（16 件、location → text-scale → gamepad で再発）

- 送信を省略する分岐でも、pull 型は次回のポーリングを予約しているか
- 失敗状態のまま再描画し続けていないか
- iOS の delegate・completion（OS コールバック）が結果を共有状態へ入れた直後に、`fandhe_runtime::request_repaint()` で次フレームを起こしているか
  （入力がないと egui が描画せず、画面が処理中のまま止まる。calendar #1231・contacts #1232 で再発）
- pull 型の `read` から OS の許可を求める機能は、要求をプロセス全体で一度だけ出し、応答を待つ間の `read` を「待ち」で返しているか
  （オフ・失敗に畳まない）。画面を離れて戻ったときに要求を出し直さず、OS の現在の許可状態を読み直しているか
  （focus-mode-status の iOS。形は `crates/fandhe-cap-focus-mode-status/src/contract.rs` の「許可」）

### 5. FFI 境界（15 件）

- Rust ワーカーからの Cocoa 呼び出しは `@autoreleasepool` の内側か
- UI を要する呼び出しは main queue で行っているか
- completion は一度きりしか呼ばれないか
- JNI の署名は Java 側・no-op スタブ・実体の 3 か所で一致しているか
- 値域・軸の向き・未取得の表現は両側（Rust / OS）で揃っているか。範囲の検証は丸め・変換の前に行っているか（power-state の Web #1296）
- 名前の検証規則（制御文字の範囲等）や寸法・件数の定数は、片側を正にして他方へ渡しているか。
  Rust と Java / ObjC に複製して手で合わせていないか（file-provider の Android #1029・video-transcode の Android #1032）
- OS が所有・借用するバッファや画像（`ARFrame`・`CVPixelBuffer`・`Bitmap` 等）を、最後に読む処理（変換・PDF 書き出し・非同期再生）が
  終わるまで保持しているか。借用した値だけ持って親を手放したり、読む前に recycle・release していないか
  （ar-camera-view の iOS #1024・print-screen の Android #1027）
- OS 固有のエラーコード（HRESULT / NSError / 例外）を契約上のエラー種別へ、全呼び出し箇所で一貫して写像しているか
- 同じ意味のエラーコードが複数ある場合（CoreMotion の `CMErrorNotAuthorized` と
  `CMErrorMotionActivityNotAuthorized` 等）にすべて拾っているか。非同期の失敗経路で元のコードを
  `-1` 等へ潰していないか（pedometer の Windows #1257・iOS #1260）
- 呼び出す OS API の前提条件（引数の最小長・値域）と副作用（`0` / `nil` が停止か既定値か、
  handler 方式へ変えると pull 用プロパティが更新されなくなる等）を公式文書で確かめ、その呼び出しを実機か fake で
  1 度通したか。前提違反の例外を `null` / `None` へ畳んで、常に失敗する実装になっていないか
  （motion-raw-sensors の Windows #909・iOS #921、file-preview の Android #932）

### 6. 嘘の成功（10 件）

- 失敗・0 バイト・未接続・権限拒否を成功値へ畳んでいないか
- 初期化に失敗したとき、ダミー実装へ黙って倒していないか
- アプリ拡張に頼る機能は、拡張が `.app` に無い成果物（実機向け・拡張を載せない経路で組んだもの）で `Unsupported` を返すか。
  共有コンテナの ID が引けない・コンテナが取れないときに、保存・受け取りを成功に見せていないか（expand-capability「iOS のアプリ拡張を持つ機能」）
- OS の結果が取れない・欠けている（読み戻しが `None`、結果の配列が空、要素が null）ときに、捨てて残りだけで
  成功（「0 件」「解除できた」等）にしていないか。成功にするのは、渡した入力に対応する結果を全部読めたときだけか
  （capture-protection の読み戻し #589・spell-check の Android #597）
- OS が null・空を「中身が空」と「取得できなかった」のどちらの意味でも返しうるとき、公式文書か実機で両者を区別してから写像の向きを決め、
  決めた向きを trait doc とテストに固定したか。レビューの指摘に合わせて向きを反転させていないか（nfc の Android #1050）
- 失敗を返す経路で、希望状態（後から生成される部品に反映する static 等）を書き換えていないか。失敗と表示したのに
  後から効く、という報告と状態の食い違いを作らない（autofill-otp の iOS #595）
- Mac 目視は正常系（外部コマンド・別アプリで OS と本当に連携しているか）と失敗系（OS 機能を
  切った状態で偽の成功が出ないか）の両方を行ったか。目視は実装 PR の push 前ではなく、
  実装ツリーの外の確認用 issue（expand-capability Step 7、`device-check-pending` ラベルの確認用 issue）で行う
- trait の doc に書いた契約（値域・未取得時の戻り値・`Unsupported` の条件）を各 OS 実装が
  守っているか、実装後に読み合わせたか

### 7. 対応表・権限（11 + 11 件）

- `impl` に書いたパスは実在するか
- 対象外の OS まで `done` にしていないか
- Android の `uses-permission` / `queries`、Apple の usage description を宣言したか
- 不要な権限を追加していないか
- App Group の ID を字面（`group.…`・`FandheAppGroupIdentifier`）で書かず、宣言の記号名と Info.plist の `FandheAppGroups` から引いているか。
  拡張の `info-plist` に `CFBundleDisplayName` を書いていないか（gen がアプリの `display-name` から出す。#2037）
- 使用 API が対象 OS バージョン全域（Android は minSdk）で使えるか。使えない場合は API レベルで分岐したか
- 新しい SDK にしか無い API（シンボル・初期化子）を、実行時の分岐（`#available` 等）だけでなく、CI・手元で使う最も古い SDK（Xcode）でもコンパイルできる形にしたか。
  旧 SDK にもある形へ揃えるか、`#if compiler(>=…)` 等でコンパイル時に除外したか（alarm の iOS #1087）
- `cfg` で OS 限定した定義を広げたとき、依存する import・static・関数の cfg も同じ OS 集合に揃えたか
- 対応表の note・trait doc の記述（OS 限定の挙動・null や空の写像先）を、実装の分岐と 1 項目ずつ突き合わせたか。
  1 OS だけの挙動を全体の note に書いていないか（compose-mail-attachment の macOS #1048・nfc の Android #1050）

### 8. 秘密値（6 件）

- 入力どおりに保存しているか（trim 等で前後の空白を意図せず除去していないか）
- 番兵値（未取得を表す特別な値）と実際の値域が衝突しないか
- ログへ出力していないか

### 9. 失敗時のリソース解放・共有状態復元（10 件、macOS → Windows → iOS → Web で再発）

- 開始・有効化に失敗した経路でも、確保済みの一時ファイル・ネイティブハンドル（`MediaCapture` 等）・共有セッションを解放しているか。
  画面ごとの起動記録（グローバルな登録表等）も、破棄・失敗の全経路で消しているか（power-state の Web #1296）
- 共有リソース（`AVAudioSession` の category / options 等）を変更する前の状態を保存し、失敗を含む全終了経路で復元しているか
- リスナー・タイマー・クロージャの登録に失敗した / 早期 return した場合も、既に確保した分を解放しているか（`forget()` で永続リークしていないか）。
  画面の破棄でも、`setTimeout` のハンドルを `clearTimeout` してからクロージャを drop しているか（power-state の Web #1296）
- 解放処理（一時ファイルの削除・セッションの close）そのものが失敗・未確認で終わったとき、握りつぶして閉じた扱いにしていないか。
  未解放として追跡し、解放が確認できるまで次の要求を受け付けないか。取得済みの結果を返すか失敗にするかは、実装前に trait doc に書いたか
  （image-generation の macOS #979・scanner-devices の macOS #986）
- 解放呼び出し（close / release / Cancel / 完了通知の登録 / `finishPage` 等）を全箇所列挙し、戻り値・例外を 1 件ずつ見ているか。
  1 か所だけ直して同型の箇所を残していないか。未解放の記録は要求より長く生きる場所（static 等）に置き、
  インスタンスやローカル変数に置いていないか（video-transcode の Windows #1026・Android #1032、print-screen の Android #1027）
- 未解放が残ったとき、回収し直す入口（`stop`・画面の停止操作・`onDestroy`）が、要求の終了後や画面が `Idle` へ戻った後でも通常操作で届くか。
  次の配送や次の開始に回収を任せていないか。非同期の解除は、完了の通知が来るまで未解放の記録を消さず、新しい要求を始めていないか
  （ble-peripheral の Android #1133・activity-recognition の Android #1140）
- 消す API が無く要求より長く生きる OS 資源（App Attest の鍵）を、期限切れで手放していないか。期限は待つ側だけが持ち、
  OS の操作は完了まで待って結果を状態へ反映し、その間は次の操作（別の鍵の生成）を始めないか。1 回しか取れない結果
  （attestation）を同じ資源で取り直していないか、渡せなかったときに資源を捨てているか
  （app-attest の iOS #2047。形は [app-attest-ios.md](app-attest-ios.md) の 4・5 節）
- 一時ファイルの回収対象は、このプロセスが作って追跡している分だけか。共有の一時領域を走査して他プロセス・過去の残りまで消す設計に
  していないか（走査型にするとシンボリックリンクの検査順・PID の再利用・列挙失敗・第三者所有の置き場を全部抱える。compose-mail-attachment の macOS #1048）
- 一時ファイルの置き場はプロセスごとに新しく作り（unix は 0o700、既存なら別名）、その配下だけを使っているか。固定名の置き場を再利用したり、
  消えた・差し替えられた置き場をそのまま使い続けたりしていないか（compose-mail-attachment の macOS #1048）

- 画面を離れたとき（`ProxyApp` の破棄）に、effect ドライバが画面のために持つ資源（レイヤー・タイマー・セッション）を解放し、
  追跡（処理済みの要求世代・自動の準備の印）を初期値へ戻す処理を `on_screen_drop` に登録したか。
  一覧へ戻って同じ画面を開き直したとき、最初の準備から動くか。公開入口の資源まで止めていないか（#371、契約 3.5 節）

### 10. キャンセル・正常終了・失敗の三値（6 件、macOS → Windows → Android で再発）

- 利用者操作によるキャンセルや想定どおりの短時間終了を「失敗」として見せていないか
- 停止のタイミング（初期化中・0 バイト・自動停止）ごとに、成功 / キャンセル / 失敗のどれで報告するかを実装前に決め、doc に書いたか

### 11. 並行経路の集約と守備範囲（#1041・#1049〜#1052 の 30 件超）

- 画面・作業スレッド・OS コールバック・終了処理が同じ状態を触る機能は、受付を 1 本の直列キュー（`mpsc` + 専用スレッド、または OS の serial queue）に集約し、表示・非表示・発火・終了をそこへ順に流しているか。経路ごとに別のロックを足していないか
- 守る範囲（1 プロセス内の順序・嘘の成功の禁止・資源の解放）と守らない範囲（複数タブ・複数プロセス・同一ミリ秒・終了処理との重なり・
  OS 側の非同期確定との時間差で、表示が一時的に食い違うだけのもの。データの消失・資源の漏れ・嘘の成功は範囲外にできない）を、実装前に trait doc と対応表の `note` に書いたか（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）
- trait doc の契約を変えるときは、機能 PR に混ぜず先行する docs PR で main へ入れたか（自動レビューは base の文書しか根拠にしない）
- main thread へ `dispatch_sync` する呼び出しを、main 側も取るロックで囲んでいないか（デッドロックする）
- 取り消し・終了時の後片付けは、OS が代わりに片付ける場合（プロセス終了で `NSStatusItem` が消える等）を調べ、無理に同期させていないか
- 直列キューのワーカー上で OS の非同期操作の完了を待っていないか（WinRT の `.get()` 等）。完了は `SetCompleted` 等のコールバックから
  キューへ積み、開始の各段を世代で照合して進めているか。停止や取り消しの要求をキューの外（別のフラグ・ロック）から割り込ませていないか
  （ble-peripheral の Windows #1105→#1109・camera-preview-stream の Windows #1110→#1112）
- 開始手順の途中の停止で、Close が要る資源（`MediaCapture`・reader 等）を OS の完了前に捨てていないか。保留中の操作は `Cancel` して即座に戻り、
  取り消しを含む完了が届いてから閉じているか（camera-preview-stream の Windows #1112）
- 完了通知の登録（`SetCompleted`）だけが失敗したときの形は [windows-winrt-async.md](windows-winrt-async.md)。
  `fandhe_platform_windows::winrt_async` は `Err` を返さず、監視役が終わりを確かめてから完了を積む。
  Windows の機能 crate は自前の `spawn` を持たず、これを使う
- 許可の要求を UI スレッドで出し、繰り返しの操作をワーカーで出す機能（location の Windows）の開始・取り消し・解放は
  [windows-location.md](windows-location.md)。許可の操作だけを呼び出し元で出してワーカーへ渡し、取り消しと次の操作は
  ワーカーが順に出す

## 運用

push 前に本表の全項目を確認し、該当しない項目は「該当なし」と PR 本文に書く。
iOS の cfg を触る PR は push 前に `scripts/ios/check-lib.sh` も通す（CI では検査されない。`docs/operations/ios-build-pipeline.md` §8）。

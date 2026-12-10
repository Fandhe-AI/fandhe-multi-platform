# Android の描画面を自動入力へ仮想ビューとして見せる設計

- 対応: Issue #1286（設計）。実装は #1734（本書 8 節）
- 関連: [ime-android-input-connection.md](ime-android-input-connection.md)（GameTextInput の IME 経路）、
  [consumer-app-structure.md](consumer-app-structure.md) §4（利用者の `MainActivity` に機能固有のコードを書かない、#1257）、
  [android-activity-method.md](android-activity-method.md)（GameActivity の採用）、
  対応表 `docs/device/capabilities/autofill-otp.json`、契約 `crates/fandhe-cap-autofill-otp/src/contract.rs`

本書は、GameActivity の描画面 1 枚に egui で描く Android 版で、入力欄を OS の自動入力
（Autofill Framework、API 26+）へ見せる形を決めます。自動入力・IME・a11y を 1 つの仮想ノード木で扱うか、
別々に持つかもここで決めます。

## 1. 前提（変えられないもの）

- 描画面は GameActivity 4.4.0 の `mSurfaceView`（`GameActivity$InputEnabledSurfaceView`、`SurfaceView` の子）です。
  `createSurfaceView()`（protected）が生成し、`onCreateInputConnection` で GameTextInput の `InputConnection` を返します。
  自動入力に関わる override（`onProvideAutofillVirtualStructure`・`autofill`・`getAutofillType`）は持ちません
  （AAR の `classes.jar` の定数プールで確認）
- 自動入力の仮想ノードは `View` の override（`onProvideAutofillVirtualStructure(ViewStructure, int)` と
  `autofill(SparseArray<AutofillValue>)`）でしか出せません。a11y の `View.AccessibilityDelegate` のような
  差し込みの口はありません
- a11y は `accesskit_android`（0.4.2）の `InjectingAdapter` が `mSurfaceView.setAccessibilityDelegate` で
  `AccessibilityNodeProvider` を差し込み、egui の AccessKit 木を仮想ノードとして出しています
  （`crates/fandhe-render-egui/Cargo.toml` の Android 分岐）
- IME は GameTextInput の状態バッファ（`TextInputState`）を Rust が毎フレーム読み、差分を egui の入力へ変えます
  （`crates/fandhe/src/entry/android.rs`・`soft_keyboard.rs`）
- 利用者の `MainActivity` に機能固有のコードを書かせません（#1257）。機能の Java は機能 crate が持ち、
  Activity への参加は非公開 provider（`FeatureLifecycleProvider` の子）が行います
- minSdk は 24 です。`AutofillManager` は API 26 からです

## 2. 決定の要約

- 自動入力・IME・a11y は**別々に持ちます**。a11y は `accesskit_android` のまま、IME は GameTextInput のまま変えません
- 自動入力だけ、機能 crate（`fandhe-cap-autofill-otp`）の Java が持つ**透明な重ね View**（以下、受け皿 View）を
  ホストの content へ足し、そこに仮想ノードを 1 つ（ヒントの付いた入力欄）だけ出します
- 自動入力が入れた値は、IME と同じ GameTextInput の状態バッファへ書きます。egui へは既存の差分の経路で届きます
- 結果の契約は iOS・macOS と揃え、`Ok(())` は「ヒントを OS へ伝えた」だけを意味します。候補が出たことは主張しません

## 3. 案の比較

| 案 | 概要 | 判定 |
| --- | --- | --- |
| (a) 受け皿 View を重ねる | 機能 crate の provider が `onHostCreated` で、描画も入力の消費もしない View を `mSurfaceView` の兄弟に足し、仮想ノードを出す | **採る** |
| (b) `createSurfaceView()` を差し替える | `InputEnabledSurfaceView` の子で `onProvideAutofillVirtualStructure` 等を override する | 採らない。override は `MainActivity` に書くしかなく #1257 に反する。全画面の IME・a11y の入る View そのものを替えるため、自動入力を使わないアプリにも差分が及ぶ |
| (c) 1 つの仮想ノード木で 3 つを扱う | 自前の `AccessibilityNodeProvider` と自動入力の構造を同じ木から出す | 採らない。a11y は AccessKit 木を `accesskit_android` が出しており、自前で出し直すと上流の実装の複製になる。自動入力に要るのはヒントの付いた欄 1 つで、木全体を共有する利点が無い |
| (d) a11y 木を自動入力の互換モードに読ませる | 自動入力サービスの compatibility mode（a11y 経由）に任せる | 採らない。対象のパッケージはサービス側が決め、アプリから選べない |
| (e) 隠し `EditText` を重ねる | iOS の隠し `UITextField` と同じ形 | 採らない。IME の入力先が GameTextInput から外れ、ime-android-input-connection.md §4.1 で採らなかった (b) と同じ作り直しになる。フォーカスを `SurfaceView` と取り合う |
| (f) SMS User Consent / SMS Retriever | SMS から直接コードを読む | 採らない。GMS 依存（対応表の note のとおり） |

(a) は `mSurfaceView` にも `MainActivity` にも手を入れないため、自動入力の依存を外せば差分は残りません。

## 4. 受け皿 View の形

- 置き場所: `mSurfaceView` の親（content の `FrameLayout`）に、`mSurfaceView` と同じ大きさで足します。
  provider の `onHostCreated` で足し、`onHostDestroyed` で外します
- 描画しない（`setWillNotDraw(true)`）、触れない（clickable・focusable を false。`onTouchEvent` は false を返し、
  タッチは下の `mSurfaceView` へ渡る）、a11y に出ない（`importantForAccessibility = no`）
- `importantForAutofill` は、ヒントが立っている間だけ `yes`、それ以外は `noExcludeDescendants` にします。
  ヒントの無い画面で自動入力サービスに構造を渡しません
- 仮想ノードは 1 つだけです。仮想 id は固定せず、欄に入り直すたびに変えます（5.1 節）。
  `onProvideAutofillVirtualStructure` は今の仮想 id で次を設定します
  - `setAutofillId(親, 仮想 id)`・`setAutofillType(AUTOFILL_TYPE_TEXT)`
  - `setAutofillHints({"smsOTPCode"})`（androidx の `HintConstants.AUTOFILL_HINT_SMS_OTP` と同じ文字列。
    androidx.autofill は足さず、文字列で持つ）
  - `setDimens`（入力欄の矩形。px、受け皿 View 基準）、`setInputType`（数字）、`setDataIsSensitive(true)`
  - `setFocused(true)`（受け皿 View 自体はフォーカスを持たないため、編集中の欄であることを構造で示す）
  - `setAutofillValue` は入れません（入力中の値を構造へ載せない）
- 矩形は effect が毎フレーム `HostView::focused_text_field` で読みます（egui の `PlatformOutput.ime` の矩形、point）。
  受け皿 View は `mSurfaceView` と同じ位置・大きさなので、`pixels_per_point` を掛けた px がそのまま受け皿 View 基準の座標です

## 5. 流れ

1. 画面の effect が `set_one_time_code_hint(true)` を UI スレッドから呼ぶ（既存の driver と同じ）
2. driver は Android では機能 crate の `android.rs` を呼び、JNI で Java の static 入口から受け皿 View にヒントを立てる。
   iOS と違い `HostView::set_text_input_hint` は通らない。受け皿 View の Java は機能 crate にあり、描画層（入口・
   `fandhe-render-egui`）から呼ぶと、機能を選ばないアプリにもその参照が残るため。OS の呼び出しは、他の機能 crate と同じく
   機能 crate に閉じる
3. effect は毎フレーム `HostView::focused_text_field` で編集中の欄（識別子と矩形）を読む。ヒントが立っている間、
   欄に入ったら受け皿 View が `AutofillManager.notifyViewEntered(view, 仮想 id, 矩形)` を、外れたら同じ仮想 id で
   `notifyViewExited` を呼ぶ。識別子が変わったら入り直し、矩形だけが変わったら同じ仮想 id で矩形を伝え直す（5.1 節）。
   effect は描画スレッドで動き、Java の UI スレッドではないため、View の操作は UI スレッドへ渡す
4. 自動入力サービスが候補を出すかは OS・サービス・SMS 次第（守らない範囲）
5. 利用者が候補を選ぶと、OS が受け皿 View の `autofill(SparseArray<AutofillValue>)` を UI スレッドで呼ぶ
6. 受け皿 View は値を Rust へ渡さず、`autofill` の中（UI スレッド）で GameTextInput の `InputConnection` の
   `Editable` が空のときだけ値を足し、`endBatchEdit` で状態バッファへ、`restartInput` で IME へ伝える。
   IME の編集も同じ UI スレッドで走るため、空の確認と書き込みの間に IME の文字は入らない。
   欄の照合は Rust が毎フレーム行い、値を受けてよい欄の世代（送った欄にフォーカスがあり、画面の欄の値が
   `contract::should_fill` を満たす）の仮想 id を受け皿へ渡す。受け皿はその id に届いた値だけを読み、ほかは捨てる。
   egui へは次フレームの差分（`soft_keyboard::keyboard_events`）で、打鍵と同じ形で届く。
   空・64 UTF-16 単位を超える値は切り詰めずに捨てる
7. `set_one_time_code_hint(false)` または画面の破棄で、`notifyViewExited`・`importantForAutofill` を戻す

利用者がキーボードで打った値を `notifyValueChanged` で知らせるかは、OTP では保存の提案（save UI）が不要なため行いません。

### 5.1 仮想 id と世代

OS の `autofill` に届く値は仮想 id にしか結び付かず、どの要求への応答かは仮想 id でしか見分けられません。
そこで、欄に入り直すたびに世代を進め、世代ごとに別の仮想 id を使います。

- 世代と仮想 id を進めるのは次のときだけ: 欄の識別子が変わる、欄から外れて入り直す、ヒントを立て直す、
  画面を作り直す。前の id で入ったままなら、先に前の id で `notifyViewExited` を呼ぶ。続けて
  `AutofillManager.cancel()` で前のセッションを閉じ、新しい id で `notifyViewEntered` を呼ぶ
- 矩形だけが変わる（キーボードの表示で欄が動くなど）: 世代も仮想 id も変えない。同じ id で `notifyViewExited` →
  `notifyViewEntered(view, 同じ id, 新しい矩形)` と呼び直して矩形を伝え直す。同じ id の値は受け取り続ける
- 欄から外れる・ヒントを下ろす・画面を破棄する: 入ったときと同じ id で `notifyViewExited` を呼び、今の id を無くす。
  値の受け付けは UI スレッドへの反映を待たずにその場で止める
- `onProvideAutofillVirtualStructure`: 今の id で仮想ノードを出す。今の id が無ければ出さない
- `autofill`: 今の id の値だけを受け取る。前の世代の id の値、今の id が無いときに届いた値は捨てる

例: 世代 1 で候補を要求し、欄を離れて入り直す（世代 2）。その後に世代 1 の id で値が届いても、今の id と違うため捨てる。
キーボードが出て欄が動いただけなら id は変わらず、動く前に出た候補を選んだ値も受け取る。

矩形だけを更新する専用の API は無く、公式の記述は「子のフォーカスが変わったら `notifyViewEntered`・`notifyViewExited`
を呼ぶ」までです。AOSP の `Session` は、外れずに同じ id で `notifyViewEntered` を呼び直すと矩形を更新せずに戻ります。
`notifyViewExited` の後なら同じ id でも新しい入場として扱い、矩形を更新して手元の応答で候補を出し直します（新しい要求は
出しません）。このため、矩形の伝え直しは exit → enter の組で行います。
一方、続きのセッションで新しい id に入ると、OS は新しい要求を出す分岐で矩形を記録せずに戻り、候補が欄から離れた
位置に出ます。新しいセッションの最初の入場では矩形を記録するため、新しい id の前に `cancel()` を呼びます。
前のセッションの応答もここで捨てられます。

## 6. 既存の経路への影響

### 6.1 IME（ime-android-input-connection.md）

- 入力の経路は変わりません。`mSurfaceView`・`InputEnabledSurfaceView`・GameTextInput の `InputConnection` は
  そのままで、自動入力の値も同じ状態バッファを通ります。IME と自動入力で入力の正本が分かれません
- `EditorInfo.inputType` を数字にする件（`set_ime_editor_info`）は、OTP 欄のヒントとして実装 issue で一緒に扱います
- キーボード内の候補（inline suggestions、API 30+）は、IME の `EditorInfo.autofillId` と受け皿 View の仮想ノードが
  一致しないと出ない見込みです。GameActivity は `EditorInfo` を自前で写すため、一致させられるかは未確認です（9 節）。
  出なくてもドロップダウンの候補は残るので、契約は変えません

### 6.2 TalkBack（scripts/android/verify-talkback-a11y.sh）

- a11y の経路は変わりません。受け皿 View は `importantForAccessibility = no` のため、`uiautomator dump` の a11y 木にも
  出ません。スクリプトの判定と手順の変更は要りません
- `MainActivity` の a11y 無効時の遮断（親 `FrameLayout` の `AccessibilityDelegate`）は、兄弟の View が増えても
  効き方が変わりません
- 実装の確認では、ヒントのある画面で同スクリプトを回し、木に受け皿 View が出ないことを見ます

## 7. 結果の契約（iOS・macOS と揃える）

| 結果 | 意味 |
| --- | --- |
| `Ok(())` | 受け皿 View にヒントを立てた（フォーカス中なら `notifyViewEntered` まで呼んだ）。**候補が出るかは分からない** |
| `Err(Unsupported)` | API 25 以下（`AutofillManager` が無い）、受け皿 View がまだ無い（ホスト生成前） |
| `Err(Internal(..))` | JNI の呼び出しや View の操作に失敗した |

- 「出た」ことは観測できない前提で、成功を主張しません。`AutofillManager.AutofillCallback` の表示イベントは、
  キーボード内の候補を含む全ての出し方で届くことを公式文書で確認できていないため、契約にも表示にも使いません
- 自動入力サービスが無効（`AutofillManager.isEnabled()` が false）でも `Ok(())` です。ヒントは伝えており、
  候補が出ないのは OS 設定次第（iOS の「候補が出るかは OS と SMS 次第」と同じ扱い）。画面に「入力されます」とは書きません
- 値が入ったことは、egui の入力欄の値の変化として観測できます。これは打鍵と区別せず、別の完了通知は足しません
- キャンセルは存在しません（候補を選ばないことは失敗ではない）

## 8. 実装の分け方（#1734）

1 つの issue を 3 本の PR に分けます（1 本 300 行を目安にするため）。

1. 描画層の口: `HostView::focused_text_field`（編集中の欄の識別子と矩形）と egui の実装、本書の 9 節の結果
2. 機能 crate の Android 分岐で、ヒントを OS へ伝えるところまで
   - Java: 受け皿 View・static 入口・provider（`onHostCreated` で足し、`onHostDestroyed` で外す）。宣言の
     `android.components` に provider を足す
   - Rust: driver から `android.rs` への分岐、JNI でヒントと enter・exit を渡す、`importantForAutofill` の切り替え。
     `autofill` の値はまだ Rust へ渡さない
3. 値の受け口: `autofill` から来た値を、Rust が渡す値を受けてよい仮想 id でだけ読み、UI スレッドで空の入力欄にだけ書く
   （5 節 6・5.1 節）
   - 試験: 値を受けてよい世代（空欄だけ・フォーカスの無い欄は受けない、入り直すと仮想 id が変わり前の id の値を
     受けない、矩形だけの変化では id を変えない）の単体試験。値はログ・`Debug` に出さない
   - 対応表の android セルを実装の結果に合わせて更新する。実機確認は最後にまとめる（#576 の流れ）

## 9. 未確認（実装 issue の最初に確かめる）

- 確認済み: 受け皿 View にフォーカスが無いまま `notifyViewEntered(view, 仮想 id, 矩形)` を呼んでも、セッションは始まる。
  エミュレーター API 28・34・36.1 で、フォーカスを持つ `SurfaceView` の兄弟に 4 節の形の View を重ねて呼んだ。
  `SurfaceView` がフォーカスを持ったまま、`onProvideAutofillVirtualStructure` → 自動入力サービスの `onFillRequest`
  （`smsOTPCode` の仮想ノードが届く）→ 候補のドロップダウン → 選ぶと受け皿 View の `autofill` に値が届く、まで通った。
  サービスは確かめ用の自前のもの。GameActivity の `InputEnabledSurfaceView` の上でも API 34 で候補まで出た。
  GMS のサービスでは確かめていない（候補が出るかは 10 節の守らない範囲）
- 確認済み: `autofill` の値は Java 側で `InputConnection` の `Editable` へ足し、`endBatchEdit` で書く（5 節 6）。
  エミュレーター API 34（games-activity 4.4.0）で、次フレームで egui の入力欄に値が出た。続けてソフトキーボードで
  打つと値の後ろに足された。`commitText`・`setState` は値を logcat に出すため使わない。この経路では値は出なかった
- inline suggestions を出すために `EditorInfo.autofillId` を仮想ノードへ合わせられるか（6.1）
- 確認済み: 同じ仮想 id の exit → enter で、出ている候補が新しい矩形へ動き、選んだ値が同じ id で届く（5.1 節）。
  エミュレーター API 34 で、候補を出したまま画面を回すと、同じ要求のまま候補が欄の下へ動き、選ぶと値が入った。
  欄を離れて入り直すと新しい id・新しいセッションで候補が欄の下に出て、選ぶと値が入った。`cancel()` を呼ばないと、
  入り直した候補は矩形が無く画面の端に出た
- 確認済み: `onHostCreated` の時点で `mSurfaceView` は親ごと content に付いている。
  エミュレーター API 34 で、受け皿 View が `InputEnabledSurfaceView` の兄弟として同じ大きさで付いた

## 10. 守る範囲と守らない範囲

- 守る: 未対応を成功と表示しないこと、ヒントの無い画面で構造を渡さないこと、OS から入った値を加工せず
  （trim・全角半角変換・桁数の切り詰めをしない）空欄にだけ入れること、今の世代の仮想 id に届いた値だけを
  入れること、値をログ・`Debug` に出さないこと、IME と a11y の経路を変えないこと
- 守らない: 候補が出るか・どの形で出るか（ドロップダウン・キーボード内）、GMS の SMS API、パスワードとユーザー名、
  複数の入力欄（仮想ノードは 1 つ）、API 25 以下

## 11. 出典

- Autofill の最適化（仮想構造）: <https://developer.android.com/identity/autofill/autofill-optimize>
- `AutofillManager`: <https://developer.android.com/reference/android/view/autofill/AutofillManager>
- AOSP の `Session`（`ACTION_VIEW_ENTERED` の同じ欄の扱い）:
  <https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/autofill/java/com/android/server/autofill/Session.java>
- `View.onProvideAutofillVirtualStructure`:
  <https://developer.android.com/reference/android/view/View#onProvideAutofillVirtualStructure(android.view.ViewStructure,%20int)>
- SMS User Consent（採らない、GMS 依存）: <https://developers.google.com/identity/sms-retriever/user-consent/overview>

# Android の Activity 破棄とプロセスの終わらせ方

- 対応: Issue #259（Activity が作り直されると固まる）。実装は #1693
- 関連: [consumer-app-structure.md](consumer-app-structure.md) §4（利用者の `MainActivity`・`FeatureLifecycleProvider`）、
  [capability-crate-contract.md](capability-crate-contract.md) 3.3・3.4 節（`reset_*`・登録表）、
  [android-activity-method.md](android-activity-method.md)（GameActivity の採用）

本書は、Rust を載せた Activity（`GameActivity` のサブクラス。以下ホスト）が破棄されるときの状態遷移と、
機能 crate が前提にしてよいことを定めます。

## 1. 前提（変えられないもの）

- GameActivity 4.4.0（`scripts/android/versions.env` の `GAMES_ACTIVITY_VERSION`）の `onDestroy` は、先頭で
  `AppCompatActivity.onDestroy()` を呼び、その後 `onSurfaceDestroyedNative`・`terminateNativeCode` でネイティブの
  `android_main` が返るのを UI スレッドで待ちます（AAR の `classes.jar` を `javap -c` で確認）
- winit 0.30.13 は `MainEvent::Destroy` を warn だけで捨て（`platform_impl/android/mod.rs` の
  `"TODO: forward onDestroy notification to application"`）、イベントループを抜けません。
  このため `super.onDestroy()` を呼ぶと UI スレッドが止まり、黒画面・ANR になります
- winit 0.30 は 1 プロセスで 2 回目のイベントループを作れません。プロセスを残して次の Activity で描画を作り直す手は
  ありません
- `super.onDestroy()` を呼ばずに戻ると、Activity が `SuperNotCalledException` を投げます。破棄を飛ばして
  プロセスを残す手もありません

以上から、ホストの破棄ではプロセスを終わらせます。終わらせるのは `super.onDestroy()` より前です。

## 2. 決定

### 2.1 状態遷移

ホストの `MainActivity.onDestroy` は、`super.onDestroy()` より前に共通層（`fandhe-platform-android`）の
終了の入口（`FeatureLifecycleProvider.endHostProcess`）を 1 つ呼びます。入口は次の順に進み、戻りません。

1. 機能の破棄通知を届ける（2.2 節）
2. 設定変更による作り直し（`isChangingConfigurations()` が真）なら、`Intent.makeRestartActivityTask` で
   ホストの起動を依頼する
3. `Process.killProcess(Process.myPid())` でプロセスを終わらせる

- 手順 1・2 で何が投げられても手順 3 へ進む（`finally` で手順 3 を必ず通す）。投げたまま戻ると
  `super.onDestroy()` へ進んで固まるか、未捕捉例外でクラッシュ扱いになる
- 入口はホストの `onDestroy` から UI スレッドで呼ぶ。provider の表へ足すのは provider の `onCreate`
  （プロセス開始時、UI スレッド）だけで、入口と並行しない
- 入口を呼ばない `MainActivity`（`eject/android/shell/**` で差し替えたもの等）は base と同じく固まる。
  `cargo fandhe` が生成する殻とカタログの殻は必ず呼ぶ

場面ごとの扱いは次のとおりです。判定に使うのは `isChangingConfigurations()` だけで、ほかの 2 つは区別しません。

| 場面 | 例 | 破棄通知 | 起動の依頼 | 次に開いたとき |
| --- | --- | --- | --- | --- |
| ふつうに閉じる | 最近のアプリから払う、`finish()` | 届ける | しない | 新しいプロセスでコールドスタート |
| OS による破棄 | 「アクティビティを保持しない」 | 届ける | しない | 戻ったとき OS が新しいプロセスでホストを作り直す |
| 設定変更による作り直し | `configChanges` で宣言できない変化（`assetsPaths`・壁紙の配色） | 届ける | する | 依頼した起動で、タスクを空にしてコールドスタート |

- ふつうに閉じた場合も終わらせます。プロセスを残すと、次に開いたときに 2 回目の `android_main` で同じ所で止まるためです
- OS による破棄では、`onSaveInstanceState` で OS に渡した状態が OS の記録に残り、作り直しの `onHostCreated` に
  届く見込みです（実機で確かめる項目。4 節）
- 設定変更による作り直しでは、保存状態と起動時の Intent（ディープリンク等）は引き継がれません。
  `makeRestartActivityTask`（`FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_CLEAR_TASK`）はタスクを空にして先頭から起動し直し、
  `savedInstanceState` は `null` になります。届くのはランチャーの
  Intent（`ACTION_MAIN`）で、`deliverIntents` は起動時の Intent として配ります。作り直しは `configChanges`
  （`crates/cargo-fandhe/src/native.rs` の `MAIN_ACTIVITY_CONFIG_CHANGES`）で避けるのが先で、本節は避けきれなかったときの扱いです

### 2.2 破棄通知を届ける

base では破棄通知が届いています。GameActivity の `onDestroy` が先頭で呼ぶ `AppCompatActivity.onDestroy()` の中で
`Activity.onDestroy()` が `ActivityLifecycleCallbacks.onActivityDestroyed` を流し、
`FeatureLifecycleProvider.onActivityDestroyed`
（`crates/fandhe-platform-android/android/java/com/fandhe/platform/FeatureLifecycleProvider.java`）が
`onHostDestroyed` を呼びます。止まるのはその後のネイティブの待ちです。

`super.onDestroy()` より前にプロセスを終わらせると、この経路に届きません。そこで終了の入口が、終わらせる前に
自分で届けます。

- `FeatureLifecycleProvider` は `onCreate` で `registerActivityLifecycleCallbacks` に自分を登録するとき
  （同ファイルの `onCreate`）、プロセス内の表にも自分を載せる。終了の入口は表の全 provider の `onHostDestroyed` を呼ぶ
- 届く位置は `MainActivity.onDestroy` の中で、OS の経路（`Activity.onDestroy()` の中）と同じく破棄の途中です。
  `isDestroyed()`・`isFinishing()`・`isChangingConfigurations()` は OS の経路と同じ値を返します
- 1 つの provider の `onHostDestroyed` が例外を投げても、残りの通知と終了へ進む（例外は型名だけをログに出す）
- 二重には届かない。終了の入口は戻らないため、`super.onDestroy()` の中の OS の経路には到達しない
- 届けるのは `FeatureLifecycleProvider` の派生だけ。ほかのライブラリが登録した `ActivityLifecycleCallbacks` には
  届かない（Activity より長く続く仕事を持たせない前提は 2.4 節）

採らなかった案:

- 終わらせる処理を `ActivityLifecycleCallbacks` の 1 つとして最後に登録し、OS の経路の中（全 provider の後）で終わらせる。
  `Application` が登録順に流すことは API 文書で保証されず、後から登録された callback は通知を受けない
- API 29 以降の `onActivityPreDestroyed` で届ける。minSdk は 24 で、24〜28 に届かない
- Rust 側の終了処理（`fandhe_runtime::teardown::run_exit`）を UI スレッドから回す。描画スレッドが動いたままで、
  登録された処理と競合する

### 2.3 機能 crate が前提にすること

- `onHostDestroyed` の直後にプロセスが終わる。後始末は `onHostDestroyed` の中で同期に済ませる。
  投げた非同期の処理（別スレッド・`Handler.post`・コールバック待ち）は終わらない
- `onHostDestroyed` は待たない（I/O の完了・`Future.get()`・`join`）。全 provider を UI スレッドで順に回すため、
  1 つが待つと base と同じく固まる。確定を待つ必要がある片付けは OS に任せる
- Rust 側で進行中の仕事（描画スレッド・ワーカー・effect）は途中で切れ、完了通知は届かない。永続化は途中で切れても
  壊れない書き方（一時名で書いて置き換える等）を前提にする
- プロセスが持つ資源（センサー・カメラ・マイク・`BroadcastReceiver` の登録・バインド中のサービス）は、
  終了で OS が解放する。`onHostDestroyed` で解放し損ねても漏れない
- 作り直しで新しい helper へ引き継ぐ経路は Android では働かない。新しいホストは新しいプロセスにできる。
  `isChangingConfigurations()` が真のときに片付けを飛ばす既存の分岐（`MicRecordHelper`・`SpeechRecognitionHelper`・
  `BiometricAuthHelper`）は、資源をプロセスと一緒に OS が解放するので漏れない。ただし進行中の操作は確定せずに失われる
  （`MicRecordHelper` の録音は止めずに戻るため、書きかけのファイルが残りうる）。新しく書く機能は引き継ぎを前提にしない
- OS による破棄の後に引き継ぐ経路（`MicRecordHelper` の `micOwnerOrphaned` 等、static に残して復元後の helper へ渡す形）も
  働かない。新しいプロセスでは static も Rust 側の要求の追跡も空になる。復元後に届いた結果（権限・撮影・選択）は、
  待っている要求が無ければ捨てる。嘘の完了を返さない
- OS 側に残るもの（出した通知・`AlarmManager`・`WorkManager`・ジオフェンス）は終了で消えない。片付けは OS の仕組みか
  次の起動での OS の観測に任せる（[device-bridge-contracts.md](device-bridge-contracts.md)）
- Rust 側の終了処理（`Teardown::on_exit`）は Android では走らない。base でも winit のループが返らず走っていない。
  `Teardown::on_android_recreate`（`reset_*`）は、`android_main` が 1 プロセスで 1 回しか呼ばれなくなるため、
  新しいプロセスの空の表を回すだけになる

### 2.4 同じプロセスのサービスへの影響

同じプロセスで動くサービス・レシーバ・ウィジェット provider は、ホストの破棄でプロセスと一緒に止まります。

- 機能 crate が宣言するサービス: `CallUiConnectionService`（call-ui）、`CarDisplayService`（car-display）、
  `NfcCardEmulationService`（nfc-card-emulation）、`QuickSettingsTileService`（quick-settings-tile）、
  `ScreenCaptureService`（screen-capture、前面サービス）。どれも `android:process` を指定していない
- base では UI スレッドだけが止まり、メインスレッドで動くコールバックは止まるが、別スレッドの仕事（音声・通話の音声・
  worker）は ANR で終わるまで続くことがある。本設計では破棄の時点で止まる。この差は 3 節の守らない範囲に入れる
- OS が必要なときに起こすもの（タイル・HCE・車載画面・レシーバ・ウィジェット）は、次の呼び出しで OS がプロセスを
  起こし直す。切れるのはその時点で進んでいた処理だけ
- `WorkManager` の実行中の仕事は途中で切れる。再実行は `WorkManager`（JobScheduler）に任せる
- 機能は、ホストより長く続く仕事を同じプロセスのサービスに持たせない。続けたいものは OS の仕組みへ預ける

## 3. 守らない範囲

- 古いホストの `onDestroy` より先に新しいホストが作られる場合（`am start -R`、`finish()` の直後に開き直す等）。
  GameActivity が新しい方の `onCreate` で古い方のネイティブを止めにいき、`MainActivity.onDestroy` より前で止まる。
  ホストは `singleTask`（`crates/cargo-fandhe/src/native.rs` の Manifest 生成）のため、2 つ並ぶ形は起きにくい
- ホストを閉じたときの通話（call-ui）・画面録画（screen-capture）・音声など、別スレッドで続いていた仕事の継続。
  プロセスと一緒に終わる。`ScreenCaptureService` は `START_NOT_STICKY` で、OS は起こし直さない
- ホストの上にアプリの別の Activity がある間にホストが OS に破棄された場合、上の Activity もプロセスと一緒に終わる
- 設定変更による作り直しでの保存状態・起動時の Intent の引き継ぎ（2.1 節）
- 起動の依頼が通らない場合。依頼の直後に自分を終わらせるため、通るかは OS 内部の順序に依存する（API 34 の
  エミュレータでのみ確認、それより前は未確認）。背景からの起動の制限は、作り直しが見えている間に起きるため通常は
  該当しない見込み。どちらで通らなくても止まらずに終わり、利用者が開き直せる

winit がループを抜けて `android_main` が返るようになったら、本書の終了の入口を外し、同じプロセスで作り直す形へ戻します。

## 4. 確かめ方（#1693）

- 生成する殻（`crates/cargo-fandhe/src/run/android.rs`）とカタログの殻
  （`platforms/android/.../MainActivity.java`）の `onDestroy` が、`super.onDestroy()` より前に終了の入口を呼ぶこと
- 終了の入口が「全 provider の `onHostDestroyed` → 作り直しなら起動の依頼 → プロセスの終了」の順であること。
  provider や起動の依頼が例外を投げても、残りの通知と終了へ進むこと
- エミュレータで、2.1 節の 3 場面それぞれ固まらずに描画されること、`onHostDestroyed` が届くこと（logcat）、
  OS による破棄の後に戻ったとき保存状態が `onHostCreated` に届くか（繰り返しの作り直しで記録が捨てられないよう、
  間隔を空けて試す）

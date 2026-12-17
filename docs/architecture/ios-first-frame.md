# iOS の最初の描画を早める包み

- 対応: Issue #2162（iOS の起動で、最初の描画が scene の活性化まで待たされる）
- 関連: `crates/fandhe-platform-apple/ios/fandhe_ios_scene.m`（UIScene 化シム）、
  `crates/fandhe-render-egui/src/launch.rs`（`run_ios`）

本書は、iOS の起動で最初の `resumed` を早めるために `run_ios` が eframe を包む仕組みの契約
（守る範囲・状態遷移・終了の扱い・保守の決まり）を定めます。

## 1. 前提（変えられないもの）

- winit 0.30.13 の iOS は、最初の `resumed` を didBecomeActive まで出しません。窓・GPU・egui の `Context` は
  eframe が `resumed` の中で作るため、最初の描画は scene の活性化まで待たされます（シミュレーターで約 150 ms）
- 上流の winit 0.31 系は didFinishLaunching の直後に出しますが、eframe 0.33 は winit 0.30 に固定です
- winit・eframe を取り込む・fork する形は、`[patch]` が最上位の workspace でしか効かないため、
  git や crates.io で fandhe を使う利用者のアプリに届きません。fandhe の側で eframe を包みます
- eframe 0.33 は `create_native`（自前の `EventLoop<UserEvent>` に載せる `ApplicationHandler`）を公開しています
- winit の iOS は、`about_to_wait` の中で redraw を積むと assert で落ちます。`user_event` の中なら同じ周回で
  描画まで進みます
- winit の iOS は `ActiveEventLoop::exit()` を無視し、`exiting()` は常に false です

## 2. 契約

### 2.1 合図（`fandhe-platform-apple`）

- `ios_scene_on_first_foreground(callback)` は、application ロールの scene の最初の
  `UISceneWillEnterForegroundNotification` で `callback` を 1 回だけ呼び、購読を外します
- 外部ディスプレイのロールの scene の通知では呼びません
- `callback` は main thread から同期に呼ばれます。登録は最初の 1 回だけが効き、2 回目以降は無視します
- 本物の通知を受けるだけで、ほかの observer（端末機能）の受け取りを変えません
- willEnterForeground は前面へ出るときだけ来ます。通知・BGTask による背面での起動では呼ばれず、
  背面で窓も GPU も作りません。背面で起動した後に初めて前面へ出たときは、そのときに 1 回呼ばれます
- scene を使わない構成（Info.plist に `UIApplicationSceneManifest` が無い）では呼ばれず、今までどおり
  didBecomeActive で始まります

### 2.2 状態遷移（`fandhe-render-egui` の `run_ios`）

`run_ios` は `UIApplicationMain` より前（event loop を回す前）に合図を登録し、callback は `EventLoopProxy` で
`UserEvent` を 1 つ送ります。包みは「`resumed` を呼んだか」を 1 つだけ持ちます。

| 来たもの | まだ呼んでいない | もう呼んだ |
| --- | --- | --- |
| 合図の `user_event` | `resumed` を先に呼び、それから eframe へ渡す。「もう呼んだ」へ移る | eframe へ渡すだけ |
| OS の `resumed` | eframe へ渡す。「もう呼んだ」へ移る | eframe へ渡す（2 回目。eframe 0.33 の iOS では再描画の要求だけ） |
| ほかのイベント | eframe へ渡す | eframe へ渡す |

- 「もう呼んだ」から戻る遷移はありません。OS の `resumed` が合図より先に来たら、後の合図で `resumed` を送り直しません
- 早めるのは起動の 1 回だけです。復帰（2 回目以降の willEnterForeground）では早めません
- 最初の `resumed` より前に届く `UserEvent` は合図だけです。eframe は再描画の送り口を `resumed` の中で作ります
- `about_to_wait` から `resumed` を呼びません（1 章の assert）
- すべて main thread の event loop の中で起き、並行には起きません

### 2.3 終了の扱い

`create_native` では、eframe の終了要求（`event_loop.exit()`）を winit の iOS が無視します。`run_native` と同じく
`exit(0)` で終わるよう、包みが次のときにプロセスを終えます。

- アプリが閉じられた（`ViewportCommand::Close` などで eframe が `on_exit` を呼んだ）: ログを出し、保存してから終える
- 窓か GPU の初期化に失敗した（`resumed` を呼んだ後に、アプリを作る creator が呼ばれていない）: ログを出して終える。
  creator は `resumed` の中で同期に呼ばれ、初期化の最後の段なので、呼ばれていなければ失敗です

初期化の後の描画の失敗（eframe がエラーを返して終了を求める場合）は、`run_native` は終えますが、
包みは終えません（eframe の結果を外から読めないため）。

### 2.4 利用者に見える違い

- アプリの最初の `update` は scene が inactive のうちに呼ばれます。起動直後に前面（active）を条件にする
  OS の呼び出し（アプリ内レビューの依頼など）は、最初のフレームでは前面の scene が無い扱いになることがあります
- タップなどの操作は active になってから届くため、操作から呼ぶ場合は変わりません

## 3. 保守の決まり

- eframe を上げる PR で次の 3 点を見ます
  - `create_native` があるか
  - 包みが `ApplicationHandler` の全メソッドを eframe へ渡しているか（足されたメソッドの渡し漏れ）
  - iOS で `resumed` が 2 回呼ばれても安全か、最初の `resumed` より前に `UserEvent` が届かないか
- eframe が winit 0.31 以降へ上がったら、包みと合図を消して `run_native` へ戻します。上流は didFinishLaunching で
  出すため背景起動でも窓を作ります。戻す前に背景起動を確かめます

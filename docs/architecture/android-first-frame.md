# Android の最初の描画を早める包み

- 対応: Issue #2207（Android の起動で、窓を待つ間に GPU の用意が始まっていない）
- 関連: `crates/fandhe-render-egui/src/android_start.rs`、`crates/fandhe-render-egui/src/launch.rs`（`run_android`）、
  [android-process-lifecycle.md](android-process-lifecycle.md)、[ios-first-frame.md](ios-first-frame.md)（iOS の同じ種類の包み）

本書は、Android の起動で GPU の用意を窓より先に始めるために `run_android` が eframe を包む仕組みの契約を定めます。

## 1. 前提（変えられないもの）

- eframe 0.33 は、GPU（instance・adapter・device）を最初の `resumed` の中で直列に作ります。winit 0.30 の Android は
  `resumed` を窓が来たとき（`InitWindow`）に出すため、`android_main` から窓までの間（エミュレーターで約 11 ms）は待つだけです
- Activity の `onStart`・`onResume` は、`android_main` のスレッドの応答を UI スレッドで待ちます。
  このスレッドを GPU の用意で塞ぐと窓が遅れるため、用意は別スレッドで行います
- Vulkan の仕様（`VK_KHR_android_surface`）は、Android のすべての物理デバイスとキューファミリーに、任意の窓へ
  表示できることを求めています。そのため、adapter を窓より先に選べます
- `eframe::create_native` は `wgpu_setup` を呼び出しの時点で受け取り、`&EventLoop` を要します。
  event loop のコールバックの中からは呼べません

## 2. 契約

### 2.1 起動の順序

1. `run_android` は GPU のスレッドを始め、すぐに event loop を回して最初の `resumed` を待つ
2. `resumed` が来たら GPU のスレッドの終わりを待ち、出来た instance・adapter・device を eframe へ渡す（`WgpuSetup::Existing`）
3. eframe を同じ event loop に載せ、次の周回の頭（`new_events`）で、受けておいた `resumed` を 1 回だけ渡す

- `new_events` は、winit が各周回で OS のイベントより前に呼びます。ここで渡すため、窓の直後に来るフォーカスのイベントは
  eframe が窓を作った後に届きます。取りこぼすと、egui がフォーカスの無い状態のままになります
- 2 から 3 の間は event loop を回さないため、その間に `suspended` が挟まることはありません
- 2 回目以降の `resumed`・`suspended`（ホームへ出て戻るなど）は、そのまま eframe へ渡します
- 最初の `resumed` より前のイベントは eframe へ渡しません（窓が無く、eframe も扱わないため）

### 2.2 作るもの

- 渡す instance・adapter・device は、eframe が自分で作る場合（`WgpuSetupCreateNew`）と同じ設定で作ります。
  バックエンドは Vulkan 固定です（REQ-1）
- 先に作れなかったとき（スレッドを作れない・adapter が無い・panic）は、今までどおり eframe に作らせます
- GPU のスレッドは起動ごとに 1 つで、窓が来たら必ず終わりを待ちます（途中で捨てない）。待つ時間は、eframe が
  `resumed` の中で GPU を作る時間を超えません。窓が来ないまま（画面が消えている間の起動など）なら、作ったものを持って窓を待ちます

### 2.3 終了と失敗

- アプリが閉じられたとき（`ViewportCommand::Close` など）の `on_exit` の呼び出しと、event loop を終える時期は、
  `run_native` と同じ eframe の処理のままです。包みは終える判断をしません。
  プロセスの終わりは android-process-lifecycle.md のとおりです
- event loop が終わったとき、アプリを作る creator が呼ばれていなければ、窓か GPU の初期化に失敗したとみなして
  `Err` を返します。呼ばれていれば `Ok` を返します
- 初期化の後の描画の失敗も `Ok` になります（`create_native` では eframe の結果を外から読めないため。`run_native` は `Err` でした）

## 3. 保守の決まり

- eframe か winit を上げる PR で次の点を見ます
  - `create_native` と `WgpuSetup::Existing` があるか
  - 包みが `ApplicationHandler` の全メソッドを eframe へ渡しているか（足されたメソッドの渡し漏れ）
  - `new_events` が、各周回で OS のイベントより前に呼ばれるか
  - eframe の `CreateNew` が adapter・device を作る設定と、`create_gpu` の設定が同じか
- eframe が GPU の用意を窓より先に始めるようになったら、包みを消して `run_native` へ戻します

## 4. 採らなかった形

エミュレーターで比べた値は #2207 のコメントにあります。

- `.so` を読んだ直後（`JNI_OnLoad`）から始める: `android_main` から始める形より速くならず、`unsafe` の入口が増える
- 別スレッドで作って捨て、ドライバだけを温める: 包みは要らないが、今までとの差が揺れに埋もれた

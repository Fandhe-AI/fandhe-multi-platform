//! fandhe-multi-platform の Web 共通層（TASK-21.4 / Issue #1185、REQ-21）。
//!
//! 端末機能の Web 実装が共有する部品を、DOM レンダラ（`fandhe-web-dom`）から切り出した crate。
//! `fandhe-platform-android` / `fandhe-platform-apple` と同じ位置づけで、機能 crate（`fandhe-cap-*`）が
//! 依存できるよう workspace 内の他 crate（`fandhe-core` を含む）に依存しない。
//!
//! # 公開するもの
//!
//! - 機能向け（`wasm32`）: [`Applier`]・[`WebEffect`]（状態の書き戻し）、[`patch_paragraphs`]（文だけの書き換え）、[`is_live`]・[`root_of`]
//!   （マウントの生存確認）、[`on_mount_release`]（破棄時の解放の登録）、[`query_permission`]、
//!   隠した input の土台（[`open_file_input`]・[`open_color_input`]・[`close_input`]・[`read_file`]）、
//!   カメラの土台（[`open_camera`]・[`Camera`]）、音声の土台（[`open_audio`]・[`play_audio`]・[`Audio`]）、
//!   Service Worker の土台（[`service_worker_available`]・[`register_service_worker`]・[`find_service_worker`]・
//!   [`wait_service_worker_active`]）、`fetch` の応答の本文を上限つきで読む土台（[`read_body_limited`]・[`BodyError`]）
//! - レンダラ向け（`wasm32`）: [`register_mount`]・`Applier::new`
//! - 全ターゲット: [`query_param_bytes`]（URL クエリの復号、純関数）・[`media_pref`]（`matchMedia` の結果の写像、純関数）・
//!   [`camera_error_from_name`]（カメラの例外の分類、純関数）・[`play_error_from_name`]（`play()` の例外の分類、純関数）・
//!   [`png_data_url`]（画素の PNG data URL 化、純関数）・[`service_worker_error_from_name`]（Service Worker まわりの例外の分類、純関数）
//!
//! # `web-sys` の feature
//!
//! 本 crate は自分が使う分だけ宣言する。機能 crate は自分が使う feature を自分の `Cargo.toml`
//! （`wasm32` の target 依存）に書く。Cargo が和集合にするため、共通層へ集める必要はない。
//!
//! # 機能を crate へ移すとき（解放フック）
//!
//! 破棄時の `release_mount` は、機能 crate が effect の入口で `on_mount_release("<id>", release_mount)`
//! を呼んで登録する（`fandhe-web-dom` に残る機能は無い。#1521 で最後の autofill-otp を移した）。
//!
//! # 隠した input 要素（#1515 で足す土台）
//!
//! 隠した `<input>` でブラウザの選択画面を開く 5 crate（file-picker と同じ crate の tsv-parse・photo-picker・barcode-scan・
//! video-capture・color-picker）が共有する土台を、本 crate の `hidden_input`（`wasm32` 専用）に置く。
//! 各機能はこれを使い、`<input>` の生成・購読・解放を自分で書かない。
//!
//! - 持ち主: 入力は「機能の id（`&'static str`）+ 持ち主（画面のマウント id か、公開入口）」の組で引く。同じ組の入力は 1 つだけで、
//!   残っていれば新しく開く前に解放する（古い完了の手は呼ばない）
//! - 開く: `open_file_input`（`type=file`・`hidden` 属性・`accept`・任意の `capture`）と `open_color_input`（`type=color`・初期値。
//!   `showPicker()` に要るため `hidden` にせず 1px・透明にする）。どちらも要求のたびに新しく作って `document.body` 直下へ足し
//!   （マウントの root は再描画で作り直されるため置かない）、購読してから `showPicker()`（color で有れば）か `click()` を同期で呼んで戻る。
//!   `click()` の前に `await` を挟まない（transient activation。画面ではボタンの click から、`#[fandhe::main]` ではボタンを押したフレームの
//!   中で呼ぶ）。`document.body` が無い・要素を作れない → `Err`。color で `type` を読み戻して `color` でない → `Err(Unsupported)`。
//!   `showPicker()` の例外 → `Err`。`Err` のときは足した要素・購読を残さない
//! - 確定は 1 回だけ: file は `change`（1 つ目の `File`、空なら `None`）か `cancel`（`None`）、color は `change`（`value`）で確定する。
//!   受けたコールバックの中では何も捨てず、`spawn_local` へ移ってから記録を表から外し、要素を DOM から除き、購読を外し、`Closure` と
//!   完了の手が捕まえた値を drop し、その後で完了の手を呼ぶ。確定の後に表へ何も残さない（#1599 の取り残しを繰り返さない）
//! - 閉じる: `close_input(id, 持ち主)` は記録を外して同じ後片付けをし、完了の手を呼ばずに drop する。ブラウザの選択画面はページから
//!   閉じられないため、閉じた後に選ばれた値は届かない。画面のマウントの持ち主の入力は、土台が自分で `on_mount_release` に登録した
//!   解放で、そのマウントの分だけを閉じる（機能 crate が書き漏らしても残らない）
//! - 読む: `read_file(file, max_bytes)` は `File::size()` で上限を確かめてから `arrayBuffer()` を待ち、読んだ長さをもう一度確かめて
//!   `Vec<u8>` を返す（上限超過と読み取り失敗を分けて返す）。ファイル名・中身・例外の `message` はログへ出さない
//! - 期限・タイマーは張らない。`pagehide`・`visibilitychange` でも閉じない（移す前と同じ）。`cancel` を出さないブラウザでは file が
//!   確定しないため、持ち主が閉じる
//! - 守らない範囲: ブラウザが選択画面を開かない・2 つ目を開かない場合（確定しないまま残り、持ち主が閉じる）、複数タブ
//! - 新しい依存は足さず（`web-sys` の feature だけ）、`unsafe` も使わない
//!
//! # カメラの映像（#1516 で足す土台）
//!
//! `getUserMedia` でカメラの映像を受ける 2 crate（camera-capture・camera-preview-stream）が共有する土台を、本 crate の `camera`
//! （`wasm32` 専用）に置く。各機能はこれを使い、ストリーム・`<video>`・縮小用の `<canvas>` の生成と解放を自分で書かない。
//! 開始の時機・`pagehide` と `visibilitychange` の扱い・期限・結果の写像は機能ごとに違うため、各 crate に残す。
//!
//! - 開く: 先に secure context・`navigator.mediaDevices.getUserMedia` が関数として在ることを確かめ、無ければ `Err(Unsupported)`
//!   （許可・カメラの有無は事前に問い合わせない）。`getUserMedia({ video, audio: false })` を呼び、`video` は `true` か
//!   `{ facingMode: { ideal: "environment" } }`（背面を優先し、無ければ既定のカメラ）を呼び出し側が選ぶ（今の 2 画面の違いを保つ）。
//!   resolve でストリームを 1 つ持つ値（以下「カメラ」）を返す
//! - 開く失敗: reject・同期例外の `name` だけを読み、許可なし（`NotAllowedError`・`PermissionDeniedError`）・カメラなし
//!   （`NotFoundError`・`OverconstrainedError`・`DevicesNotFoundError`）・使用中（`NotReadableError`・`TrackStartError`）・
//!   非対応（`NotSupportedError`・`SecurityError`）・それ以外に分ける純関数を置く（ブラウザに触れないので native でも試験する）。
//!   各 crate はこの分類を自分の失敗の型へ写す（camera-capture が旧名の `DevicesNotFoundError`・`TrackStartError` を新名と同じに
//!   扱うようになるほかは、今の 2 画面の写像を変えない）
//! - カメラ: DOM に入れない `<video muted playsinline>` へ `srcObject` で流し、`play()` の Promise を返す。フレームは、渡された
//!   寸法の `<canvas>`（`willReadFrequently`。カメラごとに 1 つ作って使い回す）へ `drawImage` してから `getImageData` で RGBA を読む。
//!   寸法は呼び出し側が検証してから渡す。`videoWidth`・`videoHeight`・`readyState` とトラックの `mute`・`unmute`・`ended` の購読も
//!   カメラ経由で読む
//! - 解放: カメラの drop で、購読を外し、`pause()`（待ち中の `play()` の Promise を確定させる）→ `srcObject` を外す → 全トラックを
//!   `stop()`（ブラウザのカメラ使用中の表示が消える）の順に後片付けする。どの経路も drop 1 か所を通す。開く途中で要らなくなった
//!   要求（discard・取り消し・`pagehide`・session やマウントの破棄のどれでも）は、resolve したストリームをその場で止める
//! - 寸法の検証・縮小・サムネイル化は機能 crate と `fandhe-core` の既存の純関数に残す（土台は `fandhe-core` に依存しない）
//! - 画素を PNG の data URL にする部品 [`png_data_url`] は、camera-preview-stream の画面がフレームを `Applier::apply_in_place` で
//!   書き換えるのに要るため、幅・高さ・RGBA を受け取る全ターゲットの純関数として本 crate に置く（寸法 0・長さが合わなければ `None`）。
//!   `fandhe-web-dom` の `dom_tree` もこれを呼ぶ
//! - [`open_camera`] が同期で返す `Err(Unsupported)` は API が無いこと、返した `Future` の `Err(Unsupported)` は
//!   `NotSupportedError`・`SecurityError` を表す（camera-preview-stream は前者だけを「この環境では使えない」にする）
//! - 期限・タイマーは張らない（フレーム待ちの期限は camera-capture が持つ）。画素・デバイス名・トラックのラベル・例外の `message` は
//!   ログへ出さない。新しい依存は足さず（`web-sys` の feature だけ）、`unsafe` も使わない
//!
//! # WAV を鳴らす `<audio>`（#1517 で足す土台）
//!
//! 実行時に作った WAV を `<audio>` で鳴らす 2 crate（media-playback・media-cast）が共有する土台を、本 crate の `audio`
//! （`wasm32` 専用）に置く。各機能はこれを使い、Blob・blob URL・`<audio>` の生成と解放を自分で書かない。
//! `pagehide` と `visibilitychange` の扱い・期限・結果の写像は機能ごとに違うため、各 crate に残す。now-playing-controls と
//! picture-in-picture は `<audio>` を持たないので使わない。
//!
//! - 開く: WAV のバイト列から `audio/wav` の Blob と blob URL を作り、`<audio>` の `src` に渡す。`loop` の有無と、`document.body`
//!   直下へ不可視で足すか DOM に入れないかは呼び出し側が選ぶ（今の 2 画面の違いを保つ）。バイト数の上限は呼び出し側が先に確かめる。
//!   `Err` のときは作りかけの要素・URL を残さない
//! - 再生: `play()` を同期に呼んで Promise を返す（transient activation を保つため、呼び出し側はボタンを押した処理の中で呼ぶ）。
//!   reject・同期例外の `name` だけを読み、ブロック（`NotAllowedError`）・中断（`AbortError`）・非対応（`NotSupportedError`）・
//!   それ以外に分ける純関数を置く（ブラウザに触れないので native でも試験する）。各 crate はこの分類を自分の型へ写し、今の 2 画面の
//!   写像を変えない
//! - 購読: 要素の `ended`・`error`・`pause` は土台が持ち、呼び出し側のコールバックへ渡す。`window`・`document` の購読は持たない
//! - 解放: drop 1 か所で、購読を外す → `pause()`（待ち中の `play()` の Promise を確定させる）→ `src` を外す → DOM から除く →
//!   blob URL を revoke の順に後片付けする。media-cast の `disableRemotePlayback` は drop の前に呼び出し側が立てる
//! - 期限・タイマーは張らない。例外の `message` はログへ出さない。新しい依存は足さず（`web-sys` の feature だけ）、`unsafe` も使わない
//!
//! # Service Worker の登録（#1518 で足す土台）
//!
//! 専用の Service Worker を登録する 2 crate（background-task・background-download）が共有する土台を、本 crate の `service_worker`
//! （`wasm32` 専用）に置く。`fandhe-web-dom` の `background_download.rs` が `background_task.rs` の `wait_until_active` と
//! エラーの変換を借りていたのを寄せたもので、移した後に機能 crate どうしを依存させないため。保存先（IndexedDB・Cache Storage）・sync tag・
//! Background Fetch の扱いは機能ごとに違うため、各 crate に残す。
//!
//! - 前提: secure context で `navigator.serviceWorker` があるかを確かめる関数を置く。機能ごとの API（`SyncManager` など）の有無は
//!   呼び出し側が足して確かめる
//! - 登録: スクリプトの URL と scope を受け取り、`register(url, { scope })` が返す登録をそのまま返す（`container.ready()` は
//!   ページを制御する別の登録を返しうるので使わない）。scope は既存の Service Worker と重ならない専用のサブパスを呼び出し側が渡す。
//!   登録済みの scope の登録を探す関数（`getRegistration(scope)`。無ければ `None`、登録を作らない）も置く
//! - 待つ: 登録の `active` が埋まるまで 50 ms の `setTimeout` で最大 100 回確かめ、埋まらなければ失敗（`Instant` は使わない）。
//!   待ちの `Closure` は 1 回限りで、発火すると解放される
//! - 失敗の分類: 例外の `name` だけを読み、非対応（`SecurityError`）・許可なし（`NotAllowedError`）・それ以外に分ける純関数を置く
//!   （ブラウザに触れないので native でも試験する）。`sync.register()`・`backgroundFetch.fetch()` の reject も同じ分類を使い、
//!   各 crate が自分の型へ写す（今の 2 画面の写像を変えない）
//! - Service Worker のスクリプトは各機能 crate の `web/` に置き、機能の宣言の `web.files` で `cargo fandhe build --os web` が
//!   成果物の直下へ写す（`fandhe-gallery` の DOM 出力は `scripts/web/build-wasm-dom.sh` が機能 crate から写す）
//! - 登録の解除はしない（ページを閉じても動かすのが目的）。例外の `message` はログへ出さない。新しい依存は足さず（`web-sys` の
//!   feature だけ）、`unsafe` も使わない
//!
//! # 応答の本文の上限つきの読み取り（#1483 で足す土台）
//!
//! `fetch` の応答の本文を読む 2 crate（http-get・http-request）が共有する土台を、本 crate の `http_body` に置く
//! （http-request.md §9・§13）。`Content-Length` を読む前に確かめ、本文は `ReadableStream` でチャンクごとに数えながら読み、
//! 上限を超えるチャンクはコピーする前に打ち切る（`AbortController` を `abort` し、reader も `cancel`）。上限ちょうどは通す。
//! 期限のタイマー・`fetch` の組み立て・失敗の写像は機能ごとに違うため、各 crate に残す。本文はログへ出さない。
//!
//! # 起動時の入力・manifest（#1519 では土台を足さない）
//!
//! url-scheme・app-shortcuts・share-receive・file-association の 4 機能を移すとき、共有するのは既存の [`query_param_bytes`] だけで、
//! 新しい土台は足さない。クエリを読むのは url-scheme（`url`）と share-receive（`share_text`・`share_url`）で、キーが重ならず、
//! 公開入口の share-receive が消すのは自分のキーだけなので（DOM 出力の画面はページに 1 画面）、`location.search` を 1 か所で
//! 覚えておく必要は無い。`launchQueue` は
//! file-association だけ、`link[rel=manifest]` の有無は app-shortcuts だけが読むため、それぞれの機能 crate に置く。
//! 2 つ目の利用者が出たら本 crate へ移す（`setConsumer` はページに 1 つなので、`launchQueue` は特に重ねて登録しない）。
//!
//! # WebXR（#1520 では土台を足さない）
//!
//! ar と ar-camera-view は同じ機能 crate（`fandhe-cap-ar`）で、Web の実装も 1 つ（映像はブラウザが合成する）。WebXR を使う
//! crate が 1 つなので、セッションの要求・XR 用の WebGL 層・`getViewerPose`・例外の分類は `fandhe-cap-ar` の `web.rs` に置き、
//! 本 crate には足さない。使うのは既存の `Applier`・`is_live`・`root_of`（`dom-overlay` の root）・`on_mount_release` だけ。
//! 2 つ目の利用者が出たら本 crate へ移す。
//!
//! # DOM 要素に依存する 5 機能（#1521 では土台を足さない）
//!
//! 印刷用ブロック（print・print-screen は同じ crate）、`window` の Pointer Events（pen-stylus）、Drag and Drop の購読
//! （drag-drop）、入力欄の `autocomplete` と WebOTP（autofill-otp）は、どれも使う crate が 1 つなので各機能 crate の `web.rs` に
//! 置き、本 crate には足さない。使うのは既存の `Applier`・`root_of`（print-screen の複製元）・`on_mount_release` だけ。
//!
//! # 守る範囲
//!
//! 1 ページ内の単一スレッド（`wasm32`）。複数タブ・複数ページ間の整合は範囲外。
//!
//! `#![forbid(unsafe_code)]`: `wasm-bindgen` の `Closure` は safe API で、本 crate は `unsafe` を要求しない。

#![forbid(unsafe_code)]

mod audio;
mod camera;
#[cfg(any(target_arch = "wasm32", test))]
mod http_body;
mod media;
mod png;
mod query;
mod service_worker;
pub use audio::{PlayError, play_error_from_name};
pub use camera::{CameraError, camera_error_from_name};
pub use media::media_pref;
pub use png::png_data_url;
pub use query::query_param_bytes;
pub use service_worker::{ServiceWorkerError, service_worker_error_from_name};

#[cfg(target_arch = "wasm32")]
pub use audio::{Audio, AudioEvent, AudioOpenError, AudioPlacement, open_audio, play_audio};
#[cfg(target_arch = "wasm32")]
pub use camera::{Camera, CameraFacing, TrackEvent, open_camera};
#[cfg(target_arch = "wasm32")]
pub use http_body::{BodyError, read_body_limited};
#[cfg(target_arch = "wasm32")]
pub use service_worker::{
    find_service_worker, register_service_worker, service_worker_available,
    wait_service_worker_active,
};

#[cfg(any(target_arch = "wasm32", test))]
mod release_hooks;

#[cfg(target_arch = "wasm32")]
mod hidden_input;
#[cfg(target_arch = "wasm32")]
mod mount;
#[cfg(target_arch = "wasm32")]
mod permission;

#[cfg(target_arch = "wasm32")]
pub use hidden_input::{
    InputOwner, OpenError, ReadError, close_input, open_color_input, open_file_input, read_file,
};
#[cfg(target_arch = "wasm32")]
pub use mount::{
    Applier, CanvasPatch, RenderTrigger, WebEffect, is_live, on_mount_release, patch_paragraphs,
    register_mount, root_of,
};
#[cfg(target_arch = "wasm32")]
pub use permission::query_permission;

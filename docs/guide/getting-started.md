# はじめてのアプリ

- 対応: #1204、REQ-21 / TASK-21.5

fandhe でアプリを新しく作り、端末機能を足し、各 OS で動かして配布物を作るまでの手順です。
本書のコマンドとコードは、リポジトリの外の新しいディレクトリで本書どおりに写して確かめました（13 節）。

v1 前のため API は変わることがあります（変更と移行手順は `CHANGELOG.md`、版の上げ方は `docs/architecture/versioning-policy.md`）。
依存は crates.io の版で書きます（公開前の変更を試すときは 2.1 節の git）。
iOS の `cargo fandhe run`・`build` はシミュレータ向けです。実機は `--device` と署名が要ります（8.5 節）。

## 1. 前提

| 対象 | 要るもの |
| --- | --- |
| 共通 | rustup・cargo（stable）。最低版は Rust 1.88。本書は Rust 1.99.1 で確かめた（当時はリポジトリも 1.99.1 に固定。2026-11-28 から stable に追従） |
| macOS | Xcode（コマンドラインツールを含む） |
| iOS | Xcode（コマンドラインツールだけでは足りない。`xcode-select` で選ぶ）・iOS のシミュレータ、Rust の iOS シミュレータ target |
| Linux | `build-essential`・`pkg-config`。実行には `libxcursor1`・`libxi6`・`libxkbcommon-x11-0`（Ubuntu/Debian の例） |
| Web | target `wasm32-unknown-unknown`、`wasm-bindgen` CLI（版はアプリの `Cargo.lock` と同じ）。`--release` は `wasm-opt`（binaryen） |
| Android | Android SDK（`ANDROID_HOME`）・NDK・`cargo-ndk`・`gradle`（PATH。wrapper は使わない）・JDK 17 以上・`adb`、Rust の Android target |

Android の Gradle・SDK platform・build-tools・NDK の版は、リポジトリの `scripts/android/versions.env` に合わせます（生成する Gradle プロジェクトがその版を前提にします）。

足りないものは `cargo fandhe run`・`build` が実行前に全件を 1 行ずつ、直し方つきで出します。環境は変えません。

Android の JDK・SDK・NDK・Gradle は、リポジトリを clone して揃えることもできます（Linux x86_64 と Apple silicon の Mac。
`docs/environment/android-ndk-gradle-setup.md`）。2 行目は `JAVA_HOME`・`ANDROID_HOME`・`PATH` を通すもので、新しいシェルごとに実行します。
エミュレータは入りません。

```sh
bash <clone 先>/scripts/android/setup-android-env.sh
source <clone 先>/scripts/android/android-env.sh
```

## 2. `cargo fandhe` を入れる

```sh
cargo install cargo-fandhe --version '^0.3' --locked
```

アプリの `fandhe` と同じ `0.<minor>` を入れます（`docs/architecture/versioning-policy.md` 1 節）。

`cargo fandhe check`・`gen`・`run`・`build`・`verify-scope` が使えるようになります。
リポジトリを clone してあれば `cargo install --path <clone 先>/crates/cargo-fandhe --locked` でも入ります。

### 2.1 公開前の変更を使う（git）

`main` に入ってまだ版を区切っていない変更（`CHANGELOG.md` の `[Unreleased]`）を試すときは、git から入れて依存も git で書きます。
`cargo fandhe` と、アプリが依存する fandhe の crate はすべて同じ `rev` にします。本書のほかの節の `version = "0.3"` は、
`git = "https://github.com/Fandhe-AI/fandhe-multi-platform", rev = "<コミット>"` に置き換えます。

```sh
cargo install --git https://github.com/Fandhe-AI/fandhe-multi-platform --rev <コミット> cargo-fandhe --locked
```

## 3. 新しいアプリを作る

```sh
cargo new --lib my-app
cd my-app
touch src/main.rs
```

`rust-toolchain.toml` を置いて toolchain を揃えます（リポジトリと同じく stable に追従させる例）。

```toml
[toolchain]
channel = "stable"
```

`Cargo.toml` です。

```toml
[package]
name = "my-app"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
fandhe = "0.3"

[package.metadata.fandhe-app.ios]
bundle-id = "com.example.myapp"

[package.metadata.fandhe-app.macos]
bundle-id = "com.example.myapp"

[package.metadata.fandhe-app.android]
application-id = "com.example.myapp"
```

- `cdylib` は Android と Web が読み込む形です。`rlib` は `src/main.rs`（デスクトップ・iOS の実行体）から使うためです
- `version` は数字とドットだけにします（iOS の版になるため、`1.0.0-rc.1` は `gen` が拒否します）
- `bundle-id` は iOS の Info.plist に要ります。iOS を出さないアプリでも、`gen` は無ければ止まります
- macOS の `bundle-id` は `cargo fandhe run|build --os macos` に要ります（`.app` の Info.plist に入ります。8.1 節）
- `application-id` は `cargo fandhe run|build --os android` に要ります
- clone したリポジトリを使うなら `fandhe = { path = "<clone 先>/crates/fandhe" }` と書きます

`.gitignore` に `gen/`（`cargo fandhe gen` の出力。毎回作り直します）と、署名鍵（9.1 節）の取り違えを防ぐ `*.jks`・`*.keystore` を足します。

```text
/target
/gen
*.jks
*.keystore
```

## 4. 画面を作る

`src/lib.rs` です。状態の型・状態から画面を作る関数・画面を返す入口の 3 つを書きます。

```rust
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use fandhe::app::{ProxyApp, ProxyAppDyn};
use fandhe::{Screen, WidgetId, egui};

/// 画面の状態。
#[derive(Default)]
pub struct Counter {
    count: u32,
}

fn increment(s: &mut Counter) {
    s.count += 1;
}

/// 状態から画面を作る。ボタンの処理は状態を書き換える関数で渡す。
fn screen(_: &Counter) -> Screen<Counter> {
    Screen::new("カウンター")
        .dynamic_text(|s: &Counter| format!("押した回数: {}", s.count))
        .button(WidgetId::from_raw(1), "押す", increment)
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    Box::new(ProxyApp::with_screen_fn(ctx, screen, Counter::default()))
}
```

`src/main.rs` です。lib 名は package 名の `-` を `_` にしたものです。

```rust
// Windows の release で、窓の後ろにコンソール窓を出さない。debug はログを見るためにコンソールを残す。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> Result<(), fandhe::app::LaunchError> {
    my_app::main()
}
```

- 先頭の `windows_subsystem` の行は `src/main.rs` に書きます。crate の先頭に置く属性なので、`#[fandhe::main]` からは出せません。
  書かないと、Windows では release の exe・パッケージ（8.4 節）でもコンソール窓が開きます
- `#[fandhe::main]` は、デスクトップと iOS の `main`、Android の `android_main`、Web の `start` を生成します。
  付ける関数の名前は `main` 以外にします
- `dynamic_text` の閉包には引数の型（`&Counter`）を書きます。画面の先頭の部品だと型を推論できず、コンパイルエラーになります
- 複数の画面は `fandhe::app::Menu` で組みます（`docs/architecture/consumer-app-structure.md` 3.3 節）

デスクトップで起動します。

```sh
cargo fandhe run
```

`cargo run` でも同じです。ウィンドウに「カウンター」の画面が出ます。

## 5. 端末機能を足す

端末機能は `fandhe` の feature で選びます。feature 名は対応表の id（`docs/device/capabilities/<id>.json` のファイル名）で、
一覧は `crates/fandhe/Cargo.toml` の `[features]` にあります。選んだ機能は `fandhe::<id の - を _ にした名前>` で使えます。

接続状態（`network-status`）を足す例です。`Cargo.toml` の依存を次にします。

```toml
fandhe = { version = "0.3", features = ["network-status"] }
```

`src/lib.rs` を次にします。端末機能は effect（毎フレーム呼ばれる関数）から呼び、状態は `tx.send` で積んだ処理でだけ変えます。

```rust
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use fandhe::app::{CompletionSender, ProxyApp, ProxyAppDyn};
use fandhe::network_status::{NetworkSnapshot, READ_INTERVAL, platform_network_status};
use fandhe::{Screen, WidgetId, egui};

/// 画面の状態。
#[derive(Default)]
pub struct Counter {
    count: u32,
    network: String,
}

fn increment(s: &mut Counter) {
    s.count += 1;
}

/// 状態から画面を作る。ボタンの処理は状態を書き換える関数で渡す。
fn screen(_: &Counter) -> Screen<Counter> {
    Screen::new("カウンター")
        .dynamic_text(|s: &Counter| format!("押した回数: {}", s.count))
        .button(WidgetId::from_raw(1), "押す", increment)
        .dynamic_text(|s: &Counter| format!("接続: {}", s.network))
}

/// 毎フレーム呼ばれる effect。端末機能を読み、状態は `tx.send` で積んだ処理でだけ変える。
fn effect(s: &Counter, tx: &CompletionSender<Counter>) {
    let network = match platform_network_status().read() {
        Ok(NetworkSnapshot::Online { kind, .. }) => format!("あり（{kind:?}）"),
        Ok(other) => format!("{other:?}"),
        Err(e) => e.to_string(),
    };
    if network != s.network {
        let _ = tx.send(Box::new(move |s: &mut Counter| s.network = network));
    }
    // 値が変わらないフレームでも、次の読み直しを予約する。
    tx.request_repaint_after(READ_INTERVAL);
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    Box::new(ProxyApp::with_screen_fn(ctx, screen, Counter::default()).with_effect(effect))
}
```

- 選ばなかった機能は依存に入らず、呼ぶとコンパイルエラーです。その機能の権限も成果物に入りません
- 機能ごとの呼び方（同期の入口 `platform_<名前>()`、結果が後から届く機能の `begin_*`・`poll_*`・`discard_*`。書き方は 5.1 節）は、
  各機能 crate（`crates/fandhe-cap-<id>`）の doc を見ます。feature を足してから、アプリの直下で
  `cargo doc -p fandhe-cap-<id> --no-deps --open` を実行すると開きます
- 機能の crate（`fandhe-cap-<id>`）を直接依存に書いても選べます。終了処理と Android の再生成時の破棄は、機能 crate が
  初めて使われたときに自分で登録するため、直接依存でも走ります（#1453）。起動前の登録が要る機能（URL scheme の受信・
  ファイルを開く・背景処理など）だけは、feature で選ぶか `src/main.rs` で呼びます。見分け方と第三者の機能の作り方は
  `docs/architecture/capability-crate-contract.md` 3.3 節・3.4 節・5 節です
- Web では、実装が DOM 出力側（`fandhe-web-dom`）に残っている機能は、`#[fandhe::main]` のアプリから未対応を示すエラーを返します
  （文言は機能ごと。#1456）。対応表（`docs/device/capabilities/<id>.json`）の web セルの `detail` に「DOM 出力のみ」とある機能がそれで、
  `note` の先頭にその機能が返すものを書いています。network-status は機能 crate へ移したので、Web でも接続状態を返します

### 5.1 結果が後から届く機能（begin / poll / discard）

ファイル選択のように OS の画面を挟む機能は、`begin_*` で始め、`poll_*` で結果を受け取り、待ちをやめるときは `discard_*` を呼びます。
effect は毎フレーム呼ばれるため、待っている要求の id を状態に持ち、それを旗にして二重に始めないようにします。
ファイル選択（`file-picker`）の例です。feature に `file-picker` を足します。

```rust
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use std::time::Duration;

use fandhe::app::{CompletionSender, ProxyApp, ProxyAppDyn};
use fandhe::file_picker::{begin_file_pick, discard_file_pick, poll_file_pick};
use fandhe::{Screen, WidgetId, egui};

/// 画面の状態。`request` が待っている要求の id で、二重に始めないための旗を兼ねる。
#[derive(Default)]
pub struct Picker {
    want: bool,
    cancel: bool,
    request: Option<u64>,
    message: String,
}

fn ask(s: &mut Picker) {
    s.want = true;
}

fn cancel(s: &mut Picker) {
    // 待っている要求が無いときは立てない。立てたままだと次の「選ぶ」の結果を捨ててしまう。
    if s.request.is_some() {
        s.cancel = true;
    }
}

fn screen(_: &Picker) -> Screen<Picker> {
    Screen::new("ファイル")
        .button(WidgetId::from_raw(1), "選ぶ", ask)
        .button(WidgetId::from_raw(2), "やめる", cancel)
        .dynamic_text(|s: &Picker| s.message.clone())
}

fn effect(s: &Picker, tx: &CompletionSender<Picker>) {
    // 始める。id は次のフレームの先頭で状態に入るため、それまで effect は呼ばれず二重には始まらない。
    if s.want && s.request.is_none() {
        let begun = begin_file_pick();
        let _ = tx.send(Box::new(move |s: &mut Picker| {
            s.want = false;
            match begun {
                Ok(id) => {
                    s.request = Some(id);
                    s.message = "選んでいます".into();
                }
                // 断られた（進行中・未対応の OS）ことも状態へ戻す。
                Err(e) => s.message = e.to_string(),
            }
        }));
        return;
    }
    let Some(id) = s.request else {
        return;
    };
    // 待ちをやめる。OS の画面は閉じないが、後から届く結果は捨てられる。
    if s.cancel {
        discard_file_pick(id);
        let _ = tx.send(Box::new(|s: &mut Picker| {
            s.cancel = false;
            s.request = None;
            s.message = "やめました".into();
        }));
        return;
    }
    // 受け取る。届くまでは `None` なので、読み直しを予約する。
    match poll_file_pick(id) {
        Some(result) => {
            let message = match result {
                Ok(Some(file)) => format!("{}（{} バイト）", file.name, file.bytes.len()),
                Ok(None) => "選ばずに閉じました".into(),
                Err(e) => e.to_string(),
            };
            let _ = tx.send(Box::new(move |s: &mut Picker| {
                s.request = None;
                s.message = message;
            }));
        }
        None => tx.request_repaint_after(Duration::from_millis(100)),
    }
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    Box::new(ProxyApp::with_screen_fn(ctx, screen, Picker::default()).with_effect(effect))
}
```

- `begin_*` が断ったとき（進行中・未対応の OS）も、`poll_*` の失敗も、文言にして状態へ戻します。待ったまま止まりません
- `begin_file_pick` は iOS・Android・Web で使えます。デスクトップは `Unsupported` を返し、この例では文言が出ます
  （デスクトップは同期の `platform_file_picker()` の `pick()` を使います）。機能ごとに使える OS は各機能 crate の doc を見ます
- 取り出さない要求は残って次の `begin_*` を断らせるため、不要になったら `discard_*` で捨てます

### 5.2 API へ送って結果を状態へ戻す（http-request）

API への送信も 5.1 節と同じ begin / poll / discard の形で書きます（feature `http-request`）。
ボタンで積んだ操作を 1 件ずつ `POST` し、届いたら一覧を状態へ戻す例です。別スレッドを起こさないため、Web でも同じコードで動きます。
送り先は確認用のサーバー（fandhe のリポジトリの `scripts/device/serve-http-echo.mjs`。`/echo` が受けた本文をそのまま返す）です。
`node scripts/device/serve-http-echo.mjs` で 127.0.0.1:8788 に立ちます。

```rust
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use std::time::Duration;

use fandhe::app::{CompletionSender, ProxyApp, ProxyAppDyn};
use fandhe::http_request::{Method, Request, begin_http_request, poll_http_request};
use fandhe::{Screen, WidgetId, egui};

const API: &str = "http://127.0.0.1:8788/echo";

/// 画面の状態。`queue` がボタンで積んだ操作、`request` が送っている要求の id で、二重に送らないための旗を兼ねる。
#[derive(Default)]
pub struct Tasks {
    queue: Vec<String>,
    request: Option<u64>,
    items: Vec<String>,
    error: String,
}

fn add(s: &mut Tasks) {
    s.queue.push(format!("タスク {}", s.items.len() + s.queue.len() + 1));
}

fn screen(_: &Tasks) -> Screen<Tasks> {
    Screen::new("タスク")
        .button(WidgetId::from_raw(1), "足す", add)
        .dynamic_text(|s: &Tasks| format!("一覧: {}", s.items.join("、")))
        .dynamic_text(|s: &Tasks| if s.request.is_some() { "送っています".into() } else { s.error.clone() })
}

fn effect(s: &Tasks, tx: &CompletionSender<Tasks>) {
    // 受け取る。届くまでは `None` なので、読み直しを予約する。
    if let Some(id) = s.request {
        match poll_http_request(id) {
            // 2xx 以外も `Ok` で届く。成否は状態コードで分ける。
            Some(Ok(response)) if (200..300).contains(&response.status) => {
                let title = String::from_utf8_lossy(&response.body).into_owned();
                let _ = tx.send(Box::new(move |s: &mut Tasks| {
                    s.request = None;
                    s.items.push(title);
                    s.error.clear();
                }));
            }
            Some(other) => {
                let error = match other {
                    Ok(response) => format!("断られました（{}）", response.status),
                    Err(e) => e.to_string(),
                };
                let _ = tx.send(Box::new(move |s: &mut Tasks| {
                    s.request = None;
                    s.error = error;
                }));
            }
            None => tx.request_repaint_after(Duration::from_millis(100)),
        }
        return;
    }
    // 送る。id は次のフレームの先頭で状態に入るため、それまで effect は呼ばれず二重には送らない。
    let Some(title) = s.queue.first() else {
        return;
    };
    let request = Request::new(Method::Post, API)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(title.clone().into_bytes());
    let begun = begin_http_request(request);
    let _ = tx.send(Box::new(move |s: &mut Tasks| {
        // 送った操作を取り出すのも、旗を立てるのと同じ処理の中で行う。断られた操作も捨て、失敗を表示する。
        s.queue.remove(0);
        match begun {
            Ok(id) => s.request = Some(id),
            Err(e) => s.error = e.to_string(),
        }
    }));
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    Box::new(ProxyApp::with_screen_fn(ctx, screen, Tasks::default()).with_effect(effect))
}
```

- 二重に送らない: effect は毎フレーム呼ばれるため、送っている要求の id（`request`）を旗にします。begin の結果は
  `tx.send` で積んだ処理の中で状態へ入れます。積んだ処理は次のフレームの先頭で effect より先に流れるため、id が入る前に
  effect がもう一度送ることはありません
- 失敗を戻す: 送る前の検証に外れた・同時の要求が多すぎる（`Busy`）・期限切れ・通信の失敗は `Err`、2xx 以外は `Ok` の状態コードで
  届きます。どれも状態へ戻して旗を下ろします。戻さないと旗が立ったままになり、以後の操作が送られません
- `poll_http_request` は結果を 1 回だけ返します。待ちをやめるときは `discard_http_request(id)` を呼びます（サーバーが処理しないことは意味しません）。
  画面と一緒に要求を捨てる書き方は、`skills/fandhe-app/reference.md` 5 節の `Ticket` です
- 宛先は `https://` と、ループバック・私設 IPv4 の `http://` だけです。Web ではサーバーが CORS で許す必要があります
- 読むだけなら `Request::new(Method::Get, url)` です。Web では http-get の同期の入口が `Unsupported` を返すため、こちらを使います
- HTTP 以外で自分で別スレッドを起こす処理（ネイティブ）も、`CompletionSender` を `clone` して渡し、終わりで `tx.send` を呼び、
  旗の扱いは上と同じにします

## 6. 権限の説明文を書く

iOS・macOS で利用者の許可が要る機能は、許可ダイアログに出す説明文（Info.plist の `*UsageDescription`）を要求します。
機能 crate はキーだけを宣言し、文言はアプリが書きます。既定の文言はありません。既定の文言のまま審査に出る事故を避けるためです。
Android の権限（`uses-permission`）は機能の宣言から自動で入り、アプリが書くものはありません。

### 6.1 書かないと `gen` が止まる

位置情報（`location`）を足します。

```toml
fandhe = { version = "0.3", features = ["network-status", "location"] }
```

`cargo fandhe gen` は、足りないキーを OS ごとに 1 行ずつ出して終了コード 1 で止まります。

```text
エラー: ios: 機能 [location] が要求する NSLocationWhenInUseUsageDescription の文言がありません。[package.metadata.fandhe-app.ios.usage-descriptions] に書いてください
エラー: macos: 機能 [location] が要求する NSLocationUsageDescription の文言がありません。[package.metadata.fandhe-app.macos.usage-descriptions] に書いてください
```

### 6.2 書き方

エラーが示したテーブルに、キーと文言を足します。iOS と macOS でキーが違うことがあるので、エラーのキーをそのまま写します。

```toml
[package.metadata.fandhe-app.ios.usage-descriptions]
NSLocationWhenInUseUsageDescription = "近くの店舗を地図に出すために、現在地を使います"

[package.metadata.fandhe-app.macos.usage-descriptions]
NSLocationUsageDescription = "近くの店舗を地図に出すために、現在地を使います"
```

`cargo fandhe gen` が通り、`gen/ios/Info.plist`・`gen/macos/Info.plist` に文言が、`gen/android/AndroidManifest.xml` に
`android.permission.ACCESS_COARSE_LOCATION` が入ります。

文言は、何のために・何を使うかを利用者の言葉で 1 文にします。App Store の審査は、目的が分からない説明文を差し戻します。

| 良い例 | 悪い例 |
| --- | --- |
| 近くの店舗を地図に出すために、現在地を使います | 位置情報を使用します |
| 撮った写真を投稿に添付するために、カメラを使います | カメラへのアクセスが必要です |
| 音声メモを録音するために、マイクを使います | アプリの機能向上のため |

- 文言は空白だけにできず、制御文字も入れられません
- 1 つのキーに 1 つの文言です。言語ごとの文言は `gen` では出せません
- 文言を書いても、選んだ機能が要求しないキーは Info.plist に出ません（エラーにもなりません）。足したいときは
  `[package.metadata.fandhe-app.ios.info-plist]` に書きます（`docs/architecture/capability-declaration.md` 7 節）
- どのキーが要るかは、機能 crate の `Cargo.toml` の `[package.metadata.fandhe.ios]`・`[package.metadata.fandhe.macos]` の
  `usage-descriptions` でも分かります

### 6.3 呼ぶ

許可ダイアログは、機能を初めて使ったときに OS が出します。許可を求めるコードは要りません。
`location` は 5.1 節と同じ begin / poll / discard の形です。5.1 節の `src/lib.rs` の次の 3 か所を替えると、「選ぶ」で現在地が出ます。

- `fandhe::file_picker` の `use` を `use fandhe::location::{begin_location, discard_location, poll_location};` にします
- `begin_file_pick`・`poll_file_pick`・`discard_file_pick` を、それぞれ `begin_location`・`poll_location`・`discard_location` にします
- 結果を文言にする `match result` を次にします

```rust
            let message = match result {
                Ok(fix) => format!("{:.5}, {:.5}", fix.latitude_deg, fix.longitude_deg),
                Err(e) => e.to_string(),
            };
```

シミュレータとエミュレータは位置を持たないことがあり、そのままでは 30 秒後に「時間内に現在地を取得できませんでした」になります。先に位置を入れます。

```sh
# iOS シミュレータ（緯度,経度）
xcrun simctl location booted set 35.681236,139.767125

# Android エミュレータ（API 31 以上。緯度,経度）
adb shell appops set com.android.shell android:mock_location allow
adb shell cmd location providers add-test-provider fused
adb shell cmd location providers set-test-provider-enabled fused true
adb shell cmd location providers set-test-provider-location fused --location 35.681236,139.767125
```

- シミュレータが複数起動しているときは、`booted` を端末名（`"<端末名>"`）に替えます。Android の端末が複数つながっているときは、
  先に `export ANDROID_SERIAL=<adb devices の名前>` を実行します（`adb` も `cargo fandhe run` も同じ変数を見ます。8.3 節）
- Android では `adb emu geo fix` の位置は届きません。`location` は GPS を使わないためです。出る座標は、おおよその位置の許可なので少しずれます
- Android を元に戻すときは `adb shell cmd location providers remove-test-provider fused` と
  `adb shell appops set com.android.shell android:mock_location default` を実行します

## 7. `check` と `gen`

| コマンド | すること |
| --- | --- |
| `cargo fandhe check` | 依存にある機能の宣言（`[package.metadata.fandhe]`）を検証する。id の重複などで終了コード 1 |
| `cargo fandhe gen` | 選んだ機能の宣言とアプリの設定から、各 OS の設定（Info.plist・entitlements・AndroidManifest の overlay・Gradle の断片）を `gen/` に作る |
| `cargo fandhe gen --os web` | Web App Manifest だけを作る（`[package.metadata.fandhe-app.web] manifest` が要る） |
| `cargo fandhe gen --eject <パス>` | 生成した設定ファイルを `eject/` へ書き出し、以後は生成の代わりに使う（消せば生成へ戻る） |

`run`・`build` は必要な分の `gen` を自分で走らせます。生成値を変えたいときは、まずアプリの `[package.metadata.fandhe-app.*]` への追記で
足りるかを見ます（`docs/architecture/capability-declaration.md` 7 節）。

## 8. OS ごとのビルドと実行

```sh
cargo fandhe run|build [--os macos|windows|linux|web|android|ios] [--release] [--device] [--manifest-path <Cargo.toml>]
```

`--os` を省くとホストのデスクトップ OS です。手順の詳細は `docs/architecture/run-build-cli.md` です。

### 8.1 macOS・Windows・Linux

```sh
cargo fandhe run      # macOS は .app を作り、中の実行体を起動する。Windows・Linux は cargo run と同じ
cargo fandhe build    # macOS は .app を作る。Windows・Linux は cargo build と同じ
```

ホストと違う OS はビルドできません（`--os windows はホスト（macos）と違うため、クロスビルドの実行はできません`）。
各 OS の上で実行します。

macOS では、`gen` の Info.plist（6 節の説明文を含む）を入れた `.app` を作り、ad-hoc 署名します。

- 成果物は `target/fandhe/my-app/macos/my-app.app` です（`--release` も同じ場所）
- 3 節の `[package.metadata.fandhe-app.macos]` の `bundle-id` が要ります。無ければ書く場所を示して止まります
- 素の `cargo run` で動かすと、実行体に Info.plist が入りません。説明文を要する機能（位置情報・カメラ・マイク等）を使うなら `cargo fandhe run` を使います
- `cargo fandhe run` はターミナルから実行体を直接起動するため、許可はアプリではなくターミナルの許可で判定されます。
  アプリ自身の名前で許可ダイアログを確かめるときは `open target/fandhe/my-app/macos/my-app.app` で起動します
- entitlements（App Group 等）は署名に入りません。宣言があれば、効かない旨が出ます

### 8.2 Web

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <Cargo.lock の wasm-bindgen の版> --locked
cargo fandhe build --os web
cargo fandhe run --os web
```

- 成果物は `target/fandhe/my-app/web/`（`index.html`・`.js`・`.wasm`・フォント）です
- `run` は 127.0.0.1 の空きポートで配り、URL を出します（Ctrl-C で終了）
- CLI と `Cargo.lock` の版が違うと、`wasm-bindgen CLI の版 … が Cargo.lock の … と一致しません` と入れる版つきで止まります
- アプリに `web/` ディレクトリがあれば丸ごと写します。`web/index.html` を置けば既定の `index.html` の代わりに使います

### 8.3 Android

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk --locked
cargo fandhe build --os android   # 3 ABI を含む debug APK
cargo fandhe run --os android     # adb の端末 1 台の ABI だけ作り、入れて起動する
```

- 成果物は `target/fandhe/my-app/android/app/build/outputs/apk/debug/app-debug.apk` です
- Gradle プロジェクト（殻）は `target/fandhe/my-app/android/` に毎回作ります。`MainActivity` を書く必要はありません
- `run` は端末が 0 台・複数台なら止まります。複数なら `ANDROID_SERIAL` で選びます。エミュレータは自動で起動しません。
  先に Android Studio の Device Manager か、SDK の `emulator/emulator -avd <名前>` で起動します（名前は `emulator/emulator -list-avds`）
- アイコン・`google-services.json` などの殻のファイルは、`eject/android/shell/` に同じ相対パスで置いて置き換えます
  （`docs/architecture/run-build-cli.md` の「殻の重ね置き」）

### 8.4 Windows の配布物

何もしなければ、Windows の `cargo fandhe build` は素の exe を作ります。
アプリの `Cargo.toml` に次の表を書くと、代わりにパッケージ（`.msix`）を作ります。

```toml
[package.metadata.fandhe-app.windows]
identity-name = "Example.MyApp"
publisher = "CN=Example"              # 署名に使う証明書の subject と同じ値
publisher-display-name = "Example"
```

Windows SDK の `makeappx` が要ります。Developer PowerShell for VS で打つと PATH が通っています。

```powershell
cargo fandhe build --release
```

- 成果物は `target\fandhe\my-app\windows\my-app.msix` です。未署名なので、入れる前に 9.2 節の署名が要ります
- 画像は無地の仮のものです。`eject/windows/Assets/` に PNG を置くと差し替わります（名前と大きさは `docs/architecture/run-build-cli.md` の「Windows のパッケージ」）
- コンソール窓を出さないには、4 節の `src/main.rs` の `windows_subsystem` の行が要ります（release だけに効きます）
- `cargo fandhe run` は、表を書いても素の exe を起動します
- パッケージで動かすと、素の exe と挙動が変わる機能がありえます（未確認。`docs/architecture/windows-package-identity-consideration.md` 3 節）
- 値の決まりは `docs/architecture/capability-declaration.md` 7 節、パッケージの中身は `docs/architecture/run-build-cli.md` の「Windows のパッケージ」です

### 8.5 iOS

```sh
rustup target add aarch64-apple-ios-sim
cargo fandhe build --os ios   # シミュレータ向けの .app
cargo fandhe run --os ios     # 起動中のシミュレータへ入れて起動する
```

- 先にシミュレータを `xcrun simctl boot "<端末名>"` で起動しておきます（端末名は `xcrun simctl list devices available`）。
  画面は `open -a Simulator` で開きます。Xcode 27 では Simulator.app が無く、`open -a DeviceHub` です（DeviceHub を終えるとシミュレータも止まります）。
  自動では起動しません。起動中の iOS シミュレータが 0 台なら止まります
- 起動中のシミュレータが複数あるときは、環境変数 `FANDHE_IOS_SIMULATOR` に使う 1 台の端末名か UDID を設定します。
  ほかの作業が使っていて止められないシミュレータがあっても、止めずに `run` できます（Android の `ANDROID_SERIAL` と同じ考えです。8.3 節）

  ```sh
  FANDHE_IOS_SIMULATOR="<端末名>" cargo fandhe run --os ios
  ```

  端末名が複数に当たる・どれにも当たらないときは止まります。名前が重なるときは UDID（`xcrun simctl list devices booted`）を設定します
- `run` を使わずに入れるときは、`build` のあと端末名を指定して入れ、起動します

  ```sh
  cargo fandhe build --os ios
  xcrun simctl install "<端末名>" target/fandhe/my-app/ios/my-app.app
  xcrun simctl launch --terminate-running-process "<端末名>" com.example.myapp
  ```

- Intel Mac では target が `x86_64-apple-ios` です（`rustup target add x86_64-apple-ios`）。cargo-fandhe がホストの CPU から選びます
- 成果物は `target/fandhe/my-app/ios/my-app.app` です。ad-hoc 署名（`codesign --sign -`）で、シミュレータ専用です
- Xcode プロジェクトは作りません。cargo で実行体を作り、`gen` の Info.plist と合わせて `.app` を組みます
- entitlements は Xcode のシミュレータ向けと同じく実行体に埋め込み、署名には入れません（`application-identifier` は bundle id で足します）
- `eject/ios/Info.plist` を置いたときは、`CFBundleIdentifier`・`CFBundleExecutable`・`MinimumOSVersion` を `bundle-id`・bin 名・17.0 にそろえます（違えば止まります）
- 選んだ機能の拡張（ウィジェット・ライブアクティビティ・共有の受け取り）は `xcrun swiftc` で作り、`.app` の `PlugIns/` に入れます
- アプリアイコンは `[package.metadata.fandhe-app.ios]` に `icon = "assets/icon.png"` のように、1024x1024・透過なしの PNG を書きます。
  無ければホーム画面のアイコンが空白になり、ストアの検証も通りません（その旨を出して続けます）
- `--release`（`submit` も）は既定で LTO を入れ、実行体を小さくします（`lto = "fat"`・`codegen-units = 1`。組み立ては遅くなります）。
  ワークスペースの root の `Cargo.toml`・`.cargo/config.toml` の `[profile.release]` か環境変数 `CARGO_PROFILE_RELEASE_LTO`・
  `CARGO_PROFILE_RELEASE_CODEGEN_UNITS` に書いた鍵はそのまま使い、上書きしません（例: 速く作りたいなら `lto = false`）
- 実機は `--device` を付けます。署名 ID とプロファイルを環境変数 `FANDHE_IOS_CODESIGN_IDENTITY`・`FANDHE_IOS_PROVISIONING_PROFILE` で渡します
  （`docs/architecture/run-build-cli.md` の「iOS（実機）」。用意は `docs/environment/apple-developer-setup.md`）
- 拡張を持つ機能を選んだアプリの実機向けは、拡張ごとのプロファイルも要ります。
  変数名は `FANDHE_IOS_PROVISIONING_PROFILE_<bundle-suffix>`（大文字、`-` は `_`）で、足りない変数は名前を挙げて組み立て前に止まります

  | 機能 | 拡張 | 変数 | プロファイルの App ID |
  | --- | --- | --- | --- |
  | home-widget | `FandheTextWidget` | `FANDHE_IOS_PROVISIONING_PROFILE_TEXT` | `<bundle-id>.text` |
  | share-receive | `FandheShareExtension` | `FANDHE_IOS_PROVISIONING_PROFILE_SHARE` | `<bundle-id>.share` |
  | live-activity | `FandheLiveActivity` | `FANDHE_IOS_PROVISIONING_PROFILE_LIVEACTIVITY` | `<bundle-id>.liveactivity` |
  | file-provider | `FandheFileProvider` | `FANDHE_IOS_PROVISIONING_PROFILE_FILEPROVIDER` | `<bundle-id>.fileprovider` |

  - 拡張の App ID も Apple Developer で作り、本体と同じ App Group を割り当ててからプロファイルを作ります。
    App Group の ID は `group.<app-group-prefix>.<名前>`（例 `group.com.example.widget`）で、プロファイルに無ければ止まります
  - 署名 ID は本体と同じ `FANDHE_IOS_CODESIGN_IDENTITY` です。プロファイルの種類（開発用・App Store 用）は本体とそろえます
  - パスはエラー・案内に出ません。プロファイルはアプリのリポジトリの外に置きます

  ```sh
  export FANDHE_IOS_PROVISIONING_PROFILE_TEXT=~/.config/my-app/widget-dev.mobileprovision
  cargo fandhe run --os ios --device
  ```

- iCloud のデータベース同期（`cloud-db-sync`）を選んだアプリは、`[package.metadata.fandhe-app]` に `icloud-container-prefix`
  （`iCloud.` を除いた形。例 `com.example`）を書きます。App ID に iCloud（CloudKit）とコンテナ
  `iCloud.<icloud-container-prefix>.cloud-db` を割り当ててからプロファイルを作ります。無ければ組み立て前に止まります

## 9. 配布物を作る

| OS | 作り方 | 状態 |
| --- | --- | --- |
| Android | `cargo fandhe build --os android --release` で署名済みの `.aab`。`cargo fandhe submit --os android` で Play の内部テストへ送る（9.4 節） | `.aab` は使える。ストアでの受理は未確認 |
| Web | `cargo fandhe build --os web --release`（`wasm-opt -Os` を通す）。`target/fandhe/my-app/web/` を静的ホスティングに置く | 使える（本書の手順では未確認、13 節） |
| iOS | `cargo fandhe submit --os ios` で App Store 用に署名した `.ipa` を作り、TestFlight へ送る（9.3 節） | ストアでの受理は未確認 |
| macOS | `cargo fandhe` での配布用の署名・提出は未対応 | 証明書とプロファイルの用意は `docs/environment/apple-developer-setup.md` |
| Windows | `cargo fandhe build --release` で未署名の `.msix`（8.4 節）。署名は自分の証明書で行う（9.2 節） | Windows 実機では未確認。ストア提出は未対応 |

### 9.1 Android の署名

`--release` は 3 つの環境変数がそろわないと止まります（無署名では成功させません）。
keystore はアプリのリポジトリの外に作ります。パスワードは keytool と `read` の対話入力だけで渡し、コマンドライン・`export` の行・スクリプトに書きません
（シェルの履歴とプロセス一覧に残さないため。`docs/operations/android-aab-signing.md` 2 節）。

```sh
mkdir -p ~/.config/my-app
keytool -genkeypair -keystore ~/.config/my-app/upload.jks -storetype PKCS12 -alias upload \
  -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=my-app"
export FANDHE_ANDROID_KEYSTORE=~/.config/my-app/upload.jks
read -rs FANDHE_ANDROID_KEYSTORE_PASSWORD && export FANDHE_ANDROID_KEYSTORE_PASSWORD
export FANDHE_ANDROID_KEY_ALIAS=upload
cargo fandhe build --os android --release
```

keytool はパスワードを 2 回、`read` は 1 回、入力を求めます（`read` は入力を画面に出しません）。

- 成果物は `target/fandhe/my-app/android/app/build/outputs/bundle/release/app-release.aab` です
- 鍵のパスワードが keystore と違うときだけ `FANDHE_ANDROID_KEY_PASSWORD` を足します
- `run --os android --release` は署名済みの `.apk` を入れて起動します
- keystore とパスワードはリポジトリに入れません
- `versionCode` は既定で 1 です。Play は一度使った番号を受け取らない（はねられた本の番号も使用済み）ため、手で上げる 2 本目からは番号を上げます。
  `[package.metadata.fandhe-app.android] version-code` に書くか、その回だけ `--version-code` で渡します（範囲は 1〜2100000000。両方あれば `--version-code`）

  ```sh
  cargo fandhe build --os android --release --version-code 2
  ```

  ```toml
  [package.metadata.fandhe-app.android]
  application-id = "com.example.myapp"
  version-code = 2
  ```

### 9.2 Windows の署名

署名の証明書は利用者が用意します。fandhe は証明書を配らず、証明書も暗証番号も受け取りません。
**この節の手順は公式文書をもとに書いたもので、Windows 実機では未確認です。**

手元の PC で試すだけなら、自己署名の証明書で足ります。8.4 節の `.msix` を作ったあと、アプリの直下で、
管理者として開いた Developer PowerShell for VS から打ちます。`CN=Example` は `publisher` の値、`Example.MyApp` は `identity-name` の値です。

```powershell
# 証明書を作り、この PC に信頼させる
$cert = New-SelfSignedCertificate -Type Custom -KeyUsage DigitalSignature -CertStoreLocation "Cert:\CurrentUser\My" -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}") -Subject "CN=Example" -FriendlyName "my-app test"
Export-Certificate -Cert $cert -FilePath "$env:TEMP\my-app-test.cer"
Import-Certificate -FilePath "$env:TEMP\my-app-test.cer" -CertStoreLocation "Cert:\LocalMachine\TrustedPeople"

# 署名して入れる
$msix = "target\fandhe\my-app\windows\my-app.msix"
signtool sign /fd SHA256 /sha1 $cert.Thumbprint $msix
Add-AppxPackage -Path $msix
```

入ると、スタートメニューから起動できます。試し終えたら、同じ窓でアプリと証明書を消します。

```powershell
Get-AppxPackage -Name Example.MyApp | Remove-AppxPackage
Remove-Item "Cert:\LocalMachine\TrustedPeople\$($cert.Thumbprint)", "Cert:\CurrentUser\My\$($cert.Thumbprint)", "$env:TEMP\my-app-test.cer"
```

- 自己署名の証明書は手元の確認専用です。ほかの人へ配るなら、認証局が発行したコード署名の証明書を使います
- 証明書は Windows の証明書ストアに入れ、`/sha1` に拇印を渡して選びます。`.pfx` はダブルクリックで取り込み、暗証番号は画面で入力します。
  signtool の `/p` や設定ファイル・スクリプトに暗証番号を書きません（履歴とプロセス一覧に残さないため）
- `publisher` と証明書の subject が違うと、署名が失敗します

### 9.3 iOS の提出（TestFlight）

```sh
cargo fandhe submit --os ios --dry-run   # 前提を検査し、手順を出すだけ（何も送らない）
cargo fandhe submit --os ios             # release の .ipa を作り、TestFlight へ送る
```

次の 5 つを、利用者が自分のアカウントで用意して環境変数で渡します（用意の仕方は `docs/environment/apple-developer-setup.md` 3 節）。
1 つでも欠けると、ビルドの前に全件を出して止まります。値はエラー・`--dry-run` の表示に出しません。

| 環境変数 | 入れるもの |
| --- | --- |
| `FANDHE_IOS_CODESIGN_IDENTITY` | Apple Distribution の署名 ID（`security find-identity -v -p codesigning` の SHA-1 か証明書名）。Apple Development なら止まります |
| `FANDHE_IOS_PROVISIONING_PROFILE` | この bundle id の App Store 用プロファイル（`.mobileprovision`）のパス。開発用・Ad Hoc なら止まります |
| `FANDHE_IOS_PROVISIONING_PROFILE_<bundle-suffix>` | 拡張を持つ機能を選んだときだけ。拡張ごとの App Store 用プロファイルのパス（8.5 節） |
| `FANDHE_IOS_ASC_KEY_ID` | App Store Connect の API キーの ID |
| `FANDHE_IOS_ASC_ISSUER_ID` | 同じキーの Issuer ID |
| `FANDHE_IOS_ASC_KEY_FILE` | 同じキーの秘密鍵（`AuthKey_<ID>.p8`）のパス。アプリのリポジトリの外に、自分だけが読める権限（`chmod 600`）で置きます |

- 実機の `run --device` と同じ 2 つの変数を使います。提出のときだけ Distribution の値を渡します
- 先に App Store Connect でアプリ（同じ bundle id）を作っておきます。送り先のアプリは作りません
- アプリアイコン（`[package.metadata.fandhe-app.ios] icon`）が要ります。書いていなければビルドの前に止まります
- `CFBundleVersion` は `Cargo.toml` の `version` です。2 回目以降の提出は `version` を上げます（同じ版は受け取られません）
- 成果物は `target/fandhe/my-app/ios/submit/my-app.ipa` です。altool の出力は識別情報を含みうるため出しません。
  失敗したときは、同じ `.ipa` を次のように手で送り、理由を見ます（値は変数で渡し、シェルの履歴に残しません）

  ```sh
  xcrun altool --upload-package target/fandhe/my-app/ios/submit/my-app.ipa \
    --api-key "$FANDHE_IOS_ASC_KEY_ID" --api-issuer "$FANDHE_IOS_ASC_ISSUER_ID" \
    --p8-file-path "$FANDHE_IOS_ASC_KEY_FILE"
  ```

### 9.4 Android の提出（Play の内部テスト）

```sh
cargo fandhe submit --os android --dry-run   # 前提を検査し、手順を出すだけ（何も送らない）
cargo fandhe submit --os android             # release の .aab を作り、Play の内部テストへ送る
```

9.1 節の署名の 3 つに加えて、次の 1 つを入れます。欠けるとビルドの前に止まります。値はエラー・`--dry-run` の表示に出しません。

| 環境変数 | 入れるもの |
| --- | --- |
| `FANDHE_ANDROID_PLAY_CREDENTIALS` | Play Console に招待したサービスアカウントの鍵（JSON）のパス。アプリのリポジトリの外に、自分だけが読める権限（`chmod 600`）で置きます |

- サービスアカウントは Google Cloud で作り、Play Console の「ユーザーと権限」でアプリへのリリースの権限を付けます
- 最初の 1 本は Play Console でアプリを作り、9.1 節の `.aab` を手で内部テストへ上げます（API はアプリが無いと送れません）。
  署名の鍵はアップロード鍵として Play アプリ署名に登録されます
- 2 本目以降を手で上げるときは、9.1 節のとおり `versionCode` を上げてから `.aab` を作ります
- submit の `versionCode` は、9.1 節の値（無ければ 1）と Play にある最大の値 + 1 の大きい方です。
  手で上げた番号を Play が持っていても重なりません。`versionName` は `Cargo.toml` の `version` です
- 送る段は Gradle Play Publisher（`com.github.triplet.play`）の `:app:publishReleaseBundle` で、submit のときだけ殻に足します。
  出力はパッケージ名・版を含むため出しません。失敗したときは `gradle -p target/fandhe/my-app/android :app:publishReleaseBundle` を手で実行し、理由を見ます

## 10. 既知の落とし穴

### 10.1 Swift 薄層・弱リンクを持つ機能（iOS・macOS）

age-range・alarm・home-widget・image-generation・live-activity・on-device-llm・screen-capture・translation の 8 機能は、Swift の薄層か弱リンクを持ちます。
そのリンク指定は機能 crate の `build.rs` から最終成果物へ届かないため、feature で選ぶだけでは iOS・macOS のリンクが
`Undefined symbols` で失敗します。アプリが指定を受け取って出し直します（`docs/architecture/capability-crate-contract.md` 5.4 節）。

1. 機能 crate を直接依存にも書き、`fandhe-platform-apple`（feature `build`）を build 依存にします。
   リンク指定は直接の依存元の `build.rs` にしか渡らないため、feature で選んだ機能でも直接依存が要ります

   ```toml
   [dependencies]
   fandhe = { version = "0.3", features = ["alarm"] }
   fandhe-cap-alarm = "0.3"

   [build-dependencies]
   fandhe-platform-apple = { version = "0.3", features = ["build"] }
   ```

   `fandhe`・機能 crate・`fandhe-platform-apple` は同じ `0.<minor>` にします（git で書くなら同じ `rev`）。
   違う版を指すと同じ機能 crate が 2 つ入り、`links` の重複で cargo がビルドを拒否します

2. アプリの直下に `build.rs` を置き、機能ごとに `import_link_args` を呼びます。引数は機能 crate の `Cargo.toml` の `links` の値
   （`fandhe_cap_<id の - を _ にした名前>`）です。Apple 以外のターゲットでは何もしません

   ```rust
   fn main() {
       fandhe_platform_apple::build::import_link_args("fandhe_cap_alarm");
   }
   ```

3. Swift 薄層を持つ 7 機能（screen-capture 以外）を `cargo build`・`cargo check` で直接 iOS 向けにビルドするときは、
   `iOS の最小 OS（IPHONEOS_DEPLOYMENT_TARGET）が 17.0 以上でない` で止まります。アプリの `.cargo/config.toml` に次を書きます。
   cargo の `[env]` は依存先から引き継がれないため、アプリ側に要ります（#1398）。
   `cargo fandhe run|build --os ios` は同じ値を cargo へ渡すため、この設定が無くても止まりません

   ```toml
   [env]
   IPHONEOS_DEPLOYMENT_TARGET = { value = "17.0", force = false }
   ```

### 10.2 そのほか

- **macOS の素の `cargo run` には Info.plist が入らない**: 説明文を要する機能（位置情報・カメラ・マイク等）は、
  `cargo fandhe run`・`build` が作る `.app` で動かします（8.1 節、#1454）
- **Android では `forbid(unsafe_code)` にできない**: `android_main` が `no_mangle` を伴うため、4 節のように Android だけ `deny` にします
- **wasm-bindgen の版**: `fandhe` が `wasm-bindgen` を `=` で固定しているため、CLI は `Cargo.lock` の版に合わせます（8.2 節）
- **起動前の登録を持つ機能の直接依存**: 5 節。feature で選ぶか `src/main.rs` で呼びます（#1453）
- **Web で未対応になる機能**: 5 節。対応表の web セルに「DOM 出力のみ」とある機能は、`#[fandhe::main]` のアプリでは未対応です（#1456）
- **`gen/` に手を入れない**: 毎回作り直します。変えたいときは追記か `--eject` を使います（7 節）
- **iOS シミュレータで権限ダイアログに答えないまま起動し直すと画面が黒い**: 前のプロセスのダイアログが画面に残り、
  新しいプロセスは active になりません。iOS の入口は active になってから画面を作るため、何も描かず effect も呼ばれません。
  ダイアログに答えてから `cargo fandhe run --os ios` し直すか、`xcrun simctl shutdown`・`boot` でシミュレータを起動し直します。
  起動直後（最初のフレーム）に権限を求めること自体は問題ありません（#1472）

## 11. AI に画面と機能を書かせる

AI（Claude Code など）に、アプリのリポジトリで画面を作らせ、端末機能を足させるためのスキル `fandhe-app` があります。
手順（画面を作る・端末機能を足す・`check` と `gen` を通す）の `SKILL.md` と、AI 向けの資料 `reference.md` からなります。

依存に入れた fandhe と同じ版のスキルを、cargo が取得した fandhe のソースから写します。アプリの直下で実行します（POSIX シェル）。
crates.io の版には `skills/` と資料（`docs/`）が入っていないため、この手順とスキルは、fandhe を git か path で依存に書いたアプリでだけ使えます（2.1 節）。

```sh
FANDHE_SRC=$(cargo metadata --format-version 1 \
  | grep -o '"manifest_path":"[^"]*/crates/fandhe/Cargo.toml"' | head -n 1 \
  | sed -e 's/^"manifest_path":"//' -e 's#/crates/fandhe/Cargo.toml"$##')
if [ -d "$FANDHE_SRC/skills/fandhe-app" ]; then
  mkdir -p .claude/skills
  cp -R "$FANDHE_SRC/skills/fandhe-app" .claude/skills/
else
  echo "fandhe のソースが見つかりません" >&2
fi
```

「見つかりません」と出たら、fandhe を crates.io の版で依存に書いていないか（上の段落）、`cargo metadata` のエラー、
`Cargo.toml` に `fandhe` の依存があるかを確かめます。

- Claude Code は `.claude/skills/fandhe-app/SKILL.md` を読み、画面や端末機能を頼むとスキルを使います
- clone したリポジトリを使うなら `cp -R <clone 先>/skills/fandhe-app .claude/skills/` でも同じです
- fandhe の版を上げたら、同じ手順で写し直します。スキルの資料は写した時点の API に合わせてあります
- スキルは、AI に fandhe のソース（`FANDHE_SRC`。git 依存なら `~/.cargo/git/checkouts/` の下）の `docs/ai/SCHEMA.md`・
  機能 crate の doc・対応表を読ませます。Claude Code は、`claude --add-dir "$FANDHE_SRC"` で起動するか、
  起動後に `/add-dir <FANDHE_SRC のパス>` で足して、アプリの外のそのディレクトリを読めるようにします
- スキルを使わない AI ツールには、`reference.md` を最初に読ませます

## 12. 関連文書

| 文書 | 内容 |
| --- | --- |
| `docs/architecture/consumer-app-structure.md` | 入口・宣言・crate 構成の設計 |
| `docs/architecture/capability-crate-contract.md` | 機能 crate の契約、第三者の機能の作り方 |
| `docs/architecture/capability-declaration.md` | 宣言の欄・検証・生成・eject |
| `docs/architecture/run-build-cli.md` | `cargo fandhe run`・`build` の手順と前提の検査 |
| `docs/operations/android-aab-signing.md` | Android の署名鍵の扱い |

## 13. 確かめた範囲

macOS（Apple silicon）で、リポジトリの外の新しいディレクトリに本書どおりに作り、依存は git（`main`）で確かめました。
crates.io の版（`0.3`）を依存にした確認は、公開の後に行います（#1217）。

| 手順 | 結果 |
| --- | --- |
| 2 節の `cargo install --git`（今は 2.1 節） | 入った |
| 4 節・5 節の `cargo fandhe run` | 画面が出て、接続状態（Wi-Fi）が出る |
| 5.1 節・5.2 節の例（依存は path） | `cargo clippy` が警告なしで通る。effect と積んだ処理をフレームの順に流す試験で、5.1 節は macOS で `Unsupported` の文言が状態に入る。5.2 節は確認用のサーバー（`serve-http-echo.mjs`）へ 2 件を送って一覧に入り、旗が下りる。サーバーを止めると失敗の文言が状態に入る。5.2 節は `--target wasm32-unknown-unknown` の `cargo check` も通る |
| 6.1 節の説明文なしの `cargo fandhe gen` | 6.1 節の 2 行で終了コード 1 |
| 6.2 節の説明文ありの `cargo fandhe check`・`gen` | 終了コード 0。Info.plist に文言、Manifest に権限 |
| 8.1 節の macOS の `build`・`run`（マイク録音 `mic-record` を選んだアプリ、依存は path） | `.app` ができ、Info.plist に説明文が入り、`codesign -dv` が通る。`run` で画面が出る。説明文を外した `.app` を `open` すると、マイクを求めた時点で TCC に異常終了させられる |
| 8.2 節の `build --os web`・`run --os web` | Chrome で画面が出る。接続状態は #1456 の後に、この行だけ依存を path にしてヘッドレス Chrome で確かめた。「あり（Unknown）」と出て、オフラインにすると `Offline` に変わる（デスクトップの Chrome は接続の種別を返さない） |
| 8.3 節の `build --os android`・`run --os android` | エミュレータ（API 34）で起動し、ボタンで回数が増える |
| 9.1 節の keystore の作成と `build --os android --release` | 署名済みの `.aab` ができる（jarsigner の検証が通る） |
| 10.1 節の 6 機能の組み込み | screen-capture は、`build.rs` が無いと macOS のリンクが `Undefined symbols` で失敗し、手順どおりに足すと通って起動する。alarm は、`.cargo/config.toml` が無いと 10.1 節の文言で止まり、`build.rs` が無いと iOS シミュレータ向けのリンクが失敗し、両方を足すと通る |
| 8.5 節の `run --os ios`・`build --os ios --release`（4 節のアプリ、依存は path） | iOS シミュレータ（iOS 26.5）で起動し、「カウンター」の画面が出る。`--release` の `.app` もできる |
| 10.1 節の alarm を `.cargo/config.toml` なしで `run --os ios`（依存は path） | `build.rs` があれば通り、シミュレータで起動する |
| 2 節から 8 節までを順に写し、`network-status`・`location`・`clipboard` を選んだアプリ（#1206。Rust 1.100.0、Xcode 27.1） | iOS シミュレータ（iOS 26.5）と Android エミュレータ（API 34）で起動し、接続状態・許可ダイアログ・現在地・コピーが動く |
| 2 節から 8 節までを写し直し、`network-status`・`location` を選んだアプリ（#1206 の 2 回目。依存は git、Rust 1.100.0、Xcode 27.1）。ほかのシミュレータと Android 端末が動いている Mac | iOS シミュレータ（iOS 26.5）は `run` が複数台で止まり、8.5 節の端末名を指定する入れ方で起動して画面が出る。Android エミュレータ（API 34）は `ANDROID_SERIAL` で選んで起動し、許可ダイアログのあと現在地が出る |
| 11 節のスキルの導入（依存は git） | `.claude/skills/fandhe-app/` に写せた |
| 11 節のスキルの導入（依存は path） | `.claude/skills/fandhe-app/` に写せた。経緯を知らない AI が、スキルだけを頼りに位置情報（`location`）の画面を足し、`cargo fandhe check`・`gen`・macOS の `cargo build`・`cargo test` が通った |

Windows・Linux の `run`・`build`、Windows のパッケージと署名（8.4 節・9.2 節）、Web の `--release`、実機での起動は、この手順では確かめていません。

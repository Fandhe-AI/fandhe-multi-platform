# 利用者向け構造の設計記録

- 状態: 採用
- 対応: #1155、REQ-21 / TASK-21.1（M8）

## 1. 位置づけ

本書は、利用者が使う端末機能だけを選んでアプリを作れる構造への移行方針を記録します。

- 本書を入れた時点で `crates/` は未移行です。構造の実装は #1155 配下の後続 issue で進めます（`fandhe-gallery` は #1165 で追加済み）
- 本書より古い文書と食い違う場合は、本書を正とします
- 古い文書の「独自レンダラ」は、第 2 バックエンドの候補と読み替えます
- 旧構造（`feature device`、手書きの設定、`fandhe-egui-proxy/src/device/`）は #1194 で撤去しました。
  `fandhe-egui-proxy` に残っていた各 OS の入口は、入口 crate（#1199）と `#[fandhe::main]`（#1200）へ移して crate ごと撤去しました

## 2. 決定の要約

- 機能と crate は 1 対 1 にします
- 宣言（権限・依存・コンポーネント）の正本は、機能 crate の `Cargo.toml` に置きます
- 各 OS のネイティブ設定は、宣言から生成する成果物にします
- 端末機能はレンダラから分離します
- egui は v1 の既定バックエンドにします
- 5 機能で実証してから、全機能へ反映します

## 3. crate の一覧と公開単位

判定規則は「入口 crate `fandhe` から到達する crate と CLI を公開し、それ以外は `publish = false`」です。
crates.io では、公開する crate の通常依存も公開が要るためです。版は全 crate で揃えます（#1216）。
公開する crate が `cargo package` の同梱物だけでビルドできることと、公開しない crate が `publish = false` のままであることは
`scripts/audit/verify-package.sh` が確かめます（CI の `cargo test` ジョブ。#1216）。
名前は仮置きで、#1215 で確定します。

| crate | 役割 | 公開 | 由来・担当 issue |
|-------|------|------|-----------------|
| `fandhe` | 入口。機能は optional 依存の feature で選ぶ。feature 名は対応表の id で、`fandhe::<stem>` に機能 crate の crate ルート（契約と状態型に依存しない入口）を出し、`driver` は覆い隠して届かなくする。画面の組み立てと複数画面の切り替えは `fandhe::app`（`ProxyApp`・`Menu`） | する | #1199 |
| `fandhe-macros`（名前は仮） | `#[fandhe::main]`。画面を作る関数 1 つから、デスクトップ・iOS の `main`、Android の `android_main`、Web の `start` を生成する（3.3 節）。proc-macro は別 crate が必須 | する | #1200 |
| `cargo-fandhe` | Rust 製 CLI（`gen`・`run`・`build`） | する | #1176・#1201 |
| `fandhe-core` | UI DSL・状態管理 | する | 既存 |
| `fandhe-runtime` | 起床・完了通知・要求追跡（`RequestSlot`）・画素の受け渡し保管所（`image_store`。識別子ごとに複数枚・容量 64 MiB と LRU の追い出し、#1291）・時間で状態を変える予約表（`timer`。`CompletionSender::after`、#1291）・`Renderer` trait・描画層の観測値と操作（フォーカス・ファイルのドラッグ・拡大率・画面の読み戻し・ウィンドウ操作・入力欄のヒントの `HostView`。`Renderer` には載せず `RepaintWaker::host_view` で届ける）。egui 非依存 | する | #1162・#1163・#1302・#1326 |
| `fandhe-render-egui` | egui 実装。公開 API に eframe の型を出さない | する | #1164 |
| `fandhe-fonts` | `fandhe-render-egui` の依存 | する | 既存 |
| `fandhe-platform-android` / `-apple` / `-windows` / `-web` | 機能をまたいで共有する OS 層。`-windows` は HWND の保持と COM 初期化ガードだけを持ち、`windows` crate の feature は共通層が最小限（`Win32_Foundation`・`Win32_System_Com`）、各機能 crate が自分の分を宣言する | する | #1166・#1168・#1184・#1185 |
| `fandhe-cap-<id>` | 1 機能 1 crate。OS 別実装・ObjC・Java・`build.rs`・宣言を同居 | する | #1170〜#1174、第 5 Phase |
| `fandhe-web-dom` | Web の DOM 出力 | する | 既存 |
| `fandhe-gallery` | 全機能を載せるカタログ（実機確認用）。画面の登録と各 OS の最終成果物（デスクトップ・iOS の bin、Android・Web の cdylib）を持つ。各 OS の設定は `cargo fandhe gen` の出力だけを使う（#1194）。各 OS の入口は利用者と同じ `#[fandhe::main]`（#1200）で、画面を名前で選ぶ部分と検証・計測専用のアプリ（TV フォーカス・プロトタイプ・計測）だけを持つ | しない | #1165（追加済み） |
| `fandhe-prototype` | 検証用プロトタイプ | しない | 既存 |
| `fandhe-winit-ime` | 入口から到達しない。第 2 バックエンド着手時に判断 | しない | 既存 |
| `fandhe-swiftui-bridge` | watchOS / visionOS 用。入口から到達しない | しない | 既存 |
| `fandhe-egui-proxy` | 撤去済み。描画と起動は `fandhe-render-egui`、端末機能の配線は機能 crate、各 OS の入口・ソフトキーボード・iOS の入力欄の橋渡しは `fandhe`、TV のフォーカス移動・計測用の入口・描画テストの一部は `fandhe-gallery` へ移した | 消滅 | #1164〜#1168・#1194・#1199・#1200 |
| `fandhe-device` | 機能 crate へ移した後に残る、OS に触れない共有の型・検証・定数・符号化（宣言は持たない）。縮小して残す（共通エラー型の撤去と OS ダイアログの移動は #1194 で済んだ）。名前は #1215 で決める | する（機能 crate の通常依存になるため） | #1183・#1194 |

依存は `fandhe-core` へ向かう一方向です。

```mermaid
graph TD
    app[利用者のアプリ] --> fandhe
    fandhe --> cap[fandhe-cap-*]
    fandhe --> render[fandhe-render-egui]
    cap --> runtime[fandhe-runtime]
    cap --> platform[fandhe-platform-*]
    render --> runtime
    runtime --> core[fandhe-core]
    platform --> core
```

### 3.1 採用しなかった案

- 1 crate + feature 方式: 利用者の選ぶ操作は同じで、宣言の 0 件も実現できます。採らない理由は次の 3 つです
  - 選ばなかった機能を構造で外せません。全機能の `cfg` を正しく書く必要があり、漏れると権限や API 参照が成果物に混ざります。
    crate を分ければ、選ばなかった機能は依存グラフに載らず、ビルドもされません
  - 第三者の機能は外部 crate になるので、標準機能と形が分かれます
  - 機能の間に境界ができません。`build.rs`・ObjC・Java・宣言が 1 crate に集まり、1 機能の修正でも全体をビルドし直します
- 束ね feature（「通信系」「センサー系」など）: 対応表の group は 4 種で、大半が 1 つの group に偏るため、
  意味のある束になりません

### 3.2 プラグインの扱い

第三者が機能 crate を作れるよう、契約（trait・宣言・登録）だけを公開します。配布の仕組みは作りません（#1203）。
標準機能も `fandhe` の feature を経由せず依存の追加で使える形にし、第三者の機能と同じ選び方を残します。
契約の中身と確かめた最小例は `capability-crate-contract.md` にあります。終了処理と再生成時の破棄は、機能 crate が初めて
使われたときに `fandhe_runtime::teardown` の登録表へ自分で登録するため、選び方に依らず走ります（同書 3.4 節。登録表は #1453 で入る）。
起動前の登録だけは遅らせられないため、feature で選んだ標準機能の分を入口が行い、それ以外は利用者が `main` で呼びます（同書 5.3 節）。

### 3.3 各 OS の入口（`#[fandhe::main]`、#1200）

利用者は画面を作る関数 1 つに `#[fandhe::main]` を付けます。入口は起動時にその関数を 1 回だけ呼び、返した画面を最初に出します。
画面の名前や環境変数では選びません（画面の登録表に依存しません）。複数画面は `fandhe::app::Menu` で組みます。

```rust
// src/lib.rs（Android は crate-type に cdylib）
#[fandhe::main]
fn app(ctx: &fandhe::egui::Context) -> Box<dyn fandhe::app::ProxyAppDyn> {
    Box::new(fandhe::app::Menu::new(ctx, "メニュー"))
}
// src/main.rs（iOS・デスクトップ）: fn main() -> Result<(), fandhe::app::LaunchError> { my_app::main() }
```

- 生成するのは `pub fn main`（デスクトップ・iOS。Android・Web では何もしない）、`android_main`（cdylib から探される固定名）、
  wasm-bindgen の `start` です。起動の中身は `fandhe` の隠しモジュール `fandhe::__private` が持ち、生成コードはそれを呼ぶだけです
- 選んだ端末機能の起動前の登録（URL scheme・ファイルを開く・背景転送の完了・検索から開く・Windows の単一インスタンス）は、
  `fandhe` が有効な feature の分だけ行います。機能の追加・削除は feature の追加・削除だけで済みます。
  終了処理と Android の Activity 再生成時の破棄は、使われた機能 crate が登録表（`fandhe_runtime::teardown`）へ自分で登録し、
  描画層と Android の入口が回します（登録表は #1453 で入る。入るまでは `fandhe` が feature の分だけ呼ぶ）。
  網羅は `crates/fandhe/tests/features.rs` が機能 crate の crate ルートと突き合わせます
- Android の `android_main` は `no_mangle` を伴うため、利用者の crate は Android で `forbid(unsafe_code)` にできません（`deny` にします）
- `bin` だけのアプリ（iOS・デスクトップ）は `src/main.rs` に付けます。cdylib の無いアプリには `cargo fandhe gen` が Android の生成物を出しません
- Swift 薄層を持つ機能（alarm・image-generation・live-activity・on-device-llm・translation）を iOS 向けに選ぶアプリは、
  `.cargo/config.toml` の `[env]` に `IPHONEOS_DEPLOYMENT_TARGET = { value = "17.0", force = false }` を書きます。
  cargo の `[env]` は依存先から引き継がれず、本体の設定は届きません。未設定だと rustc が最小 OS 10.0 でリンクし、
  実機向けで `___chkstk_darwin` が解決できないため、機能 crate の `build.rs`（`fandhe-platform-apple` の `compile_swift`）が
  直し方を添えて止めます（#1398）。`cargo fandhe run|build --os ios` は同じ値を cargo へ渡すため、この設定が要るのは
  `cargo build`・`cargo check` を直接 iOS 向けに走らせるときです（#1424）
- 採らなかった案: 画面名と構築関数の表を入口へ渡す（従来の形。画面の名前を環境変数やビルド時の値で選ぶ必要が残る）、
  起動前の登録を利用者が書く口（属性の引数・フック）を設ける（機能ごとの手順を利用者が知る必要が残る）

### 3.4 docs.rs の対象ターゲット（#1226）

OS 別のコードを持つ公開 crate（入口 `fandhe`・`fandhe-render-egui`・`fandhe-device`・`fandhe-web-dom`・OS 共通層・機能 crate）は、
`[package.metadata.docs.rs]` の `targets` に同じ 6 つを書きます。docs.rs は `targets` が無いと既定の Linux だけで文書を作り、
iOS・Android・Windows・Web の実装が文書に出ないためです。

| ターゲット | 対象の OS |
| ---------- | -------- |
| `x86_64-unknown-linux-gnu` | Linux（docs.rs の最初に開く頁） |
| `aarch64-apple-darwin` | macOS |
| `aarch64-apple-ios` | iOS |
| `aarch64-linux-android` | Android |
| `x86_64-pc-windows-msvc` | Windows |
| `wasm32-unknown-unknown` | Web |

- docs.rs の設定は workspace から引き継げないため、各 crate の `Cargo.toml` に同じ一覧を書きます。
  機能 crate・OS 共通層に一覧があることと、書いた crate の間で一覧が揃っていることは `scripts/audit/verify-package.sh` が確かめます
- OS 別のコードを持たない `cargo-fandhe`・`fandhe-core`・`fandhe-runtime`・`fandhe-fonts`・`fandhe-macros`（proc-macro）には書きません
- 入口 `fandhe` だけは `all-features = true` も書きます。機能を feature で選ぶため、既定の feature だけでは機能の API が文書に出ません
- docs.rs は Apple の SDK を持たない Linux で `cargo doc` を回します。`fandhe-platform-apple` の build helper は、docs.rs が設定する
  `DOCS_RS` があると ObjC・Swift のコンパイルを飛ばします（文書の生成はリンクしないため）

## 4. 宣言の形式の方針

- 正本は各機能 crate の `[package.metadata.fandhe]` です。`cargo metadata` で解決した依存だけが生成に入ります。
  選ばなかった機能の権限が最終成果物に出ないことが、最小権限の根拠です
- 対応表（`docs/device/capabilities/`）は計画情報だけを持ちます。権限は書かず、`build-capabilities.mjs` が crate の宣言と id で結合して一覧の権限欄を出します（別名の crate は `crate` キー、crate を持たない基盤の機能は `"crate": null`。食い違えば検証が拒否します。#1195）
- 生成先は `gen/` で、gitignore します。利用者が手を入れる逃げ道は、TOML の追記と `--eject` の 2 つだけにします（#1202）。
  追記は機能の宣言と同じ欄名を `[package.metadata.fandhe-app.*]` に書く形で、生成値と食い違えば上書きせずエラーにします。
  Apple の `info-plist`・`entitlements` と、Android の宣言（機能の宣言と同じ欄。アプリを宣言者として統合）・`application-attributes`（殻の `<application>`）は実装済みです。
  `--eject` は生成した設定ファイル（Manifest・Info.plist・entitlements）を `<アプリの crate>/eject/` へ書き出し、以後は生成の代わりに使います
  （消せば生成へ戻る。`capability-declaration.md` §7）。
  Android の殻（`run`/`build` が作る Gradle プロジェクト）は、`eject/android/shell/**` に置いたファイルを同じパスへ重ねて置き換えます。
  殻に無いファイル（`google-services.json`・アイコン）も置け、Gradle プラグインはここで変えます（`versionCode` は `version-code` の欄。`run-build-cli.md`）
- 権限の説明文は既定値を持たず、利用者が書きます。有効な機能の説明文が無ければエラーにします。
  既定の文言のまま審査に出る事故を避けるためです
- Java はソース配布にします（#1216 で同梱を確かめます）。アプリの applicationId と独立した固定パッケージ `com.fandhe.platform`（仮名、公開前に確定）へ移しました（#1167）。
  JNI シンボルが利用者の applicationId に依存しないようにするためです
- 利用者の `MainActivity` に機能固有のコードを書かせません（#1257）。機能の追加・削除は依存の追加・削除だけで済ませます。
  - Rust から Java へは、機能 crate の Java が持つ static メソッドを JNI で直接呼びます（`fandhe-platform-android` の
    `with_activity_class` が Activity の class loader でクラスを解決します。ネイティブスレッドの `FindClass` はアプリのクラスを見つけられません）。
    Activity は第 1 引数で渡します。Activity ごとの状態は helper の表（`WeakHashMap`、破棄時に外す）に持ち、表に無ければ
    Java が `false` を返して Rust が失敗として返します（成功へ畳みません）
  - Activity のライフサイクルへの参加は、機能ごとの非公開 `ContentProvider`（共通層の `FeatureLifecycleProvider` を継承）が
    行います。provider は OS がプロセス開始時に生成し、`ActivityLifecycleCallbacks` で `GameActivity` の生成・状態保存・見える／見えなくなる・前面への復帰・前面離脱・破棄だけを
    機能の helper へ流します。provider は宣言の `android.components`（`kind = "provider"`、`authorities` は
    `${applicationId}.fandhe.<id>`）で出ます。`registerForActivityResult` は登録キーを明示し、生成順への依存を残しません
  - Activity の入力（`dispatchKeyEvent`・`dispatchGenericMotionEvent`・`dispatchTouchEvent`）の観測は、provider が `onHostCreated` で
    共通層の `HostInput` へ観測者を登録して行います（#1303 ゲームパッド、#1327 で包む処理を共通層へ引き上げ）。`HostInput` が `Window.Callback` を包みます。包んだ callback は Activity より前に呼ばれ、従来の override と
    同じイベントを受けます。通知してから元の戻り値をそのまま返し、イベントは消費しません。AppCompat も同じ方法で
    包んでおり、どちらが外側でも委譲は連なります。守らない範囲は、起動後に `getWindow().setCallback()` で callback を
    差し替えた場合に入力が届かなくなることです。`Activity` 内の他の経路（`onNewIntent` など）は `ComponentActivity` のリスナーで足りるため、この方法は入力の観測に限ります
  - 起動時の Intent と起動中の `onNewIntent` は、provider が `onHostCreated` から `deliverIntents` を呼んで受けます（#1325）。
    同じ Intent が登録した全機能へ届き、消費の口は無いため、各機能が action・scheme・host で自分の分だけ拾います。
    iOS は共通層（`fandhe-platform-apple`）が application delegate を 1 つだけ持ち、URL・activity の通知と
    背景 URLSession の完了（identifier での登録）を機能の `.m` へ配ります
  - window insets の変化は、共通層の `HostInsets.addListener` へ登録して受けます（#1327）。decorView のリスナーは View につき 1 つのため共通層が 1 つだけ付け、Rust の static への送信と登録済みの機能への配信をそこで行います。PiP の切り替わりは `ComponentActivity.addOnPictureInPictureModeChangedListener` で足ります。手順は `docs/operations/capability-crate-migration.md` §18
  - 利用者の `MainActivity` に要るのは `GameActivity` の継承と、`static` 初期化子での `System.loadLibrary`、
    `onCreate` で `super.onCreate()` の直後に入力欄の状態を空で 1 回流すこと（#1999）、
    `onDestroy` で `super.onDestroy()` より前に共通層の終了の入口を呼ぶこと（#259・#1693）だけです。
    状態を流さないと、IME の状態が届くまで GameTextInput の文字列が NULL で、android-activity 0.6.1 の
    読み出しが未定義動作になります（`crates/fandhe/src/entry/android.rs` の `poll_soft_keyboard`）。
    winit が同じプロセスで描画を作り直せないため、ホストの破棄ではプロセスを終わらせます。機能の破棄通知
    （`onHostDestroyed`）は終わらせる前に共通層が届けます。状態遷移と機能が前提にすることは
    [android-process-lifecycle.md](android-process-lifecycle.md) に定めます
  - 採らなかった案: `gen` が委譲コードを生成する（出力と宣言の欄が増える。`gen` は現状 `MainActivity` を出さず、`--eject` の対象も設定ファイルだけ）、利用者の手順書で委譲を案内する（「機能を選ぶだけ」が崩れる）、共通の基底 Activity に集める（機能の一覧を知る手段が別に要る）、
    単一 provider に meta-data を集める（同名コンポーネントの異なる定義を拒否する現行の統合規則に欄の追加が要る）
  - 機能が数十に増えて起動時間が問題になれば、`androidx.startup` 型の単一 provider へ寄せます（Phase 5 で計測してから）
- 細かい形式と検証・統合の規則は `capability-declaration.md` に定めました（#1160）。
  本書は 5 節の表で「形式が表せなければならない種類」だけを定めます

## 5. 先行する 5 機能の選定理由

宣言の種類が重ならない 5 つを選び、形式と生成の抜けを 164 機能へ広げる前に見つけます。

| 機能 | 代表する種類 | 形式と生成に課す要求 | 備考 |
|------|-------------|---------------------|------|
| `camera-capture` | 権限と説明文だけで動く | Android の権限・`uses-feature`（`required=false`）、Apple の usage description | iOS は実機確認済みで、退行の比較に使える |
| `document-scan` | GMS と Gradle 依存 | Gradle 依存（ML Kit）、iOS の framework。`NSCameraUsageDescription` を `camera-capture` と共有するため、機能間の重複を統合する | |
| `nfc-card-emulation` | Android のコンポーネント宣言 | `<service>` と `res/xml`。`android.permission.NFC` は他機能と重複する | iOS は Apple の申請待ちで範囲外 |
| `share-receive` | 既存 Activity への追記と有料 entitlement | Activity への intent-filter、macOS の `NSServices`、iOS の App Group と拡張 | iOS は #1211 |
| `home-widget` | 別ターゲット | Android の `<receiver>`、Apple の拡張ターゲットと App Group、Windows のパッケージ ID | Windows は #1208 |

範囲の詳細は #1170〜#1174 に従います。

## 6. 2 つの判定の基準

### 6.1 全機能へ反映するか（#1181）

- 有料登録を待ちません
- 進む条件は次の 3 つすべてです
  - 選ばなかった機能の宣言が 0 件であることを機械的に検査できる（#1178、`cargo fandhe verify-scope`。capability-declaration.md §8）
  - 別リポジトリの最小アプリが動く（#1177）
  - 既存アプリの 1 画面が動く（#1180）
- #1179 の計測は判断材料です。数値はリポジトリに置きません
- 5 機能で検収を自動化できなければ、全機能へ進まず構造案を見直します

### 6.2 公開してよいか（#1214 → #1227 → #1217）

- 条件がそろっても自動では公開しません。人が go と判断してから進めます（#1227）。1.0 への移行も同じです
- 判断の材料は TestFlight と Play の内部テストの受理です
- 前提は #1210（人手）、#1206（文書だけで新規アプリを作れる）、#1216（`cargo package` だけでビルドできる）です
- 利用者を受け入れる準備として、対応水準（#1220）、保証する範囲（#1221）、貢献の手順（#1222）、脆弱性の報告（#1223）、
  版と互換性（#1224）、対応する Rust の最低版（#1225）、docs.rs（#1226）を整えます
- 公式に保証するのは Tier 1 のセルだけです。Tier 2 は不具合の報告を受け付けますが、直す約束はしません。
  Tier 3 は保証しません（実験的）。段階の定義と保証は `capability-support-tiers.md` にあります（#1220・#1221）
- 受理の証跡はリポジトリに置きません

## 7. 端末機能とレンダラの分離、egui の位置づけ

- 機能 crate は `fandhe-runtime` と `fandhe-platform-*` に依存し、egui に依存しません。
  レンダラを差し替えても機能 crate を変えずに済ませるためです
- `Renderer` trait は 0.1 から公開します。第 2 実装は今は作りません（#1163）
- `PaintCommand` は core の `Widget::paint` が返すので、定義を `fandhe-core` に残し、`fandhe-runtime` から再公開します。
  runtime へ移すと依存が循環するためです
- egui は v1 の既定バックエンドです。現行の Mac・iOS・Android・Web の実描画と全端末機能の確認がこの上に載っています
- 独自レンダラ（`wgpu`）は第 2 バックエンドの候補です。M4 の実機計測で性能要件を満たせないときに着手します
- Web の機能実装は `fandhe-platform-web` の `Applier` と解放フック（`on_mount_release`）を使い、`fandhe-web-dom` に依存しません。
  `web-sys` の feature は使う crate が自分の `Cargo.toml` に書きます。Web の本体が `fandhe-web-dom` に残る機能はありません
  （#1521 で最後の autofill-otp を移しました）。マウントの解放は各機能 crate が登録します。
  DOM 出力の画面でしか動かない機能（autofill-otp・http-get）は、`#[fandhe::main]`（egui の canvas）の Web では `Unsupported` です。
  対応表の web セルの `detail` に「DOM 出力のみ」と書き、理由を `note` に書きます
- 引き継ぐ制約
  - Web の canvas は支援技術へ公開されないので、DOM 出力（`fandhe-web-dom`）を残します（`dom-output-architecture.md`）
  - watchOS / visionOS は REQ-3 の別構成のままです（`req3-implementation-policy.md`）
  - IME は egui 経由の迂回を使います（`ime-known-constraints.md`）

## 8. 機能 crate が共有するコードの扱い（#1183）

先行 5 機能の実績に合わせ、後から機械的に動かし直せる側を選びました。移す手順は
`docs/operations/capability-crate-migration.md`、道具は `scripts/device/migrate-capability.mjs` です。

| 種類 | 行き先 |
|------|--------|
| 1 機能だけが使う契約・型 | その機能 crate |
| エラー型 | 共有しない。crate ごとに `<Pascal>Error` を持ち、使うバリアントだけを写す。表示文言は `DeviceError` と同じ書き出しにしてテストで固定する |
| 他機能の OS 機能を実際に使う（例: `geofence` → `location`、`background_task` → `storage`） | 機能 crate から機能 crate へ依存する。依存先の宣言も一緒に入るため、権限の実態と合う |
| OS に触れない型・検証・定数・符号化を 2 機能以上が使う（例: `url_scheme`・`photo_picker::PickedPhoto`・`http::check_url`・表示用の復号 `photo_picker::decode_for_display`（任意の feature `display-decode`）） | `fandhe-device` に残す。機能 crate 同士で依存させない（使わない機能の権限・コンポーネントが宣言に混ざるため） |
| OS 層の定型（JNI・main thread・再描画・保存先の解決） | `fandhe-platform-<os>`・`fandhe-runtime` |

- 利用者は `fandhe-device` に直接依存しません。使うのは機能 crate で、共有型は機能 crate が再公開します
- `fandhe-device` は `forbid(unsafe_code)` を保ち、OS の API（Cocoa・Win32・JNI 等）を呼びません。Windows の標準ダイアログを
  PowerShell の子プロセスで開く組み立てと実行（`std::process`）は、ファイル選択・写真選択・フォルダ監視が共有し、非 Windows でも
  試験できるためここに置きます。macOS のフォルダ選択（`NSOpenPanel`）は使う機能 crate（`fandhe-cap-file-watch`）が持ちます
- 共通のエラー型は持ちません。各モジュールが使うバリアントだけの型（`file_picker::PickError`・`storage::StorageError`・
  `http::UrlRejected`・`url_scheme::InvalidUrl`・`eye_dropper::PickColorError`・`photo_library::InvalidPng`）を返し、
  機能 crate が自分の失敗型へ写します（旧 `DeviceError` は #1194 で撤去）

### 8.1 画面と effect ドライバの置き場

- 画面の状態機械は `fandhe-core/src/screens/` に残します（`fandhe-web-dom` が同じ型を使うため。移行を挙動の変わらない移動に保ちます）
- effect ドライバは機能 crate の `src/driver.rs` に置きます。`fandhe_core::screens` を参照してよいのは `driver.rs` だけです。
  契約と OS 実装は画面の状態型に依存させません
- 入口 crate `fandhe`（#1199）からは契約だけを再公開し、ドライバは再公開しません。そのため機能 crate は、ドライバ（画面の状態型を
  引数に取る effect と、その補助）を `pub mod driver` に置き、crate ルートからは再公開しません。crate ルートから出すのは契約と、
  状態型に依存しない入口（`platform_<stem>()`・begin / poll / discard・`reset_pending_tracking`・`register`・`shutdown` など）だけです。
  カタログ（`fandhe-gallery`）と Web の DOM 出力（`fandhe-web-dom`）は `fandhe_cap_<stem>::driver::…` を呼びます

### 8.2 汎用の機能と、フレームワークの外からの使い方

- HTTP・保存・クリップボードも他と同じ 1 機能 1 crate にします（`fandhe-cap-http-get`・`fandhe-cap-local-storage-kv`・`fandhe-cap-clipboard`）
- 全機能 crate は、画面の状態型に依存しない入口 `pub fn platform_<stem>()` と trait を crate ルートから公開します。
  フレームワークの外のアプリはこれを使い、effect は自分の状態型で書きます（実例: `fandhe-cap-device-identifier`）。
  `<stem>` は対応表の id の `-` を `_` にした名前で、別名は認めません。
  公開の有無は `node scripts/device/migrate-capability.mjs sync --check` が検査します
- OS がコールバック型で結果が非同期に届くため、同期の `platform_<stem>()` では実機能に届かない OS がある機能は、
  その OS 向けに begin / poll / discard 型の非同期の入口も crate ルートから公開します。
  前例は `fandhe-cap-file-picker` の `begin_file_pick` / `poll_file_pick` / `discard_file_pick` です。
  同期の `platform_<stem>()` はその OS で `Unsupported` のままにします（成功を偽装しません）。
  非同期の入口は次を満たします。実装の形は `docs/operations/capability-crate-migration.md` の
  「begin / poll / discard 型の公開入口」の行を参照します
  - 画面 effect と同じ要求の受け口を共有し、どちらかが進行中なら他方は busy で断ります（画面との排他）。
    公開側の届いた未取得の結果は画面から守ります。画面側の届いた未取得の結果は、画面が受け取らないまま
    （破棄・描画停止）残りうるため、公開入口の begin は受け口を空けて始めます。空けるときは結果を捨てず、
    画面の受け取り待ちへ移します。画面は移された結果をそのまま受け取ります（生きている画面の結果を失わせません）。
    受け取られない分は、画面の次の開始か機能の破棄で解放します（一時ファイルなどの資源を含む）
  - 結果は要求ごとに 1 回だけ届けます
  - 結果が届かないまま失われた要求は、失敗として 1 回だけ知らせます
  - discard は Rust 側の記録を捨てます。遅れて届いた結果は id で照合して捨て、新しい要求へ結びつけません。
    ネイティブの操作は記録を捨てるだけです。ブラウザ側で取り消せる操作（Web の WebAuthn・Digital Credentials・Payment Request。#1510）は、記録を捨てたうえで
    取り消しも依頼します。取り消しの結果が届くまで次の begin は busy のままで、届いた結果は同じく捨てます。
    ページから閉じられない選択ダイアログ（Web Bluetooth・WebUSB・WebHID・Web Serial・Contact Picker。#1511）は取り消せない操作として扱い、
    記録を捨てるだけです。Web Serial の選択の確定後の往復は取り消せるため、discard で後片付けまで通します
  - OS 側でまだ進行中なら、次の begin を OS の観測で busy にします
- HTTP の送信（http-request、#1483）は、要求どうしが OS の資源を取り合わないため、1 件の追跡ではなく上限つき（4 件）で
  複数の要求を同時に持ちます。画面と公開入口の排他は持たず、画面も公開入口の 1 利用者として自分の id だけを追います。
  上の「結果は要求ごとに 1 回」「失われた要求は失敗として 1 回」「discard 後の結果は id で照合して捨てる」は同じです。
  Web の http-get の非同期の入口は作らず、http-request の `GET` で代えます。契約は [http-request.md](http-request.md)
- 同期の入口が OS の完了まで待つ機能（calendar の `platform_calendar().add_event`・live-activity の `run_live_activity` など）も、
  同じ begin / poll / discard を公開します。同期の入口は期限を持たず（OS の操作は取り消せず、推測の期限で失敗を返すと後から効いて再試行で
  重複するため）、OS のコールバックが失われると呼び出し側のスレッドが戻りません。待ちを打ち切りたい呼び出し側は begin と poll を使い、
  戻れなくなったら discard します。discard は「未確定」を表し、失敗とは違います。OS 側で後から完了しうるので、結果は届かず、
  OS が進行中の間は次の begin が busy になります。同期の入口は begin と同じ経路の上で `PublicEntry::wait` が完了まで待つだけで、
  別の追跡を持ちません（実装は `fandhe_runtime::request_slot::PublicEntry`）
- 同期の入口が OS の完了まで待っても、OS 側の処理を取り消せる機能（bluetooth-le の走査・tts の発話）は begin / poll / discard を要しません。
  すでに公開している停止の入口が、OS のコールバックが来なくても同期の入口の待ちを戻します。期限は置きません
  （走査には権限ダイアログの応答待ちが入り、発話には長さの上限がないため）。discard は取り消せない操作のための部品で、
  取り消せる操作に使うと、詰まった OS の要求の間は次の begin が busy のままになります。Web の Promise 型で停止の入口を
  持たない機能は、discard が取り消しを兼ねます（上の discard の項）
  - bluetooth-le: 別スレッドから `stop_shared_scan` を呼ぶと、`scan` の待ちは `Cancelled` で戻ります。
    画面の走査も、結果がまだ画面へ渡っていなければ同じ呼び出しで `Cancelled` で終わります。Web（#1511 で機能 crate へ移した後）は
    走査ではなく利用者が 1 台を選ぶダイアログで、ページから閉じられないため `stop_shared_scan` は Web の要求に触れません。
    `begin_bluetooth_le` / `poll_bluetooth_le` / `discard_bluetooth_le` を使います
  - tts: `Tts::stop` が `Ok` を返した後は、止める前の発話の `wait_outcome` が戻ります。macOS・Windows（`CommandTts`）は
    子プロセスを止めて回収し、iOS・Android は OS の完了通知を待たずに待ちを確定させます
- 継続配信型の機能（束 `continuous-push`。位置が繰り返し届く location など）は、`platform_<stem>()` で最新値を読み続けられます。
  「ボタンで 1 回だけ取る」用途には `begin_<stem>` / `poll_<stem>` / `discard_<stem>` を公開します（location は #1458 で足します）。
  継続配信には要求ごとの配送がないので `RequestSlot` は使わず、受け口 1 件の記録（要求 id と開始時刻）と、
  共有の最新値とその受信時刻から結果を決めます
  - begin は OS の分岐なしで、どのスレッドから呼んでもかまいません（iOS・macOS は main の run loop、
    つまり egui のイベントループが回っていることが前提です）。配信が止まっていれば始め、失敗中ならやり直し
    （権限ダイアログが出ることがあります）、配信中なら止めずに続けます。配信中のものを始め直しません
  - 期限は begin の呼び出しから、単調時計（`Instant`）で測ります。location は 30 秒で、Windows の測位 1 回の期限に揃えます。
    権限ダイアログの応答待ちも期限に含めます
  - 結果は begin より後に届いた最初の値だけです。begin の前から持っていた値は返しません
  - 期限内に届いた値は、poll が期限の後でも成功として返します。期限までに値が届かなければ期限切れの失敗とし、
    期限後に届いた値は成功にしません。配信の失敗（権限拒否・サービス無効など）はそのまま失敗として返します
  - 結果は要求ごとに 1 回だけ届けます。期限内で未回収の要求があれば、次の begin は busy で断ります。
    期限を過ぎた要求は次の begin が捨てます
  - 配信の経路を持たない OS（location では Linux と wasm32）では、begin が `Unsupported` を返します
  - discard は id が一致したときだけ記録を捨てます。配信は画面と共有なので、discard でも期限切れでも止めません。
    権限ダイアログもそのまま残り、次の begin はその後に届く値を取ります
  - 守らない範囲: OS がキャッシュとして返す直近の値（Apple の `CLLocationManager.location`）は、begin の後に届いた値として
    扱います。期限を過ぎても poll されないまま次の begin に捨てられた id は、poll が結果を返さない（`None`）ままです
- 画面の制御の 5 機能（screen-wake-lock・screen-orientation・fullscreen-immersive・flashlight・multi-display。#1512）の Web は、
  trait の形で入口を分けます。正は各 crate の `contract.rs` の「Web（wasm32）」節です
  - trait が依頼と読み戻しに分かれている機能（screen-orientation・fullscreen-immersive）は、同期の `platform_<stem>()` の
    wasm32 分岐で実装を返し、begin / poll を足しません。依頼の `Ok` は依頼を出しただけを表し、Promise の結果は読み戻しにだけ表れます
    （macOS・Windows の全画面と同じ）
  - screen-orientation は固定の記録と全画面が document に 1 つしかないため、`web.rs` に document で 1 つの調停役を置き、
    公開入口と画面のマウントの依頼をすべて通します。ブラウザへの操作は一度に 1 つで、最後の希望が勝ちます。記録・巻き戻し・
    全画面の持ち主は調停役だけが書き、入口は受付番号で結果を待つだけです
  - `Ok` を「効いた」の意味で返す trait の機能（screen-wake-lock・flashlight・multi-display）は、同期の `platform_<stem>()` を
    wasm32 でも `Unsupported` のままにし、begin / poll / discard を足します。状態を持つ機能（screen-wake-lock・flashlight）は、
    いまの状態を同期で読む入口（`screen_wake_lock_held`・`flashlight_is_on`）も足します
  - 3 機能の公開入口は、上の「画面 effect と同じ要求の受け口を共有」の例外で、自分だけの受け口と資源（sentinel・トラック）を持ち、
    画面と共有しません。資源は取得ごとに独立していて、片方の解除が他方を壊さないためです（画面のマウント同士と同じ扱い）。
    公開入口の要求が途中の間の begin は busy で断ります
  - multi-display は公開入口で許可なしを返すため、Web 専用の `MultiDisplayError::PermissionDenied` を足します（ネイティブは返しません）
- 長く続く処理の 5 機能（on-device-llm・translation・speech-recognition・mic-record・screen-capture。#1513）の Web は、
  資源の持ち方で 2 つに分けます。正は各 crate の `contract.rs` の「Web（wasm32）」節です
  - Promise 1 つで終わり、`AbortController` で止められる機能（on-device-llm・translation）は、同期の `platform_<stem>()` を
    wasm32 でも `Unsupported` のままにし、begin / poll / discard を足します。セッション・翻訳器は要求ごとに作って捨てるため、
    公開入口は自分だけの受け口を持ち、画面と共有しません（#1512 の 3 機能と同じ例外）。discard は中止を送り、Promise の確定まで busy です
  - 開始と停止に分かれて続く機能（speech-recognition・mic-record・screen-capture）は、既存の公開入口に wasm32 分岐を足し、
    ネイティブと同じく画面と受け口 1 つを共有します。認識セッション・マイクのストリーム・画面共有のストリームは要求 1 件に結びつけて
    1 か所だけが作り・止め・捨てます（#1585 の調停役と同じく、書く場所を 1 つにする）。screen-capture は trait が依頼の受理だけを
    返すため、`platform_screen_capture()` の wasm32 分岐で Web のエンジンを返します。ほかの 2 機能の `platform_<stem>()` は `Unsupported` のままです
  - 期限・録音や録画の長さは `performance.now()` で測ります。`pagehide` は進行中の要求を止めて中断の失敗で確定し、`pageshow` で
    再開しません。裏に回っただけ（`visibilitychange` で hidden）では止めません。画面のマウントの破棄は、そのマウントの要求だけを止めます
  - ページから閉じられない許可ダイアログ・共有の選択の間は、discard しても確定まで busy です（#1509 と同じ）
- 変換・監視の 3 機能（media-transcode・video-transcode・file-watch。#1514）の Web は、ネイティブと同じ契約の値を返します。
  正は各 crate の `contract.rs` の「Web（wasm32）」節です
  - media-transcode・video-transcode は、同期の `platform_<stem>()` を wasm32 でも `Unsupported` のままにし、begin / poll / discard を
    足します。WebCodecs はコンテナを作らないため、符号化チャンクを `fandhe-device` の m4a / MP4 の書き出しで包み、ネイティブと同じ
    `check_m4a` / `check_mp4_video` に通したバイト列だけを返します。Web だけの型は作りません（`#[fandhe::main]` は OS をまたいで同じ契約を
    返すため）。包める形式は AAC-LC と H.264 だけで、Opus・VP9・VP8 しか使えないブラウザは公開入口で `Unsupported` です
    （DOM 出力の画面は移す前と同じく落として表示します）。codec は要求ごとに作って閉じるため、公開入口は自分だけの受け口を持ちます
  - file-watch は `FileSystemObserver` の通知も合図なので、`platform_file_watch()` の wasm32 分岐で Web のエンジンを返します（midi と同じ）。
    `dir` は OPFS の根からの相対パスです。開始の確定は返り値の後になるため、開いた後の失敗は `Failed` の合図で届きます。走査は
    `entries()` が Promise のため、begin / poll / discard を足します
  - 期限は `performance.now()` で測ります。変換は `pagehide` で止めて中断の失敗で確定し、`pageshow` で再開しません。監視は
    `pagehide` で止めず、`pageshow` で戻ったら `Changed` を 1 回送ります
- 隠した input 要素で選択画面を開く 6 機能（file-picker・tsv-parse・photo-picker・barcode-scan・video-capture・color-picker。#1515）の
  Web は、`fandhe-platform-web` の隠した input の土台を共有します。正は土台の crate doc と各 crate の `contract.rs` の「Web（wasm32）」節です
  - 土台は要求ごとに `<input>` を作って `document.body` へ足し、同期で開き、`change`・`cancel` で 1 回だけ確定します。確定・閉じる・
    画面のマウントの破棄のどの経路でも、要素・購読・完了の手が捕まえた値を表から外して drop します。マウントの分の解放は土台が
    自分で `on_mount_release` に登録します
  - 結果は `change` の後に届くため、同期の `platform_<stem>()` は `Unsupported` のままで、begin / poll / discard の wasm32 分岐を
    使います（file-picker・photo-picker・barcode-scan は既存の入口、color-picker は `discard_color_pick` を足します）。
    video-capture だけは trait が受理だけを同期で返す形なので、`platform_video_capture()` の wasm32 分岐で Web の実装を返します。
    tsv-parse は `begin_file_pick` の結果を `fandhe_core::tsv::parse_tsv` へ渡します
  - input は要求ごとに独立した要素のため、公開入口は自分だけの受け口を持ち、画面と共有しません（#1512〜#1514 と同じ例外）
  - ブラウザの選択画面はページから閉じられませんが、discard は確定を待たずに次の begin を通します。`cancel` を出さないブラウザや
    閉じた通知の無い `<input type="color">` では確定が来ず、#1511 のように確定まで busy にすると戻れないためです。color-picker は
    `Cancelled` を返さず、呼び出し側の「やめる」で discard します
  - 期限は張らず、`pagehide`・`visibilitychange` でも閉じません（モバイルはカメラ・写真のアプリへ移ってページが隠れるのが正常なため）
- カメラの映像を受ける 2 機能（camera-capture・camera-preview-stream。#1516）の Web は、`fandhe-platform-web` のカメラの土台
  （`getUserMedia`・DOM に入れない `<video>`・縮小用の `<canvas>`・drop 1 か所の解放）を共有します。正は土台の crate doc と、
  camera-capture の crate doc・camera-preview-stream の `contract.rs` の「Web（wasm32）」節です
  - camera-capture は trait の `capture` が撮れた画像を同期で返す形のため、同期の `platform_camera_capture()` は `Unsupported` のままで、
    `begin_camera_capture` / `poll_camera_capture` / `discard_camera_capture` を全ターゲットに足します（wasm32 以外は `Unsupported`）。
    結果は元の寸法の RGBA で、ネイティブと同じ `Image` の上限を通します
  - camera-preview-stream は trait の `start` がすぐ session を返して結果を sink へ届ける形のため、`platform_camera_preview_stream()` の
    wasm32 分岐で Web の実装を返します（screen-capture と同じ）。session は id だけを持ち、JS の値は `web.rs` の表に置きます。ズームは
    同期で `Unsupported` です（macOS と同じ）
  - ストリームは要求ごとに独立しているため、公開入口は自分だけの受け口を持ち、画面と共有しません（#1512 と同じ例外）
  - 許可ダイアログの応答待ちには期限を張らず、ページから閉じられないため discard しても応答まで次の begin は busy です（mic-record と同じ）。
    映像を受け始めた後の hidden と `pagehide` は、camera-capture では取り消し、camera-preview-stream では停止（背景・画面を離れた）で、
    どちらも再開しません。許可ダイアログの表示中の hidden では止めません（モバイル Chromium はダイアログの表示中に hidden になるため）
- メディア要素を使う 4 機能（media-playback・now-playing-controls・media-cast・picture-in-picture。#1517）の Web は、どれも trait が
  要求を同期で受けて結果を snapshot（now-playing-controls は `publish` に渡した受け口）で読む形のため、`platform_<stem>()` の wasm32 分岐で Web の
  実装を返します（camera-preview-stream と同じ）。実装は id だけを持ち、JS の値は `web.rs` の表に置きます。正は各 crate の
  `contract.rs` の「Web（wasm32）」節と、`fandhe-platform-web` の crate doc です
  - WAV を `<audio>` で鳴らす media-playback と media-cast は、`fandhe-platform-web` の音声の土台（Blob・blob URL・`<audio>`・
    `play()` の例外の分類・drop 1 か所の解放）を共有します
  - `play()`・`remote.prompt()`・`requestPictureInPicture()` は transient activation を要るため、trait の `play`・`show_picker`・
    `start` は呼ばれた中で同期にブラウザの API を呼び、確定は snapshot で返します。`#[fandhe::main]` ではボタンを押したフレームの中で
    呼びます
  - 期限はネイティブと同じく呼び出し側が測ります。Web では `performance.now()` で測り、`Instant::now()`・`SystemTime::now()` は
    使いません
  - 公開入口と画面（DOM 出力のマウントごと）は資源を共有しません。ただし `mediaSession` と小窓（`pictureInPictureElement`）は
    ページに 1 つのため、最後に使った側が持ち、前の持ち主は外れます（now-playing-controls は前の受け口を閉じ、
    picture-in-picture は `Exited` になります）
  - `pagehide` と `visibilitychange` の扱いは移す前と同じです。media-playback は両方で `Interrupted`、media-cast は `pagehide` だけで
    `Interrupted`、picture-in-picture は `pagehide` だけで小窓を閉じ、now-playing-controls は hidden の間の操作を捨てます。
    どれも戻っても再開しません
  - now-playing-controls の `clear` は Web では action handler を `null` にせず、受け口だけを閉じます（`null` にすると
    ブラウザの既定動作がページの `<audio>` を直接動かすため）
- Service Worker を使う 2 機能（background-task・background-download。#1518）の Web は、trait が依頼と読み戻しに分かれているため、
  `platform_<stem>()` の wasm32 分岐で Web の実装を返します（screen-orientation と同じ）。正は各 crate の `contract.rs` の
  「Web（wasm32）」節と、`fandhe-platform-web` の crate doc です
  - 専用の Service Worker の登録と `active` 待ち・例外の `name` の分類は、`fandhe-platform-web` の Service Worker の土台を共有します。
    スクリプトは機能 crate の `web/` に置き、機能の宣言の `web.files` で `cargo fandhe build --os web` が成果物の直下へ写します
  - 依頼の `Ok` は受け付けただけを表し、非同期の失敗は次の依頼まで読み戻しに表れます（background-task は `state` の `Err`、
    background-download は `status` の `Failed`）。前の依頼が確定する前の依頼は busy で断ります
  - 読み戻しは最後に読んだ値を返し、飛行中でなければ非同期に読み直して、変わったら `request_repaint()` を呼びます。
    最初の読み出しが終わるまでは `Err` で、未予約・未開始と見せません
  - 公開入口と画面（DOM 出力のマウントごと）は表を共有しません。ブラウザ側の保存先と Service Worker の登録はオリジンに 1 つです
- 起動時の入力・manifest の 4 機能（url-scheme・app-shortcuts・share-receive・file-association。#1519）の Web は、trait が同期で
  結果を返せるため、`platform_<stem>()` の wasm32 分岐で Web の実装を返します。正は各 crate の `contract.rs`
  （share-receive は `lib.rs`）の「Web（wasm32）」節です
  - 起動時の URL・`launchQueue` はページに 1 つなので、受け口（static の受信箱）と 1 回限りの読み込みを公開入口と画面で共有します。
    画面ごとに持つのは通知先だけです
  - クエリの値は置換なしで復号し、受信箱の検査（scheme・長さ・制御文字・UTF-8、ファイルは拡張子とサイズ）に通します
  - `fandhe-platform-web` に新しい土台は足しません（共有するのは `query_param_bytes` だけ）
  - manifest の `share_target`・`shortcuts`・`file_handlers` は機能の宣言（`[package.metadata.fandhe.web.manifest]`）から、
    その機能を選んだアプリの manifest にだけ入ります（#1627）。値は機能 crate の固定値です。着地 URL は受け口・目印のクエリ
    （url-scheme の `url`、file-association の `file_launch`）だけを持ち、どの画面を出すかはアプリがクエリから決めます。
    基礎 manifest に同じメンバーを書くとエラーです（`capability-declaration.md` 7 節）。`protocol_handlers` はハンドラの URL が
    アプリごとに違うため、アプリの基礎 manifest に書きます
  - 基礎 manifest に `shortcuts`・`file_handlers` を書いていたアプリは、次の順で移します
    1. 基礎 manifest から 2 つのメンバーを消します。残すと `cargo fandhe gen|run|build --os web` がメンバーと機能の id を挙げて止まります
    2. 着地 URL の `?screen=` で画面を選んでいたアプリは、クエリ `url`（ショートカット）・`file_launch`（ファイルの関連付け）の
       有無で選びます
    3. 出力の manifest に機能の固定値（ショートカット「デモを開く」、`.txt`）が入ることを確かめます。違う項目は書けません
       （差し替えの手段は作っていません。`capability-declaration.md` 5 節）
- WebXR の 2 機能（ar・ar-camera-view。#1520）の Web は、trait が開始・停止と最新値の読み戻しに分かれているため、
  `platform_ar()` の wasm32 分岐で Web の実装を返します（compass-heading と同じ形）。正は `fandhe-cap-ar` の `contract.rs` の
  「Web（wasm32）」節です
  - WebXR のセッションはページに 1 本で、公開入口と画面が同じものを読みます。`requestSession` は利用者の操作の同期区間で呼ぶため、
    `#[fandhe::main]` のアプリはボタンを押したフレームの中で `start` を呼びます
  - 許可を待つ間と開始の用意の間の `read` は `AwaitingPermission` を返し、期限に数えません。ブラウザ側の終了（戻る操作）は失敗にせず、
    待機へ戻します
  - 映像はブラウザが合成するので `read_frame` は `None` です。`fandhe-platform-web` に新しい土台は足しません
- DOM 要素に依存する 5 機能（autofill-otp・drag-drop・pen-stylus・print・print-screen。#1521）は、ブラウザが canvas の
  ページでも許すかで分けます。正は各 crate の `contract.rs`（drag-drop は `lib.rs`）の「Web（wasm32）」節です
  - print・print-screen: `window.print()` と `body` 直下の印刷用ブロックで足りるので、`platform_print()` の wasm32 分岐で
    Web の実装を返します。画像は 2D の `<canvas>` に写して印刷し、結果は常に `Unconfirmed` です
  - pen-stylus: Pointer Events が種類・筆圧・傾きを `window` へ届けるので、`platform_pen_stylus()` の wasm32 分岐で Web の
    実装を返します。位置はネイティブと同じく egui から取ります
  - drag-drop: Drag and Drop API が文書全体へ届き、File API で中身を読めるので、`platform_drag_drop()` の wasm32 分岐は
    iOS・Android と同じく通常は出来事を返し、購読の登録に失敗したときだけ
    `Err(DropSetupError)` を返します
  - autofill-otp: canvas の文字入力は eframe の隠し `<input>` 1 つを全ての入力欄が共用し、ヒントを付ける欄が無いので、
    `#[fandhe::main]` の Web では `Unsupported` のままです。実装は機能 crate へ移しますが、動くのは DOM 出力の画面だけです
  - 5 機能とも `fandhe-platform-web` に新しい土台は足しません
- 次の機能は非同期の入口を要しません。同期の入口が OS の完了まで待って実結果を返せる機能と、
  実機能に届く経路がどこにもない OS（対応表で `no` や保留のもの。`Unsupported` 固定）です
- 保存先の解決（Android の `data_dir`・iOS の `documents_dir`・デスクトップの既定）は `fandhe-cap-local-storage-kv` が持ちます。
  他機能は「OS 機能を実際に使う」場合として依存します

## 9. 未決事項

いずれも本書では決めません。担当 issue を併記します。

- 1.0 以降の版の上げ方。案は `versioning-policy.md` の 6 節にあります（0.x の間の方針は同書で決めた、#1224）
- `fandhe-platform-apple` の弱リンク・`-rpath`・clang_rt の届け方（#1168 の後続）。
  `cargo:rustc-link-arg` は、出した package 自身の bin・cdylib・テストにしか効かず、依存元へ伝わりません
  （Cargo の build-scripts 文書の `rustc-link-arg` 節）。`rustc-link-lib` は rlib 経由で伝わります。
  Swift 薄層（`compile_swift`）と弱リンクの framework（`weak_link_framework`）はこの制約を受けるため、
  rlib の機能 crate の `build.rs` から呼ぶと最終成果物へ届きません。先行 5 機能は Swift 薄層も弱リンクも
  使わないので影響せず、該当機能を移すときに解決します。該当する 6 機能（alarm・image-generation・live-activity・on-device-llm・
  screen-capture・translation）は `links` メタデータで公開し、最終成果物（`fandhe-gallery`）の `build.rs` が出し直しています。
  利用者のアプリがこれらを選ぶときは同じ出し直しが要ります（`#[fandhe::main]` では吸収できません）
- Linux の `fandhe-platform-*` は作りません。対応表に Linux の列が無いためです。必要になったら足します
- 名前の確定と予約（#1215）、Windows のパッケージ ID（#1208）。
  パッケージ ID の方針は `windows-package-identity-consideration.md` §7 で決まり、パッケージの作成と署名が残っています
- crates.io の新規 crate の公開は、既定で 5 個の後 10 分に 1 個です（crates.io の `src/rate_limiter.rs`）。
  160 個では約 26 時間かかるため、`scripts/release/publish-crates.sh` が 429 で待ってやり直します（#1217）

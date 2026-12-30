<!-- markdownlint-configure-file { "MD024": { "siblings_only": true } } -->
# Changelog

利用者のコード・設定・ビルドに効く変更を、全 crate まとめて書きます。
書き方と版の上げ方は [docs/architecture/versioning-policy.md](docs/architecture/versioning-policy.md) にあります。

- 0.3.0 から crates.io に公開しています（それより前の版は公開していません）。見出しの版は各 crate の `Cargo.toml` の版、日付は版を区切った日です
- `[Unreleased]` は、版を区切った後に `main` へ入った変更です。git で依存するときは、ここも読んでください
- 手を入れないとビルドや動作が変わりうる変更は、見出しを「破壊的変更:」で始めます
- 機能 crate と CLI（`cargo fandhe`）の追加は網羅していません（#1224 より前の分）。使える機能は対応表
  （`docs/device/`）、CLI は [docs/guide/getting-started.md](docs/guide/getting-started.md) が正です
- 2026-10-14 の初回公開より前の項目の番号（#587・#680・#726）は、旧リポジトリのものです

## [Unreleased]

### Android でキー操作の後に起動して入力欄をタップしても画面が明るくならない（#2213）

#### 修正

- `cargo fandhe run|build --os android` が生成する MainActivity は、描画面に OS の既定のフォーカス強調を重ねさせない。
  物理キーボードやリモコンのキーを押した後に起動して入力欄をタップすると、画面全体に白の半透明が重なっていた。
  MainActivity を自分で書くアプリは、`super.onCreate` の後に
  `mSurfaceView.setDefaultFocusHighlightEnabled(false);` を足す（API 26 以上だけで呼ぶ）

### Android で使わない GPU のメモリを持ち続けない（#1293）

#### 変更

- Android の起動で GPU のメモリをまとめて取る塊を、128 MiB から 8 MiB に小さくする（足りなければ育つ）。
  RAM 8 GB の端末で待機メモリが約 126 MB 減る見込み（計算。実機は未計測）。アプリのコードは変えなくてよい

### Android の GPU の用意を窓より先に始める（#2207）

#### 変更

- Android の起動で、GPU の用意（Vulkan の instance・adapter・device）を、窓を待つ間に別スレッドで始める
  （エミュレーターで約 12 ms 短い）。アプリのコードと Android の殻は変えなくてよい

### iOS・Android は OS の日本語フォントで描く（#2171）

#### 変更

- iOS・Android のアプリに Noto Sans JP（約 4.5 MB）を同梱せず、OS のフォントで描く。
  iOS の字形は Noto Sans JP からヒラギノ角ゴシック（W4）に変わる。
  行の高さは文字サイズの約 1.45 倍から 1.5 倍になり（14 pt で 1 pt）、英数字の幅は 1 割ほど広くなる。
  英数字の多い行は折り返す位置が変わることがある
- Android は OS の Noto Sans CJK JP を使い、標準の構成では字形は変わらない。メーカーが日本語フォントを
  差し替えた端末では、そのフォントになる。OS に日本語フォントが無い端末では日本語を表示できない
- Android の `fonts.xml` は、コメントの中の定義・斜体・読めないファイルを飛ばして選ぶ（#2216）
- OS のフォントに無い記号（♥・☀ など）は egui 同梱の記号フォントで描くため、少し小さく見えることがある
- デスクトップ・Web は今までどおり Noto Sans JP を使う

## [0.3.0] - 2026-12-17

### iOS の release の組み立てに LTO を既定で入れる（#2184）

#### 変更

- `cargo fandhe run|build --os ios --release` と `submit --os ios` は、cargo へ `lto = "fat"`・`codegen-units = 1` を
  環境変数で渡す。実行体が小さくなり（ベンチのアプリで 13.19 → 11.31 MB）、組み立ては遅くなる（冷えた状態で 42 → 62 秒）
- ワークスペースの root の `Cargo.toml`・`.cargo/config.toml` の `[profile.release]` か
  `CARGO_PROFILE_RELEASE_LTO`・`CARGO_PROFILE_RELEASE_CODEGEN_UNITS` に書いた鍵は上書きしない。
  今までどおりにするなら `lto = false`・`codegen-units = 16` を書く

### iOS の最初の描画を scene の活性化まで待たせない（#2162）

#### 変更

- iOS の起動で、最初の描画を scene が前面へ出る時点（willEnterForeground）に早める（シミュレーターで約 160 ms 短い）。
  アプリの最初の `update` は scene が inactive のうちに呼ばれるため、起動直後に前面（active）を条件にする
  OS の呼び出し（アプリ内レビューの依頼など）は、最初のフレームでは前面の scene が無い扱いになることがある。
  通知・BGTask による背面での起動では、今までどおり窓を作らない

### Android の versionCode を指定できる（#2128）

#### 追加

- `[package.metadata.fandhe-app.android] version-code` と `cargo fandhe run|build --os android --version-code <N>` で、
  殻の `versionCode` を指定できる（1〜2100000000。両方あれば `--version-code`、どちらも無ければ今までどおり 1）。
  `submit --os android` は、この値と Play にある最大 + 1 の大きい方を付ける

### macOS のカメラ撮影で露出が合ってから撮る（#2153）

#### 修正

- `fandhe-cap-camera-capture` の macOS 版は、カメラを開いた直後の露出が合う前の 1 枚（ほぼ黒い）を撮らない。
  映像の明るさが落ち着くのを待ってから撮る。待ちはカメラを開いてから 3 秒まで
  （映像が届かない・明るさを測れないカメラでも 3 秒で撮る）
- 撮影 1 回にかかる時間が、待ちの分だけ延びる（内蔵カメラで約 2 秒）
- 機能の宣言の macOS の `frameworks` に `CoreMedia`・`CoreVideo` を足す

### iOS の release で実行体の記号表を除く（#2163）

#### 変更

- `cargo fandhe run|build --os ios --release`（`--device` も）が、実行体の記号表を除く（`-C strip=symbols`）。
  Xcode の release の既定と同じで、比較用のアプリで `.app` が 2 MB ほど縮む。
  クラッシュの記録で関数名を読みたいときは、`--release` を付けずに作る

### Android の release で使われない Java のコードを消す（#2163）

#### 変更

- `cargo fandhe run|build --os android --release` の殻の R8 が、使われないクラス・メソッドを消す
  （比較用のアプリで `classes.dex` が 5.5 MB から 0.9 MB）。名前は変えない。R8 は互換モードで動かす。
  JNI が名前で引く `com.fandhe.platform`・GameActivity（`com.google.androidgamesdk`）は丸ごと残す

#### 移行手順

1. 重ね置き（`eject/android/shell/`）で `com.fandhe.platform` の外に Java を足し、
   それを JNI・反射だけから呼ぶアプリは、そのクラスを `-keep` する規則を殻の `app/proguard-rules.pro` へ足す
2. `[package.metadata.fandhe-app.android]` の `java`（`docs/architecture/capability-declaration.md`）で足した Java を
   JNI・反射だけから呼ぶアプリは、そのクラスを `com.fandhe.platform` の下へ移すか、
   殻を重ね置きして同じ `-keep` の規則を `app/proguard-rules.pro` へ足す（宣言に `-keep` を書く欄は無い）

### iOS の集中モードの状態で Info.plist に NSUserActivityTypes を出す（#2139）

#### 修正

- `fandhe-cap-focus-mode-status` の宣言の `info-plist` に `NSUserActivityTypes = ["INStartCallIntent"]` を足す。
  communication の entitlement を持つアプリは、このキーが無いと App Store の提出の検証で拒まれうる（ITMS-90894）
- アプリの追記（`fandhe-app.ios.info-plist`）や別の機能が同じキーを書いたときは、配列の和集合になる

#### 移行手順

1. 要らない。`cargo fandhe gen` で作り直すと Info.plist に入る

### iOS の集中モードの状態で通知の許可も求める（#435）

#### 修正

- `fandhe-cap-focus-mode-status` の iOS 版は、集中モードの許可に加えて通知の許可（alert）を求める。
  OS が両方の許可を求めるため（Apple のサンプルの注記）、両方がそろうまで「オフ」を出さない
- 通知を拒否したときは、集中モードを拒否したときと同じく「許可なし」（`PermissionDenied`）を返す
- 機能の宣言の `frameworks` に `UserNotifications` を足す

#### 移行手順

1. この機能を使う iOS アプリでは、初回に通知の許可を尋ねる画面が出る。
   通知を拒否済みの端末では、設定アプリでこのアプリの通知を許可する

### iOS の署名で CloudKit の環境を文字列 1 つにする（#2099）

#### 修正

- `cargo fandhe run|build --os ios --device`・`submit` の署名で、iCloud を宣言したときの
  `com.apple.developer.icloud-container-environment` を、プロファイルの候補の配列でなく文字列 1 つにする。
  開発用のプロファイルなら `Development`、配布用なら `Production`。配列のままだと CloudKit を使う機能
  （cloud-db-sync の保存・読み込み）を呼んだ時点でアプリが落ちていた

#### 移行手順

1. `cargo fandhe` を入れ直し、実機の run・submit で作り直す（宣言・設定の変更は要らない）

### iOS の Info.plist に向きの既定を入れる（#2125）

#### 修正

- gen の iOS の Info.plist に、Xcode の新規 iOS アプリと同じ向きの既定を足す。
  `UISupportedInterfaceOrientations~ipad` は 4 方向、`~iphone` は縦と左右の横。
  iPad の 4 方向が無いと App Store Connect が 90474 で拒否する
- `[package.metadata.fandhe-app.ios]` の `info-plist` で向きのキー（`UISupportedInterfaceOrientations` と
  その `~ipad`・`~iphone` など）を 1 つでも書くと、既定は出さず書いた値だけを使う

#### 移行手順

1. eject した `Info.plist` を使っているなら、向きのキーを書き足すか、消して生成へ戻す
2. iPhone で横向きにしたくないなら、`info-plist` に `"UISupportedInterfaceOrientations~iphone"` を書く。
   向きのキーを 1 つでも書くと `~ipad` の既定も出なくなるため、`"UISupportedInterfaceOrientations~ipad"` に
   4 方向（`UIInterfaceOrientationPortrait`・`UIInterfaceOrientationPortraitUpsideDown`・
   `UIInterfaceOrientationLandscapeLeft`・`UIInterfaceOrientationLandscapeRight`）もあわせて書く。
   書かないと iPad の 4 方向が欠け、App Store Connect が 90474 で拒否する
3. `cargo fandhe` を入れ直し、`cargo fandhe submit --os ios` で送り直す

### iOS の提出で App Store Connect が .ipa を受け取るようにする（#2123）

#### 修正

- `cargo fandhe run|build|submit --os ios` の `.app`・`.appex` の Info.plist に、Xcode が組み立て時に足す版のキー
  （`DTPlatformName`・`DTSDKName`・`DTXcode` など 9 個）を足す。無いと App Store Connect が 90507・90534 で拒否する
- 実機向けの Info.plist の `UIRequiredDeviceCapabilities` に `arm64` を足す。無いと 90502 で拒否する
- gen の iOS の Info.plist に `LSRequiresIPhoneOS` を足す（Xcode と同じ）

#### 移行手順

1. eject した Info.plist や `info-plist` の追記に上の版のキーがあれば消す（組み立て時に決まる値のため、あると止まる）。
   `UIRequiredDeviceCapabilities` を書いているなら `arm64` を含める
2. `cargo fandhe` を入れ直し、`cargo fandhe submit --os ios` で送り直す

### Android の targetSdk を 36 にする（#2120）

#### 修正

- `cargo fandhe run|build --os android` の殻の `compileSdk`・`targetSdk` を 35 から 36 にする。
  Google Play は targetSdk 35 の .aab を内部テストでも受け付けない
- MainActivity に `android:enableOnBackInvokedCallback="false"` を付ける。targetSdk 36 では Android 16 以降の端末で
  予測型の「戻る」が既定になり、画面の戻る（`Event::BackRequested`）が届かなくなるため

#### 移行手順

1. `scripts/android/setup-android-env.sh` をもう一度実行し、`platforms;android-36` を入れる
2. 作り直した .aab を Play へ上げ直す

### 破壊的変更: age-range の結果と申告の方法を後から足せる形にする（#2070）

#### 破壊的変更

- `fandhe::age_range::AgeRangeOutcome` と `fandhe::age_range::Declaration` に `#[non_exhaustive]` を付けた。
  `_` の腕の無い網羅 `match` はコンパイルが壊れる

#### 移行手順

1. 2 つの型の `match` に `_` の腕を足す（今後足す結果・方法を、その腕でどう扱うかを決めておく）

### iOS の実機・提出の署名で、キーチェーンのグループを具体的な値にする（#2101）

#### 修正

- `cargo fandhe run|build --os ios --device`・`submit` の署名（本体・拡張）の `keychain-access-groups` を、
  プロファイルのワイルドカード（`<prefix>.*`）でなく `<application-identifier の接頭辞>.<bundle id>` にする（Xcode と同じ）。
  アプリが `keychain-access-groups` を宣言していればその値にし、値の `$(AppIdentifierPrefix)` も置き換える

### 破壊的変更: iOS の実機・提出の署名に、宣言に無い entitlement を入れない（#2094）

#### 破壊的変更

- `cargo fandhe run|build --os ios --device`・`submit` の署名（本体・拡張）は、宣言したキーと基本のキー
  （`application-identifier`・`com.apple.developer.team-identifier`・`get-task-allow`・`keychain-access-groups`・
  `beta-reports-active`）だけを残す。App ID で有効なだけでアプリが宣言していない capability のキーは、
  プロファイルの値のまま署名に入らなくなる。iCloud（`com.apple.developer.icloud-services`）を宣言したときの
  `com.apple.developer.icloud-container-environment` だけは、今までどおりプロファイルの値で残す

#### 移行手順

- 宣言せずにプロファイルの capability で動かしていたキー（例: `com.apple.developer.associated-domains`）は、
  アプリの `[package.metadata.fandhe-app.ios.entitlements]` に書く
- push は `"aps-environment" = "development"` と書く。App Attest の環境と同じく、プロファイルが宣言の値を許さず
  値が 1 つだけなら（App Store 用の `production`）、その値で署名する

### 端末・アプリの真正性証明が iOS で使える（#1218）

#### 追加

- iOS の `fandhe::app_attest::platform_app_attest()` が App Attest（`DCAppAttestService`）を使う。1 インストールに鍵を 1 つ持ち、
  最初の `attest` は `Proof::Attestation`、以後は同じ鍵の `Proof::Assertion` を返す。Mac・シミュレータは `Unsupported`
- 失敗は `Internal(SERVER_UNAVAILABLE)`（鍵を残し、次の要求で attest し直す）と `Internal(KEY_LIMIT)`（1 プロセスで鍵を
  作るのは 2 回まで）が増える。サーバーが鍵を拒んだときは `discard_key` で捨てる
- iOS の `attest` は、残り時間が `ATTEST_DEADLINE` の半分未満なら attestation を始めず `Internal(TIMEOUT)` を返す
- 宣言から iOS で framework `DeviceCheck` をリンクし、`App.entitlements` に
  `com.apple.developer.devicecheck.appattest-environment` = `development` が載る。App ID に App Attest の capability を付けた
  プロファイルで署名する。配布版（TestFlight・App Store）は値によらず本番の環境を使う
- `cargo fandhe run|build --os ios --device`・`submit` は、App Attest の環境の宣言の値をプロファイルが許さず、
  プロファイルの値が `development`・`production` の 1 つだけなら、その値で署名する

### 破壊的変更: app-attest の結果が attestation か assertion かを持ち、鍵の番号と捨てる入口が増える（#1218）

#### 破壊的変更

- `fandhe::app_attest::AppAttest::attest` の戻り値が `Attestation` から `Attested`（`proof: Proof` と
  `key: KeyNumber`）に変わる。`Proof` は `Attestation(Attestation)` か `Assertion(Assertion)`
- `AppAttest` に `discard_key(KeyNumber)` と `discard_current_key()` が増える。`AppAttest` を実装している型は
  この 2 つを足す
- `Attestation` は iOS では CBOR の attestation object 1 つを `certs` の 1 要素に持つ（Android は今までどおり
  DER の証明書チェーン）

#### 移行手順

- `attest` の結果は `attested.proof` を `match` して使う。Android は常に `Proof::Attestation` を返す
- 結果の鍵をサーバーが登録していない・拒んだ、または attestation をサーバーへ送れなかったときは、
  `discard_key(attested.key)` を呼ぶ。番号の付いた結果が無いときは `discard_current_key()` を使う。
  Android はどちらも何もしない
- 検査は `check_proof` を使う（`check_result` は証明書チェーンの検査として残る）

### ゲームのサインインが iOS で使える（#1218）

#### 追加

- feature `game-center` と `fandhe::game_center::platform_game_center()`。`sign_in` は Game Center へサインインする。
  未サインインなら OS のサインイン画面を出し、`SIGN_IN_TIMEOUT`（120 秒）まで利用者の操作を待つ。
  失敗は `GameCenterError`（未サインイン・アプリの未登録・制限など）で返す。iOS 以外は `Unsupported`
- 宣言から iOS の `App.entitlements` に `com.apple.developer.game-center` が載る。App ID に Game Center の capability を付けた
  プロファイルで署名する。ランキング・実績は扱わない

### ファイルアプリへの保存先の表示が iOS で使える（#1218）

#### 破壊的変更: `file-provider` を選ぶと iOS で App Group と拡張のプロファイルが要る

- iOS の本体と拡張 `FandheFileProvider` の entitlements に App Group `group.<app-group-prefix>.file-provider` が入る。
  実機へ入れるには、本体と拡張（`<bundle-id>.fileprovider`）の App ID に App Groups の capability を付けて
  この App Group を割り当て、プロファイルを作り直す
- `cargo fandhe run|build --os ios --device`・`submit --os ios` は、拡張のプロファイル
  `FANDHE_IOS_PROVISIONING_PROFILE_FILEPROVIDER` が無ければ組み立て前に止まる（getting-started.md 8.5 節）

#### 追加

- `cargo fandhe run|build --os ios` が、拡張 `FandheFileProvider`（File Provider の複製型）を `PlugIns/` に入れる
- iOS の `file-provider` は、App Group のコンテナの `file-provider/` をファイルアプリの場所 1 件として出す。
  本体が操作の前にドメインを登録し、置く・消すの後にファイルアプリへ知らせる。ファイルアプリからの保存・開く・
  書き換え・削除が本体の一覧に届く。拡張を入れていない成果物・App Group が取れない場合は `Unsupported`

### iCloud のキー値同期が iOS で使える（#154）

#### 破壊的変更: `cloud-kv-sync` を選ぶと iOS に iCloud の entitlement が要り、`CloudKvSyncError` に `InvalidKey` が増える

- iOS の `App.entitlements` に `com.apple.developer.ubiquity-kvstore-identifier` が入る。実機へ入れるには、
  App ID に iCloud（Key-value storage）の capability を付けてプロファイルを作り直す
- キーが空か UTF-16 で 128 文字（`MAX_KEY_UTF16`）を超えると、OS へ渡さずに
  `fandhe_cap_cloud_kv_sync::CloudKvSyncError::InvalidKey` を返す。
  `CloudKvSyncError` を網羅して `match` しているコードは、この変種の腕（または `_`）を足す

#### 追加

- iOS は `NSUbiquitousKeyValueStore` で 1 キーの文字列を読み書きし、他の端末の変更の通知を受け取る

### 年齢区分の確認が iOS で使える（#1218）

#### 破壊的変更: `age-range` を選ぶと iOS でリンクの指定と Declared Age Range の capability が要る

- Swift 薄層を持つため、アプリの `build.rs` で `import_link_args("fandhe_cap_age_range")` を呼ぶ
  （getting-started の 10.1 節）。呼ばないと iOS のリンクが失敗する
- iOS の `App.entitlements` に `com.apple.developer.declared-age-range` が入る。実機へ入れるには、
  App ID に Declared Age Range の capability を付けてプロファイルを作り直す

#### 追加

- iOS 26 以上で `age-range` が OS に年齢区分の共有を求め、下限・上限と申告の方法を返す。ほかの OS は `Unsupported` のまま

### 集中モードの状態が iOS で使える（#1218）

#### 破壊的変更: `focus-mode-status` を選ぶと iOS の entitlement と usage description が要る

- iOS の `App.entitlements` に `com.apple.developer.usernotifications.communication` が入る。
  実機へ入れるには、App ID に Communication Notifications の capability を付けてプロファイルを作り直す
- アプリの `[package.metadata.fandhe-app.ios.usage-descriptions]` に `NSFocusStatusUsageDescription` を書く
  （無いと `cargo fandhe gen`・`build` が止まる）
- `FocusModeStatusError` に `PermissionDenied`・`AwaitingPermission`、画面の `ReadFailure` に同名の変種、
  `FocusView` に `PermissionDenied` が増えた。網羅して `match` しているコードは腕（または `_`）を足す

### 指定した Wi-Fi への接続が iOS で使える（#1218）

#### 破壊的変更: `wifi-connect` を選ぶと iOS の entitlement が 2 つ増え、`WifiConnectError` に `Cancelled` が増える

- iOS の `App.entitlements` に `com.apple.developer.networking.HotspotConfiguration` と
  `com.apple.developer.networking.wifi-info` が入る。実機へ入れるには、App ID に
  Hotspot と Access Wi-Fi Information の capability を付けてプロファイルを作り直す
- 「接続した」は、OS が依頼を受け付け、読み直した今の SSID が一致したときだけ返す。
  見つからない・Wi-Fi オフ・読み直しの不一致は `Internal(CONNECT_FAILED)` にまとまる
- iOS の確認で利用者が取り消すと `fandhe_cap_wifi_connect::WifiConnectError::Cancelled` を返す。
  `WifiConnectError` を網羅して `match` しているコードは、この変種の腕（または `_`）を足す

### iCloud データベース同期を iOS で使える（#155）

#### 破壊的変更: `cloud-db-sync` を選ぶと iOS に iCloud の entitlement と `icloud-container-prefix` が要る

- iOS の `App.entitlements` に `com.apple.developer.icloud-services`（`CloudKit`）と
  `com.apple.developer.icloud-container-identifiers`（`iCloud.<icloud-container-prefix>.cloud-db`）が入る
- `[package.metadata.fandhe-app]` に `icloud-container-prefix` を書く。無ければ `cargo fandhe gen` が止まる
- App ID に iCloud（CloudKit）と同じコンテナを割り当て、プロファイルを作り直す。
  本番で使う前に CloudKit Console でレコード型 `FandheNote`（`text` は文字列）を本番環境へ配備する

#### 修正

- `CloudDbError`・`AccountIssue` が `Display` と `std::error::Error` を持つ（文言は固定）
- 空の入力で保存したとき、前の失敗の文言を消す

### iOS の拡張に App Intents のメタデータが入る（#2066）

#### 修正

- `cargo fandhe run|build --os ios`（`--device`・`submit` を含む）が、`frameworks` に `AppIntents` を持つ拡張へ
  `Metadata.appintents` を入れる。これまでは無く、拡張の `AppIntent`（コントロールの操作など）がシステムから届かなかった

### iCloud のキー値同期の機能 crate を足す（#154）

#### 追加

- feature `cloud-kv-sync`（`fandhe-cap-cloud-kv-sync`）。契約 `CloudKvSync` は 1 キーの文字列の書き込み・読み出しと、
  他の端末からの変更の通知（理由と変わったキー）を持つ。今はどの OS も `Unsupported` を返す

### 年齢区分の確認の機能 crate を足す（#1218）

#### 追加

- feature `age-range`（`fandhe-cap-age-range`）。契約 `AgeRange` は区切りの年齢 13・16・18 で OS に年齢区分の共有を 1 回求め、
  共有された区分（下限・上限）と申告の方法、共有されなかった理由を分けて返す。今はどの OS も `Unsupported` を返す

### 機能の宣言で iCloud コンテナを書ける（#155）

#### 破壊的変更: `entitlements` に iCloud コンテナ ID を直接書けない

- `entitlements` に `com.apple.developer.icloud-container-identifiers` を書くと `check`・`gen` がエラーにする。
  機能の宣言は `icloud-containers` に記号名を、アプリは `[package.metadata.fandhe-app]` の `icloud-container-prefix` に
  接頭辞（`iCloud.` を除いた形。`iCloud.` で始めるとエラー）を書く。アプリの `entitlements` の追記に書いていた場合も同じ

#### 追加

- 機能の宣言の `ios`・`macos` に `icloud-containers`（記号名）、アプリの `[package.metadata.fandhe-app]` に
  `icloud-container-prefix` を足した。`cargo fandhe gen` が `iCloud.<prefix>.<名>` を entitlements の
  `com.apple.developer.icloud-container-identifiers` と Info.plist の `FandheICloudContainers` に出す

### iCloud データベース同期の機能 crate を足す（#155）

#### 追加

- feature `cloud-db-sync`（`fandhe-cap-cloud-db-sync`）。契約 `CloudDb` は文字列 1 件の保存・取得と、
  iCloud アカウントが使えない理由・競合・期限切れの区別を持つ。今はどの OS も `Unsupported` を返す

### iOS 実機のビルドに拡張が入る（#2021）

#### 破壊的変更: 拡張を持つ機能を選んだアプリの `--device` に、拡張ごとのプロファイルが要る

- `cargo fandhe run|build --os ios --device`・`submit --os ios` が、選んだ機能の拡張（home-widget・share-receive・live-activity）を
  `PlugIns/` に入れ、拡張ごとのプロファイルで署名する。これまでは拡張を入れずに組んでいた
- 拡張ごとのプロファイルのパスを `FANDHE_IOS_PROVISIONING_PROFILE_<bundle-suffix>`（例 `FANDHE_IOS_PROVISIONING_PROFILE_TEXT`）で渡す。
  無ければ組み立て前に止まる。拡張の App ID と App Group の用意は getting-started.md 8.5 節
- 本体・拡張とも、宣言した App Group がプロファイルに無ければ組み立て前に止まる

### macOS のホームウィジェット・コントロールが `app-group-prefix` に従う（#2045）

#### 修正

- macOS の拡張 `FandheTextWidget` は、App Group ID を Info.plist の `FandheAppGroups.widget` から引く。
  macOS の拡張の Info.plist に `FandheAppGroupIdentifier` は出なくなった
- macOS の本体は、`.app` の Info.plist の `FandheAppGroupPrefix`（gen が `app-group-prefix` から出す）と Team ID で
  App Group ID を組む。これまでは `com.fandhe` 固定で、接頭辞を変えると拡張と食い違った
- 本体が `.app` でない起動（素の `cargo run`）では、macOS のホームウィジェットとコントロールは `Unsupported` になる。
  `cargo fandhe run --os macos` で `.app` として起動する
- `fandhe_platform_apple::app_group_id` は接頭辞を引数に取る
- quick-settings-tile を選んだアプリは、home-widget を選ばなくても macOS の本体に App Group `widget` が載る
  （`App.entitlements` と Info.plist の `FandheAppGroupPrefix`）。`app-group-prefix` が要る

### iOS のホームウィジェットが `app-group-prefix` に従う（#2037）

#### 修正

- iOS の本体と拡張 `FandheTextWidget` は、App Group ID を Info.plist の `FandheAppGroups.widget` から引く。
  `app-group-prefix` を `com.fandhe` 以外にすると、entitlements と食い違ってウィジェットに書けなかった。
  iOS の Info.plist に `FandheAppGroupIdentifier` は出なくなった

### 共有の受け取りが iOS で使える（#1211）

#### 破壊的変更: `ShareReceiveError` に `Unavailable` が増えた

- iOS で共有コンテナを読めないときに `fandhe_cap_share_receive::ShareReceiveError::Unavailable` を返す。
  `ShareReceiveError` を網羅して `match` しているコードは、この変種の腕（または `_`）を足す

### iOS のアプリを TestFlight へ、Android のアプリを Play の内部テストへ送れる（#1213）

#### 追加

- `cargo fandhe submit --os ios` が、App Store 用に署名した `.ipa` を作り、`xcrun altool --upload-package` で TestFlight へ送る。
  署名は `run --device` と同じ 2 つの変数に Distribution の値を、API キーは `FANDHE_IOS_ASC_KEY_ID`・`FANDHE_IOS_ASC_ISSUER_ID`・
  `FANDHE_IOS_ASC_KEY_FILE` で渡す。欠ければビルドの前に止まる。`--dry-run` は検査と手順の表示だけ（getting-started.md 9.3 節）
- `cargo fandhe submit --os android` が、release の `.aab` を作り、Gradle Play Publisher で Play の内部テストへ送る。
  署名は `build --release` と同じ 3 つの変数、Play の鍵は `FANDHE_ANDROID_PLAY_CREDENTIALS`（サービスアカウントの JSON のパス）で渡す。
  最初の 1 本は Play Console で手で上げる（getting-started.md 9.4 節）

### iOS の `verify-scope` が QuartzCore を漏れと誤判定しない（#2016）

#### 修正

- `cargo fandhe verify-scope --os ios|macos` は QuartzCore を基盤の framework として扱い、禁止の対象にしない。
  wgpu の Metal 描画がどのアプリにも QuartzCore をリンクするため、picture-in-picture・video-capture を
  選ばないアプリでも漏れと判定されていた

### Android の debug ビルドで入力欄に触れても落ちない（#1999）

#### 修正

- `cargo fandhe run|build --os android` が生成する MainActivity は、`onCreate` で入力欄の状態を空で 1 回流す。
  android-activity 0.6.1 は IME の状態が届く前の文字列を NULL のまま読み、debug では入力欄に触れた最初の
  フレームでアプリが abort していた（release も同じ読み出しで、未定義動作が隠れていただけ）。
  MainActivity を自分で書くアプリは、`super.onCreate` の直後に同じ 1 行
  `stateChanged(new com.google.androidgamesdk.gametextinput.State("", 0, 0, -1, -1), false);` を足す

### Android の release で入力欄の文字列を logcat に出さない（#2003）

#### 修正

- `cargo fandhe run|build --os android --release` の殻が、release で R8 を通して `Log.d`・`Log.v` の呼び出しを消す
  （殻に `app/proguard-rules.pro` を足した）。GameTextInput（games-activity）が、打った文字列や自動入力された
  ワンタイムコードを Debug のログで出していた。クラスの削除・名前の変更はしない。release のビルドは R8 の分だけ長くなる。
  殻の `app/build.gradle.kts`・`app/proguard-rules.pro` を重ね置きしているアプリは、同じ設定を自分の殻へ足す

### Android でワンタイムコードの自動入力の候補を選ぶと空の欄に入る（#1734）

#### 追加

- `autofill-otp` の `autofill_otp_effect` が、Android で OS の自動入力にワンタイムコードの欄を伝え、候補を選ぶと
  その値を空の欄にだけ入れる（API 26 以上）。入力済みの欄・フォーカスの移った欄には入れない。
  `platform_autofill_otp()` はこれまでの `Unsupported` に代わり、受け皿があれば `Ok(())` を返す。
  候補が出るかは OS と自動入力サービス次第で、アプリからは分からない

### iOS の音声の再生で、音声セッションの有効化の間に画面が止まらないようにする（#1962）

#### 修正

- `media-playback` の iOS の再生で、音声セッションの有効化（`setActive:YES`）を内部のロックの外で行う。
  有効化が遅いとき（初回・コントロールセンター表示中）に、状態の読み取りを待つ画面の描画が止まっていた。
  有効化の間に読み込み直しや解放があった再生は、世代の不一致として失敗する。有効化の間に同じ再生へ
  一時停止・停止・中断（背景遷移・割り込み）が来たら、再生を始めずにそれらの結果を残す

### 破壊的変更: `cargo_fandhe::Merged` に `windows_capabilities` を足す（#1967）

#### 破壊的変更

- 公開型 `cargo_fandhe::Merged`（`merge` の戻り値）に欄 `windows_capabilities`（`windows.capabilities` の和集合）を足した。
  `Merged` を構造体リテラルで全欄を書いて作るコードと、`..` の無いパターンで分解するコードはビルドが通らなくなる。
  `cargo fandhe gen`・`build --os windows` が作る `AppxManifest.xml` の中身は変わらない

#### 移行手順

1. `Merged { .. }` を全欄で書いていたら、`windows_capabilities` を足すか `..Default::default()` を付ける
2. `let Merged { .. } = m;` で全欄を分解していたら、`windows_capabilities` を足すか `..` を付ける

### 起動中の iOS シミュレータが複数でも `run` で 1 台を選べるようにする（#1974）

#### 追加

- `cargo fandhe run --os ios` は、環境変数 `FANDHE_IOS_SIMULATOR`（端末名か UDID）があれば、起動中のシミュレータから
  それに当たる 1 台へ入れて起動する。当たらない・端末名が複数に当たるときは直し方を出して止まる。未設定なら今までどおり

### Windows のパッケージ版の manifest にカメラ・マイク・位置情報の宣言を出す（#1208）

#### 修正

- `cargo fandhe gen`・`cargo fandhe build --os windows` が作る `AppxManifest.xml` に、Windows で到達した機能の
  `<DeviceCapability>`（`webcam`・`microphone`・`location`）を出す。これまでは `runFullTrust` だけだった
- 機能の宣言に `windows.capabilities` を足した。書ける名前は `location`・`microphone`・`webcam` だけ

### Windows で「最近使った項目」への登録が常に「載っていません」になるのを直す（#968）

#### 修正

- `recent-documents` の Windows の読み戻しを、アプリの Jump List の「最近」から、Recent フォルダにある
  `<ファイル名>.lnk` のリンク先へ替えた。Jump List にはアプリが「開くアプリ」として関連付けたファイル型しか載らず、
  登録できていても `NotListed` を返していた

### 破壊的変更: Windows の位置情報で許可を聞く（#1208）

#### 破壊的変更

- `fandhe-cap-location` の公開型 `CommandLocation`（PowerShell の子プロセスで測位する書き手）を消した。
  Windows の測位はプロセス内の `Geolocator` で行う

#### 移行手順

1. `CommandLocation::start` を使っていたら、`platform_location()` か `begin_location()` に置き換える

#### 修正

- Windows で位置情報の許可を聞かずに拒否になることがあったのを直した。許可の要求を、測位を始める呼び出し元で始める。
  同意の画面は、アプリが前面にあり UI スレッドから `platform_location()`・`begin_location()` を呼んだときに出る

### Windows で通知とアラームが「notification setting」の内部エラーで出ないのを直す（#1959）

#### 修正

- パッケージ ID の無い実行ファイルで、`notification` が 1 度も通知を出せず `Internal("notification setting")` で
  止まっていたのを直した。まだ 1 度も送っていないために OS の通知設定が読めない
  （`ERROR_NOT_FOUND`）ときだけ止めずに送る。読めたときは無効・拒否を返し、他の読み取りエラーは今までどおり止める。
  `alarm` の予約も同じ
- MSIX などパッケージ ID のある実行形態では、通知とアラームをパッケージの AUMID（アプリの名前）で送る。
  スタートメニューのショートカットは作らない
- `fandhe-cap-notification` に Windows 限定の `app_notifier`・`check_setting` を足した

### iOS で一時停止の後の 1 回目の再生で音が出ないのを直す（#1954）

#### 修正

- iOS の `media-playback` で、一時停止の後にコントロールセンターから再生すると、時間だけ進み音が出ないことがあった。
  再生の直前に音声セッションを有効にする。有効にできなければ、再生中と扱わず再生の失敗を返す

### `TokenResolver::with_themes` で Light と Dark の取り違えを debug ビルドで検出する（#1925）

#### 変更

- `TokenResolver::with_themes` に渡す `light`・`dark` の `Theme::variant()` が、それぞれ `Light`・`Dark` でなければ
  debug ビルドで panic する。これまでは黙って逆のテーマで解決していた。release ビルドの挙動は変わらない

### Windows で removable-storage だけを依存したときのビルドを直す（#1923）

#### 修正

- `removable-storage` を Windows 向けにビルドすると、`windows` crate の feature が足りず `RegisterClassW`・`WNDCLASSW`
  の未解決（E0432）で失敗していたのを直した。同じ feature を有効にする他の機能 crate と一緒に使う場合は、これまでも通っていた

### Windows で端末の傾きを読む（#1675）

#### 追加

- `tilt-motion` の `platform_tilt_motion()` が、Windows で内蔵の加速度センサの傾きを返す。センサの無い端末では
  これまでどおり `Unsupported` を返す

### Windows・macOS でカメラ撮影ができる（#1674）

#### 追加

- `camera-capture` の `platform_camera_capture()` が、Windows・macOS で既定のカメラから 1 枚撮って返す。カメラの無い端末では
  これまでどおり `Unsupported` を返す
- macOS では `NSCameraUsageDescription` の文言が要る（`usage-descriptions`。無いまま撮ると OS がアプリを終了させる）

### 範囲外のポートの URL を送る前に断る（#1793）

#### 修正

- `http-get`（Web を除く）・`background-download`・`background-upload` で、ポートが範囲外・数字でない・空の URL
  （`https://example.com:99999/` など）を失敗にする。`http-get` は、指定と違う既定のポートへつながっていた

### HTTP の取得と送信の境界とエラー文を直す（#1752・#1745・#1747）

#### 修正

- `http-get` で、本文がちょうど上限（8 MiB）の応答が失敗するのを直した
- `http-request` で、範囲外や数字でないポートの URL を、どの OS でも送る前に `InvalidRequest` で断る

#### セキュリティ

- `http-get` のエラー文に、HTTP クライアントの文言（URL のクエリを含みうる）を載せない。短い固定の理由だけを持つ。
  `HttpGetError` の形は変わらない

### 破壊的変更: 「再生中の曲」の `publish` が番号を返し、番号で取り下げられるようにする（#1741）

#### 破壊的変更

- `NowPlaying::publish` に、OS から来た操作の受け口（`&SharedOsCommand`）を渡す引数を足し、戻り値を `Result<u64, _>`
  （表示の番号）にした
- `NowPlaying` に `clear_if(&self, number: u64)` を足した。既定の実装は無く、自前の実装はコンパイルが壊れる
- 共有の受け口を返す `commands()` を消した
- Web の `clear` は、公開の入口から呼んだときも、画面（DOM 出力）が出した表示まで消す。ほかの OS と同じになった

#### 移行手順

1. `commands()` の代わりに `SharedOsCommand::new()` を 1 つ作って持ち、`publish(info)` を `publish(info, &受け口)` に替える。
   操作はその受け口の `take()` で取り出す
2. 受け口の `arm()`・`disarm()` の呼び出しを消す。開け閉めは `publish`・`clear_if`・`clear` が行う
3. 自分が出した表示だけを消すコードは、`publish` が返した番号を覚えて（更新のたびに変わる）、`clear()` を `clear_if(番号)` に替える
4. `NowPlaying` を自分で実装しているコードは、`publish` で増え続ける番号を返し、`clear_if` ではその番号が動いているときだけ取り下げる。
   渡された受け口は、成功したら `arm()` で開け、番号が終わったら `disarm()` で閉じる。OS が表示を失ったら `mark_lost(番号)` を呼ぶ

#### 追加

- `SharedOsCommand::lost()` で、OS が表示を失った番号を調べられる

#### 修正

- 音声の再生の画面を離れても、画面が出した「再生中」の表示が残るのを直した。開き直した画面で表示が出ないのも直した
- 画面で停止すると、アプリが `platform_now_playing_controls()` で出した表示まで消えるのを直した

### Windows のパッケージの画像を差し替える（#1208）

#### 追加

- アプリの `eject/windows/Assets/` に `StoreLogo.png`・`Square150x150Logo.png`・`Square44x44Logo.png` を置くと、
  Windows の `cargo fandhe build` が仮の画像の代わりにパッケージへ入れる。置かなければ変わらない。
  大きさは [docs/architecture/run-build-cli.md](docs/architecture/run-build-cli.md) の「Windows のパッケージ」

### Windows のパッケージ（MSIX）を `cargo fandhe build` で作る（#1208）

#### 追加

- `[package.metadata.fandhe-app.windows]` を書いたアプリだけ、Windows の `cargo fandhe build` が未署名の `.msix` を作る。
  Windows SDK の `makeappx` が要る。署名は利用者が自分の証明書で行う。書かないアプリの `build` と、`run` は変わらない。
  詳しくは [docs/architecture/run-build-cli.md](docs/architecture/run-build-cli.md)

### Windows のパッケージ ID に使う AppxManifest を生成する（#1208）

#### 追加

- `[package.metadata.fandhe-app.windows]` を書いたアプリだけ、`cargo fandhe gen` が `gen/windows/AppxManifest.xml` を出す。
  書かないアプリの出力は変わらない。
  書き方は [docs/architecture/capability-declaration.md](docs/architecture/capability-declaration.md) の 7 節

### Windows で、パッケージ ID があれば自アプリの設定画面を開く（#1208）

#### 変更

- `open-system-settings` の `SettingsPage::AppSettings` は、Windows でパッケージ ID のあるアプリなら OS の設定画面を開く。
  パッケージ ID の無いアプリ（既定の素の exe）は、これまでどおり `PageUnavailable` を返す

### JDK が無いとき、Android のビルドを始める前に止める（#1779）

#### 修正

- macOS で JDK が無くても `cargo fandhe run`・`build --os android` が前提の検査を通り、Rust のビルドの後に止まるのを直した。
  `JAVA_HOME` だけに JDK がある環境では止めなくなった

### 破壊的変更: BLE の周辺機器役の `start` が開始の番号を返し、番号で止められるようにする（#1741）

#### 破壊的変更

- `BlePeripheral::start` の引数から `session` を外し、戻り値を `Result<StartOutcome, _>` から `Result<u64, _>`
  （開始の番号）にした。`StartOutcome` は無くなった
- `BlePeripheral` に `stop_if(&self, number: u64)` を足した。既定の実装は無く、自前の実装はコンパイルが壊れる
- `StopOutcome` に `Requested`（通知の中から呼ばれたので、停止を待たずに依頼だけした）を足した
- `fandhe-core` の `PeripheralPhase` に `StopFailed` を足した

#### 移行手順

1. `start(session, on_event)` を `start(on_event)` に替え、自分が始めた公開だけを止めるコードは、返った番号を覚えて
   `stop()` を `stop_if(番号)` に替える
2. `BlePeripheral` を自分で実装しているコードは、`start` で増え続ける番号を返し、`stop_if` ではその番号が動いているときだけ止める
3. `StopOutcome`・`PeripheralPhase` を `match` しているコードは、増えた値を扱う。`Requested` では、まだ解放を確かめていない

#### 修正

- BLE の周辺機器役の画面を離れても、画面が始めた公開が動き続けるのを直した
- 画面で停止すると、アプリが `platform_ble_peripheral()` で始めた公開まで止まるのを直した
- 停止に失敗すると、画面から停止をやり直せないのを直した
- `OnEvent` の中から `BlePeripheral::stop` を呼ぶと固まるのを直した

### 破壊的変更: MIDI の `start` が開始の番号を返し、番号で止められるようにする（#1750）

#### 破壊的変更

- `MidiInput::start` の戻り値が `Result<(), MidiError>` から `Result<u64, MidiError>`（開始の番号）になった
- `MidiInput` に `stop_if(&self, number: u64)` を足した。既定の実装は無く、自前の実装はコンパイルが壊れる
- macOS・iOS の `start` は、開始の確定を待たずに戻る。結果は後から `MidiSink` に届く `Started` か `Failed` で分かる
  （Android・Windows・Web と同じ）

#### 移行手順

1. 自分が始めた購読だけを止めるコードは、`start` が返した番号を覚え、`stop()` を `stop_if(番号)` に替える
2. `MidiInput` を自分で実装しているコードは、`start` で増え続ける番号を返し、`stop_if` ではその番号が動いているときだけ止める
3. macOS・iOS で `start` の `Err` だけを見ているコードは、`MidiEvent::Failed` も扱う

#### 修正

- MIDI の画面で停止するか開始が期限切れになると、アプリが `platform_midi()` で始めた購読まで止まるのを直した
- MIDI の画面を離れても、画面が始めた購読が動き続けるのを直した
- MIDI の画面を開き直すと、最初の「受信開始」が効かないことがあるのを直した
- macOS・iOS で、`MidiSink` の中から `MidiInput::stop` を呼ぶと固まるのを直した

### 破壊的変更: MIDI の通知を Android・Windows でもロックの外で呼ぶ（#1750）

#### 破壊的変更

- Android・Windows でも、`MidiInput::stop` と行き違いの通知が、`stop` の後に `MidiSink` へ届くことがある。
  `MidiSink` が複数のスレッドから同時に呼ばれることもある（macOS・iOS と同じ）

#### 移行手順

1. `MidiInput` を直接使うコードは、止めた後に届いた通知を `MidiSink` の側で捨てる（`midi_show_effect` は捨てている）

#### 修正

- Android・Windows で、`MidiSink` の中から `MidiInput` の `start` / `stop` を呼ぶと固まるのを直した

### Rust の最低版を 1.88 に決める（#1225）

#### 追加

- 全 crate に `rust-version = "1.88"` を書いた。これより古い Rust では cargo がビルドを止める

### 描画されない `Screen::text_input` を非推奨にする（Issue #260）

egui・web-dom のどちらにも描画の分岐が無く、置いても入力欄が出なかった。描画を足すと `TextFieldWidget` と二重の実装になるため、
描画される `.text_field()` に寄せる。

#### 非推奨

- `Screen::text_input` に `#[deprecated]` を付けた。シグネチャと挙動（`Node::Widget(TextInput)` を足すだけで描かれない）は変えない。
  移行は `.text_input(id, label, get, set)` を `.text_field(label, get, set)` に替える（`get` / `set` はそのまま渡せる。`id` は要らない）。
  次の版で消す（#1681）
- `TextInput` 型は残す（`WidgetCatalog` の `text_field` プレビューと `WidgetHarness` の検証用）。`.with_node()` で置いても描かれない

### macOS・iOS の MIDI で、`stop` を挟まない `start` の後もノートを届ける（#1750）

#### 修正

- `MidiInput::start` を続けて呼ぶと、つながっている機器のノートが新しい `MidiSink` に届かなくなるのを直した

### 破壊的変更: tilt-motion に「まだ値が無い」を表す失敗を足す（#1522）

#### 破壊的変更

- `fandhe_cap_tilt_motion::TiltMotionError` に `NoReading` を足した。網羅 `match` はコンパイルが壊れる
- Android・iOS・Web の `tilt` は、最初の値が届くまで `Err(TiltMotionError::NoReading)` を返す

#### 移行手順

1. `match` に `TiltMotionError::NoReading` の腕を足す（値が届くまで待つ扱いにする）

### 破壊的変更: local-storage-kv の入口の戻り値を全 OS で揃える（#1504）

#### 破壊的変更

- `platform_local_storage_kv()` の戻り値を `Result<FsStorage, _>` から `Result<Box<dyn Storage>, LocalStorageKvError>` に変えた。
  Web では `localStorage` に保存する

#### 移行手順

1. 受け取る型を `Box<dyn Storage>` に変える。`read`・`write` の呼び方は同じ
2. `FsStorage` 固有のメソッドを使うコードは、`fandhe_device::storage::FsStorage` を直接使う（Web では使えない）

### 破壊的変更: 終了処理と Android の再生成時の破棄を、機能 crate が初めて使われたときに自分で登録する登録表を足す（Issue #1453）

直接依存で選んだ標準機能と第三者の機能には、終了処理と再生成時の破棄が走らなかった（入口が feature つきで呼んでいたため）。

#### 破壊的変更

- `fandhe_render_egui::app::set_teardown_hooks` を撤去。終了処理・画面の破棄の処理は `fandhe_runtime::teardown::register` で
  機能ごとに登録する（プロセスで何件でも登録できる。同じ id は 1 件にまとめる）
- `fandhe::__private::register_teardown_hooks` を撤去（入口と描画層が登録表を回すため、呼ぶ必要が無くなった）

#### 追加

- `fandhe_runtime::teardown`: `Teardown::new(id)` に `on_exit`・`on_screen_drop`・`on_android_recreate`・`stage` を足して
  `register` する。
  `Stage::Shared`（共有の OS 資源）は `Stage::Feature` の後に止める（audio-session。登録順に依らず media-playback の後）。
  表は描画層（`run_exit`・`run_screen_drop`）と `fandhe` の Android の入口（`run_android_recreate`）が回す。`run_*` は描画層・入口専用、
  `registered(id)` はテスト用で、どちらも `#[doc(hidden)]`。`Stage` は `#[non_exhaustive]`。
  同じ id で段階か処理が違う登録は捨て、id ごとに 1 回だけ標準エラーへ警告する（id は自 crate の宣言の id に限る）。
  守らない範囲（実行の後の登録・同じ段階の中の順・並行の実行での重複）はモジュール doc に書いた
- 標準機能の crate（終了処理・再生成時の破棄を持つ 58 機能）は、公開の入口・effect・公開型のメソッド（`NativeBluetoothLe::scan`・
  `NativeNotifier::notify` など trait の実装を含む）の先頭で自分を登録する。
  feature で選んでも直接依存で選んでも同じに片付けが走る

#### 変更

- Android の新しいプロセスでは、使われていない機能の `reset_*` を呼ばなくなった。前のプロセスが残した固定 id の通知は、
  プロセスで最初の Activity の生成で Java の `attach` が 1 回だけ閉じる（live-activity の `LiveActivityHelper.attach`、
  now-playing-controls の `NowPlayingHelper.attach`）
- Web でも、画面（`ProxyApp`）の破棄で `run_screen_drop` が走る（旧版は入口が終了フックを登録しない Web では何も呼ばなかった）
- 起動前の登録（`register`・Windows の起動時の処理）は従来どおり入口が feature の分だけ呼ぶ

### 破壊的変更: 一覧の行ごとに別の画像を出せるようにし、一定時間後に状態を変える書き方を足す（Issue #1291）

画素の保管所（`fandhe_runtime::image_store`）が 1 枠だったため、一覧の行ごとに別の画像を出せなかった。
また effect は毎フレーム呼ばれる状態なしの関数で、時間で戻る表示はスレッドと sleep を利用者が毎回書く必要があった。

#### 破壊的変更

- `fandhe_runtime::image_store::put` は、同じ識別子だけを置き換え、別の識別子の画像を残す（旧版は 1 枠で、後から置いた画像が先の画像を消していた）。
  `clear()` は従来どおり全部を捨てる。写真選択・書類スキャン・スキャナーが世代付きの識別子で前の画像を解放していたのは
  `remove_prefix`（`fandhe.photo:`・`fandhe.scan:`・`fandhe.scanner:`）へ変えた
- 機能 crate のドライバが `image_store` に置く識別子を `photo:<世代>`・`scan:<世代>`・`scanner:<世代>` から
  `fandhe.photo:<世代>`・`fandhe.scan:<世代>`・`fandhe.scanner:<世代>` へ変更（`fandhe.` で始まる識別子とタイマーのキーはフレームワークの予約。
  利用者の識別子との衝突を避ける）。状態が持つ識別子はドライバが作る値なので、利用者側の変更は不要
- `image_store::set_on_clear(fn())` を `set_on_remove(fn(&str))` へ変更（捨てた識別子ごとに呼ぶ。レンダラが GPU テクスチャを同時に捨てる用）

#### 追加

- `image_store::begin_frame()`（`ProxyApp` が完了・予約の適用の後、描画の直前に呼ぶ）: このフレームですでに描かれた画像は、フレーム末尾の effect などの
  `put` で追い出さない（追い出す順は、描かれていない画像、足りなければ前のフレームだけで描かれた画像。新しく置いた画像は後者に入れ、
  ページ送りで置いたばかりの画像どうしが追い出し合わない）。守らない範囲: `begin_frame` の後、行がまだ描かれていない間に届く
  復号スレッドの `put` では、見えている行が一時的に alt になりうる。今のフレームで描かれた
  画像だけで予算いっぱいのときは、何も追い出さずに今置く画像のほうを捨てる。呼ばなければ純粋な LRU
- `image_store::put` が `PutResult`（`Stored` / `RejectedOverBudget`。`#[must_use]`）を返す。`RejectedOverBudget` は画像が保管所に入って
  いない（`contains` が偽）ことを表すので、effect は失敗として扱い読み直さない（`image_store` の doc の例）。写真選択・書類スキャン・
  スキャナーのドライバは、置けなかったとき成功にせず失敗として確定する
- `image_store`: 識別子ごとに複数枚を保持。`remove`・`remove_prefix`・`contains`（順位を上げない確認）・`BUDGET_BYTES`（合計 64 MiB。
  超えたら最後に描かれたのが古い画像から捨てる。`begin_frame` が呼ばれていなければ今置いた 1 枚は残すため、実際の上限は 64 MiB + 直前の 1 枚。
  呼ばれていれば、今置く画像が置けないことがあり（`put` の直後でも `contains` が偽）、上限は描かれた画像の合計と予算の大きいほう）。`.list()` は全行を描くので、
  全行の合計を収めるか `.virtual_list()` を使う
- `CompletionSender::after(key, delay, impl FnOnce(&mut S) + Send + 'static) -> Result<Armed, TimerRefused>`・`cancel_timer(key)`。
  `Ok(Armed::New)` は積んだ、`Ok(Armed::AlreadyPending)` は同じキーが残っていた（正常）、`Err(Full | TooFar | Closed)` は積まれていない
  （同時の予約が 1024 件に達した・期限が時計の範囲を超えた・アプリが破棄済み）。戻り値は `#[must_use]` で、`Err` を捨てると警告になる。
  同じキーの予約が残る間の呼び出しは何もしないため、effect で毎フレーム「状態がこうなら予約する」と書ける。
  期限は単調時計（`web-time`）で測り、`ProxyApp` がフレーム先頭で適用する。表の持ち主は `ProxyApp` だけで、sender は弱く参照する
  （予約のクロージャが sender の複製を抱えても循環しない。アプリの破棄で予約・捕まえた資源が解放される）
- `CompletionSender::with_timers(&Arc<Timers>)`、`fandhe_runtime::timer::{Timers, drain_timers}`: 予約表を描画ループの持ち主と共有して流すための口
  （`ProxyApp` は配線済みで、利用者は通常使わない）
- web-dom は `image_store` に画素がある `ImageWidget` を `img`（PNG の data URL）で出す。`(識別子, 通し番号)` で URL を覚え
  （合計バイト数に上限。足すたびに保管所に無い識別子を捨て、超えたら古いものから 1 件ずつ捨てる）、
  画素数が 512 x 512 を超える画像は data URL にせず alt の `div` にする
- gallery の `row-images` 画面
- 画像形式の対応範囲と形式を足す手順（`docs/ai/SCHEMA.md` パターン 7-4）、時間で状態を変える書き方（同 9-2）
- `fandhe_runtime::request_slot::PublicEntry`（begin / poll / discard / abort / wait）と `RequestSlot::is_current` / `is_pending`:
  画面の外の同期入口が OS の完了まで待ち続け、コールバックが失われると呼び出し側のスレッドが止まる問題（Issue #1304）への共通部品。
  `RequestSlot` と `SlotOwner` の上に、公開入口が追う自分の分の印と poll・discard の直列化だけを足した
- 機能 crate `fandhe-cap-calendar` に `begin_add_event` / `poll_add_event` / `discard_add_event`（macOS・iOS・Android。ほかは `Unsupported`）、
  `fandhe-cap-live-activity` に `begin_live_activity` / `poll_live_activity` / `discard_live_activity`。同期の
  `platform_calendar().add_event` と `run_live_activity` は残し、同じ経路の上で OS の完了まで待つ。待ちを打ち切りたいときは begin と poll と discard を使う。
  discard した要求は OS 側で後から完了しうる（未確定）。後から届いた結果は id で照合して捨て、OS が進行中の間は次の開始を busy にする
- 画面（calendar・live-activity）が Android の再生成の `reset` で要求を失ったとき、「処理中」のまま止まらず失敗で終える
- `PublicEntry::reset`: Android の再生成の `reset` で、公開側の届いた未取得の結果を残す（Issue #1450）。
  旧版は `RequestSlot::reset` が丸ごと捨て、OS で済んだ保存・開始が「失われた要求」の失敗になっていた（calendar・live-activity）
- 機能 crate `fandhe-cap-app-badge` に `begin_app_badge` / `poll_app_badge` / `discard_app_badge`
  （iOS・Android。ほかは `Unsupported`、Issue #1450）。同期の `platform_app_badge().set` は同じ経路の上で OS の完了まで待つ。
  画面の開始は、公開側の届いた未取得の結果を置き換えない
- 機能 crate `fandhe-cap-passkey-signin` に `begin_passkey_signin` / `poll_passkey_signin` / `discard_passkey_signin`
  （Android。ほかは `Unsupported`、Issue #1450）。同期の `platform_passkey_signin().run` は同じ経路の上で OS の完了まで待つ
- 機能 crate `fandhe-cap-notification` に `begin_notification` / `poll_notification` / `discard_notification`
  （iOS・Android。ほかは `Unsupported`、Issue #1450）。同期の `NativeNotifier::notify` は同じ経路の上で OS の完了まで待つ

#### 挙動の変更（Issue #1450）

- notification（iOS・Android）: 後から来た要求（画面・同期の `NativeNotifier::notify` とも）は先行を置き換えず、
  `Internal("notification busy")` で断る。旧版は先行の待ちを `Cancelled` で戻していた（先行の通知は後から出うる）。
  画面が Android の再生成の `reset` で要求を失ったときは、`Cancelled` ではなく失敗で終える

#### 移行手順

1. 1 枚だけ置いて「前の画像は置き換えで消える」ことに頼っていた effect は、不要になった画像を `remove` / `remove_prefix` で捨てる
   （捨てなくても合計 64 MiB を超えれば古い順に捨てられる）
2. `set_on_clear` を使っていたレンダラ実装は `set_on_remove` へ（引数が識別子になる）
3. `CompletionSender::new` は従来のまま使えるが、`with_timers` で表につないでいない sender の `after` は `Err(Closed)` で断る。
   予約を流すのは `with_timers(&Arc<Timers>)` で渡した表を `drain_timers` するループの持ち主だけ（`ProxyApp` は配線済み）
4. `image_store::put` の戻り値（`PutResult`、`#[must_use]`）を扱う。`let _ =` で捨てると、置けなかった識別子を毎フレーム復号し直す
   ことになりうる（`image_store` の doc の例のように、置けなかったら失敗として読み直さない）

### 破壊的変更: `.icon()` / `.icon_bound()` を描かれるようにし、名前を列挙型 `IconName` へ変える（Issue #1437）

名前の語彙が決まっておらず、図柄を引く仕組みも無かったため egui で何も描かれなかった。閉じた語彙にして、
未知の名前を型で作れなくした。図柄は egui の既定フォントの Unicode 記号に写す（新しい依存・資産なし）。

#### 破壊的変更

- `Screen::icon` の `name` を `impl Into<String>` から `IconName` へ、`Screen::icon_bound` の `get` を `ReadFn<S, String>` から
  `ReadFn<S, IconName>` へ変更
- `Icon::fixed` / `Icon::bound` / `IconSource` も同様。`Icon::name_text() -> &str` を `Icon::name() -> Option<IconName>` へ置換
  （`bound` の初回 sync 前は `None`）

#### 追加

- `IconName`（`fandhe_core::IconName`。`ALL`・`glyph()`。`#[non_exhaustive]`）
- `Icon` が `Widget::accessibility_label`（ラベル。空なら `None`）と `Widget::as_any` を実装
- `fandhe-render-egui` が `Icon` を記号で描く。記号専用の font family `fandhe-icon`（emoji-icon-font・Noto Emoji。CJK を入れない。
  `font::apply_fonts` が CJK の有無にかかわらず登録（Web でフォント取得に失敗しても登録）し、未登録の context では `Proportional`）で描くので、CJK が一部の字を取らない
- web-dom は `span.fandhe-icon`（本文は記号 + U+FE0E、`font-variant-emoji:text`。ラベルあり: `role="img"` + `aria-label`、空: `aria-hidden="true"`）。
  Emoji_Presentation=Yes の字はブラウザによりカラーのまま残りうる
- gallery の `icons` 画面

#### 挙動の変更

- egui: ラベルが空の `Icon` は AX ノードを作らない（装飾用）。それ以外は role Image・名前はラベル
- swiftui-bridge: 変化なし（`Node::Widget` は従来どおり共通の変換）
- `IconWidget` / `IconWidgetSource` は文字列のままで、`.with_node()` で置いても描かれない（`Icon` を使う）

#### 移行手順

1. `.icon(id, "settings", label)` を `.icon(id, IconName::Settings, label)` へ。
   名前の対応は `IconName` の各変種（`Settings`・`Search`・`Home` 等）。
   語彙に無い名前を使っていた場合は、近い変種へ置き換えるか issue で語彙の追加を依頼する
2. `.icon_bound(id, get, label)` の `get` を `fn(&S) -> IconName` に変える（状態に名前の文字列を持っていたなら `IconName` を持つ）
3. `icon.name_text()` を `icon.name()` へ（`Option<IconName>`。文字は `name.glyph()`）
4. 装飾用のアイコン（読み上げ不要）は第 3 引数を `""` にする

### 破壊的変更: 描かれないビルダーを削除し、`.dialog()` と `.image()` を描かれる型へ変える（Issue #1427）

どれも egui で何も描かれず、同じ役割の描かれる書き方が既にあった。「置いても何も出ない」書き方を残さず、
役割ごとに書き方を 1 つへ寄せる。

#### 破壊的変更

- `Screen::label` / `Screen::list_view` / `Screen::scroll_view` を削除
- `Screen::dialog` の引数を `(id, title, body, open)` から `DialogWidget<S>` 1 つへ変更（描かれない `Dialog<S>` ではなく
  描かれる `DialogWidget<S>` を置く。`Screen::stack` と同じ形）
- `Screen::image` / `Screen::image_bound` が作る型を `Image<S>` から `ImageWidget<S>` へ変更（呼び出しの書き方は同じ。
  `Node::Widget` の中身を `Image<S>` へ downcast していた場合は `ImageWidget<S>` へ）。`Image<S>` の型自体は残る

#### 追加

- `Label<S>` が `Widget::as_any` を実装。`fandhe-render-egui` が `Label` を文字として描く。
  `Stack` / `Grid` / `Card` / `Tooltip` の子が `Label` のときも描かれる（#1430 の「子 `Label` は描かれない」を解消）
- `ImageWidget<S>` が `Widget::accessibility_label`（alt）を実装
- `.image()` は、識別子と一致する画素が `fandhe_runtime::image_store::put` で置かれていないとき（ソースが空でない場合）、
  alt を文字で描く（AX ノードは作らず、読み上げは合成の Image ノード 1 つだけ）。識別子はパスや URL を
  読み込むものではなく、置けるのは同時に 1 枚
- `screens::containers`（gallery の `containers`）に子 `Label`（固定・状態束縛）を足した

#### 挙動の変更

- egui: 子 `Label` を描く。`Label` の AX は、合成ノードから egui の label ノードに変わった
  （macOS・Android・Windows。ノードは 1 つのまま）。`ImageWidget` の AX は alt をラベルとして持つ。
  ただしソースが空のとき（写真選択・書類スキャン・scanner_devices_import の選ぶ前の表示など、直接置いた
  `ImageWidget` も含む）は従来どおり名前を出さない。直接置いた `ImageWidget` も、ソースが空でなく画素が無いときは
  alt が名前になる（以前は名前なし）
- egui: `LabelWidget`・`Image`・`ListView`・`ScrollView`・`Dialog` の型を `.with_node()` で直接置いても描かれない
  （ビルダーを無くしたので、通常の画面の組み方では置かない）
- web-dom: `.image()` / `.image_bound()` のソースが `blob:` のとき `img` になる（それ以前は `Image<S>` だったため
  常に空プレースホルダ）。それ以外は、ソースが空でなければ `role="img"` + alt の `aria-label` の `div`、
  空なら属性なしの空 `div`（直接置いた `ImageWidget` も同じ。以前は `blob:` 以外は属性なしの `div`）。`Label` は web-dom で出ない
  （従来どおり。固定文字の `Label` は `aria-label` だけが出る。コンテナの子も同じ）
- swiftui-bridge: 変化なし（`Node::Widget` は従来どおり型を問わず共通の変換）

#### 移行手順

1. `.label(id, get)` を `.dynamic_text(get)` へ（コンテナの子にするなら `Label::bound(id, get)` / `Label::fixed(id, text)`）
2. `.list_view(id, len, item)` を `.list()`（`expand` が `Node::Text` 等を返す）、大量なら `.virtual_list()` へ
3. `.scroll_view(id, content)` を削除し、`content` を直接置く（`render_screen` のルートが縦スクロールする）
4. `.dialog(id, title, body, open)` を `.dialog(DialogWidget::new_dynamic(..).with_content(..))` へ
   （`.dialog(..)` の引数が `DialogWidget` に変わった。`screens::confirm_dialog` が参照実装）
5. `.image(id, "assets/x.png", alt)` でパスの画像が出ると期待していた場合は、`fandhe_runtime::image_store::put` で
   同じ識別子の画素を置くか、画素を持っているなら `.rgba_image()` を使う

### `Stack`・`Grid`・`Card`・`Tooltip` の子を egui で描画する（Issue #1430）

#### 追加

- `Stack` / `Grid` / `Card` / `Tooltip` が `Widget::children`（子を `Node::Widget` に包んで宣言順に返す。
  `Card` は無効化中は空）と `Widget::as_any` を実装。子の操作が `WidgetValueChanged` の path で状態へ届く
- `Stack::direction` / `spacing`、`Grid::columns` / `spacing`、各型の `child_nodes`（描画層が読む）
- `Tooltip` の `accessibility_label` が本文を返す。AX ツリーに出るのは macOS・Android・Windows のみ（読み上げは
  実機で未確認）。iOS・Web・Linux のタッチには本文へ届く経路が無い（既知の天井）
- 確認用画面 `screens::containers`（gallery の `containers`）

#### 挙動の変更

- これらのコンテナの子が `Node::expand_children` / `resolve_node_at` / `Screen::visit_*` から辿れる
  （それ以前は子なしとして扱われた）
- web-dom: 4 型の子が実 DOM に出る（操作できる）。`Tooltip` は `role="group" aria-label=本文` になる。
  無効化した `Card` は子が消える（`DialogWidget` と同じ割り切り）。`Stack` の方向・`Grid` の列は反映しない
- swiftui-bridge: スナップショットが空 list の入れ子になる（スキーマ版は変わらない）

### 破壊的変更: `menu`・`tabs` を egui で描画し、選択を状態へ返せるようにする（Issue #1429）

#### 破壊的変更

- `Screen::menu` / `Menu::bound` に書き戻し先 `set_open: WriteFn<S, bool>` と
  `set_selected: WriteFn<S, usize>` を追加（引数の並びは `open, set_open, selected, set_selected`）
- `Screen::tabs` / `Tabs::bound` に書き戻し先 `set_selected: WriteFn<S, usize>` を追加

#### 追加

- `Menu` / `Tabs` が `Widget::apply_value` を実装。`WidgetValue::Bool` は開閉、`WidgetValue::Index` は
  選択を書く（範囲外の番号は無視。`Menu` は選択に続けて `set_open(false)` も呼ぶ）
- `Menu` / `Tabs` に `Widget::as_any` を実装（egui 描画の downcast 用）
- 確認用画面 `screens::menu_tabs`（gallery の `menu-tabs`）

#### 移行手順

1. `.menu(id, label, items, open, selected)` を `.menu(id, label, items, open, set_open, selected, set_selected)` へ
2. `.tabs(id, labels, selected)` を `.tabs(id, labels, selected, set_selected)` へ

### 破壊的変更: `ScreenStack` の構築関数が状態を読み取り専用で受け取れるようにする（Issue #1289）

#### 破壊的変更

- `ScreenStack::new` / `push` が受け取る型を `fn() -> Screen<S>` から `fn(&S) -> Screen<S>` に変更
- `ScreenStack::current` を `current(&self, state: &S)` に変更
- `screens::list_detail::{list_screen, detail_screen}` が `&ListDetailState` を受け取る。詳細画面の
  トグルボタンの文言を `LABEL_ADD_FAVORITE` / `LABEL_REMOVE_FAVORITE` に変更（状態で切り替わる）

#### 移行手順

1. 画面を作る関数の引数に `_state: &S` を足す（状態を読まない画面は未使用のままでよい）
2. `stack.current()` を `stack.current(state)` に置き換える（`state.nav.current(state)`）
3. 状態で文言が変わるボタンへ `ButtonClicked` を送る側は、dispatch のたびに画面を組み直し、
   その時点の文言を使う

### 破壊的変更: 一覧の行内に複数の操作を横に並べられるようにする（Issue #1288）

#### 追加

- `Node::Row { children, tap }`: 子を左から右へ並べる行。`tap` が指すボタンの当たり判定を行全体へ
  広げる（egui。ボタン以外の所＝文字・余白のタップが入口を押す）。`Node::row_tap_target()` が指す子の位置とラベルを返す
- `Node::CellButton { label, row, col, on_click, id }`: 行と列を値で埋め込んだボタン。
  `on_click` は `WriteFn<S, (usize, usize)>`（関数ポインタ限定。REQ-13）
- `click_button` / `click_button_at` / `activate_focus_at` が `CellButton` を発火する。
  `click_button_at` の path 解決が `Row` の子へ降りる。`FocusRing` は `Row` を横向きの入れ物として扱う
- `fandhe-render-egui`: `Node::List` の `axis`（`Vertical` / `Horizontal` / `Grid`）を描画へ配線。横並び（`Row`・`Horizontal`）は幅を超えると折り返す
- `fandhe-web-dom`: `Row` は `div.fandhe-row`（flex）。`ul` には軸が縦以外のときだけ style を付ける

#### 破壊的変更

- 公開 enum `Node` に `Row` と `CellButton` バリアントを追加。`Node` を網羅 match している
  呼び出し側はコンパイルが壊れる
- `Node::List` に `Horizontal` / `Grid` を指定した画面は、egui での並びが縦から変わる
  （これまで描画は軸を無視していた）。縦の `List` も `ui.vertical` で包むため egui の自動 id が変わる

#### 移行手順

1. `Node` の網羅 match に `Node::Row { .. }` / `Node::CellButton { .. }` 分岐を追加するか、`_` で受ける
2. 意図せず軸を指定していた `List` は `Axis::Vertical`（既定）へ戻す

### 破壊的変更: 実画素の画像ノード `Node::RgbaImage` を追加し、カメラ撮影のサムネイルを実画素にする（Issue #5）

#### 追加

- `ui::RgbaPixels` / `RGBA_MAX_SIDE`: 検証済み RGBA8 画素列（`new` が長さ不一致・寸法 0・
  一辺 2048 超を `None` にする。`Debug` は画素を出さない）
- `Node::RgbaImage { pixels, alt }` と `Screen::rgba_image`。`render_headless` は
  `[画像 W×H: alt]` を出す
- `screens::camera_capture::{THUMB_MAX_SIDE, thumbnail_size}`

#### 破壊的変更

- 公開 enum `Node` に `RgbaImage` バリアントを追加。`Node` を網羅 match している呼び出し側は
  コンパイルが壊れる
- `screens::camera_capture::Thumbnail` の `rows` を `pixels: RgbaPixels` に置き換え、
  `THUMB_COLS` / `THUMB_ROWS` を削除（輝度モザイクの廃止）

#### 移行手順

1. `Node` の網羅 match に `Node::RgbaImage { .. }` 分岐を追加するか、`_` で受ける
2. `Thumbnail::rows` / `THUMB_COLS` / `THUMB_ROWS` の参照を `Thumbnail::pixels` に置き換える

### 破壊的変更: 画面遷移スタック（`ScreenStack`）の戻る操作を `Event` 経由で発火する導線を追加（Issue #726）

#### 追加

- `state::Event::BackRequested`: OS の戻る操作（macOS/Linux/Windows の Esc・Android の
  バックキー等）をプラットフォームレイヤが変換して渡すイベント。`ui::request_back` へ委譲し、
  画面の `.on_back()` ハンドラ（典型的には `ui::ScreenStack::pop`）を発火する
  （`fandhe-egui-proxy::dispatch_back_if_requested` が実配線）

#### 破壊的変更

- 公開 enum `state::Event` に `BackRequested` バリアントを追加。`Event` を
  網羅 match（`match event { ... }` を `_ => {}` 無しで書いている）呼び出し側は
  コンパイルが壊れる

#### 移行手順

1. `Event` を網羅 match している箇所へ `BackRequested` 分岐を追加するか、
   `_ => { /* 既存の分岐 */ }` のワイルドカードで受ける
2. 戻る操作を扱わない呼び出し側は、既存の match アームに手を加えず
   `Event::BackRequested => {}` のような no-op 分岐を追加すれば移行完了

### 破壊的変更: IME セッション識別子によるフォーカス遷移直後の遅延イベント誤帰属対策（Issue #587、PR #680）

設計文書: `docs/architecture/ime-architecture.md` §4.8。

#### 破壊的変更

- `ImeRequest` に `BeginSession(ImeSessionId)` バリアントを追加。`ImeRequest` を
  網羅 match（`match request { ... }` を `_ => {}` 無しで書いている）呼び出し側は
  コンパイルが壊れる（例: `fandhe-winit-ime::sensitive_input::SensitiveInputTracker::observe`）
- `ImeFocusCoordinator::dispatch_ime` に必須引数 `session: Option<ImeSessionId>`
  を追加: `dispatch_ime<S>(&mut self, fields: &mut [&mut TextFieldWidget<S>], event: ImeEvent)`
  から `dispatch_ime<S>(&mut self, fields: &mut [&mut TextFieldWidget<S>], session: Option<ImeSessionId>, event: ImeEvent)`
  へ変更（`crates/fandhe-core/src/ui/ime_focus.rs`）

#### 移行手順

1. `ImeRequest` を網羅 match している箇所へ `BeginSession(_)` 分岐を追加する。
   `BeginSession` は native（winit 等）へ転送する要求ではないため、既存の
   native 転送処理へは渡さず読み捨てるか、`ImeSessionTracker::observe_request`
   （後述）へ渡す:

   ```rust
   match request {
       ImeRequest::SetEnabled(enabled) => { /* 既存処理 */ }
       ImeRequest::SetCursorArea { .. } => { /* 既存処理 */ }
       ImeRequest::SetPurpose(purpose) => { /* 既存処理 */ }
       // 追加: Password 抑止状態（purpose/enabled）を変更しない要求のため no-op でよい
       ImeRequest::BeginSession(_) => {}
   }
   ```

2. `dispatch_ime` の呼び出し元は、`fandhe-winit-ime::ImeSessionTracker` を保持し、
   「要求観測 → stamp → dispatch」の順で配線する
   （実配線は `crates/fandhe-winit-ime/examples/ime_text_field_sample.rs` 参照）:

   ```rust
   use fandhe_core::{ImeFocusCoordinator, ImeSessionId}; // ImeSessionId は fandhe_core から再エクスポート
   use fandhe_winit_ime::{apply_ime_request, ime_event_from_winit, ImeSessionTracker};

   // フォーカス遷移で生成された ImeRequest 群を native へ適用する前に、
   // BeginSession/SetEnabled(false) を tracker へ観測させる。
   for request in transition.requests {
       tracker.observe_request(&request);
       apply_ime_request(window, &request);
   }

   // native から届いた ImeEvent（winit の Ime::* → ime_event_from_winit）は、
   // まず tracker.stamp で帰属セッションを算出してから dispatch_ime へ渡す。
   let event = ime_event_from_winit(ime);
   let session = tracker.stamp(&event);
   coordinator.dispatch_ime(&mut fields, session, event);
   ```

## [0.2.0] - 2026-08-12

### 破壊的変更: TV フォーカスナビゲーション対応（TASK-17.1 / TASK-17.2、REQ-17）

設計文書: `docs/architecture/tv-focus-navigation-architecture.md`
（3.1 節・4.3 節・4.4 節・5 節）。

#### 破壊的変更

- `Screen::button()` のシグネチャを `button(label, on_click)` から
  `button(id: WidgetId, label, on_click)` へ変更（id が先頭引数）
- `Node::Button` / `Node::IndexedButton` に `id: WidgetId` フィールドを追加
- `Node::List` / `Node::VirtualList` に `axis: Axis` フィールドを追加
  （構造体リテラルで構築している場合のみ影響。ビルダー経由は非破壊）

#### 移行手順

1. `.button(label, on_click)` 呼び出しへ画面内で一意な id を追加する:
   `.button(WidgetId::from_raw(1), label, on_click)`。
   動的リスト内の項目は位置 index ではなく項目固有の永続 ID から導出すること
   （挿入・削除で index がシフトするとフォーカス再解決の意味が崩れる。設計文書 3.1 節）
2. `Node::Button { .. }` / `Node::IndexedButton { .. }` リテラルへ `id:` を追加する
3. `Node::List { .. }` / `Node::VirtualList { .. }` リテラルへ `axis:` を追加する
   （従来挙動は `Axis::default()` = `Vertical`）

#### 追加

- `Axis` enum（`Vertical` / `Horizontal` / `Grid { columns }`）
- `Screen::list_with_axis()` / `Screen::virtual_list_with_axis()`（既存
  `.list()` / `.virtual_list()` は `Axis::default()` で非破壊維持）
- `FocusRing` / `FocusEntry` / `FocusDirection` / `WindowHints`（TV フォーカスの
  中央機構: 自己更新型 `rebuild`・三段探索・Axis 宣言ベースの軸解決）
- `activate_focus_at()`（id 検証付きの決定操作。`click_button_at` と path 降下を共有）

## [0.1.0]

初期実装（TASK-1.1 以降の宣言的 UI DSL・状態管理・ウィジェット群）。

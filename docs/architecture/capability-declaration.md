# 機能の宣言の形式と検証

状態: 形式・検証・到達判定・生成（`cargo fandhe gen`）を実装済み。先行 5 機能の宣言は現行設定と突き合わせ済み（§6）。
対応: REQ-21 / TASK-21.2・21.3・21.4、Issue #1160・#1176・#1328。上位の方針は `consumer-app-structure.md` の 4 節。

## 1. 概要

各機能 crate の `[package.metadata.fandhe]` が、その機能に必要な OS ごとの設定の正本です。
`cargo metadata` で解決した依存の宣言だけを集めるので、選ばなかった機能の権限は成果物に出ません。

検証と統合は `crates/cargo-fandhe` が持ちます。`cargo metadata` の JSON を入力にするので、TOML の解釈は cargo に任せ、
新しい依存は足していません。

```bash
cargo run -p cargo-fandhe -- fandhe check [--manifest-path <Cargo.toml>]
```

終了コードは 0（正常）、1（宣言の不正）、2（未知の引数）です。`cargo test --workspace` でも
同じ検査が実 workspace に対して走るため、CI に専用のジョブは要りません。

生成も同じ crate の `gen` サブコマンドです（§7）。

```bash
cargo run -p cargo-fandhe -- fandhe gen [--manifest-path <アプリの Cargo.toml>]
```

検証ツールを Rust にした理由は、生成も Rust で実装するため、規則を 2 言語で持つとずれるからです。

## 2. 形式

キーは kebab-case です。Android の `<data>` の属性名だけは Android の原語（`mimeType` 等）です。
未知のキーは拒否します（綴り間違いと未対応の欄を黙って捨てないため）。

```toml
[package.metadata.fandhe]
id = "home-widget"            # 対応表の id。crate 名 fandhe-cap-<id> と一致させる

[package.metadata.fandhe.ios]  # macos も同じ型
usage-descriptions = ["NSCameraUsageDescription"]
frameworks = ["VisionKit"]
entitlements = { "com.apple.security.device.camera" = true }
app-groups = ["widget"]
icloud-containers = ["notes"]
info-plist = { NSServices = [] }

[[package.metadata.fandhe.ios.extensions]]
name = "FandheTextWidget"
bundle-suffix = "text"
deployment-target = "14.0"
sources = ["apple/widget"]
frameworks = ["WidgetKit", "SwiftUI"]
app-groups = ["widget"]
entitlements = {}
info-plist = { NSExtension = { NSExtensionPointIdentifier = "com.apple.widgetkit-extension" } }

[package.metadata.fandhe.android]
permissions = [{ name = "android.permission.NFC" }]  # 任意で max-sdk・flags（例 flags = ["neverForLocation"]）
main-activity-attributes = { supportsPictureInPicture = "true" }  # 書けるキーは許可リストのみ
application-meta-data = [{ name = "com.google.android.gms.wallet.api.enabled", value = "true" }]  # resource = "@xml/..." も可
queries = [{ actions = ["android.intent.action.TTS_SERVICE"] }]  # <queries> の <intent>（action だけ）
features = [{ name = "android.hardware.nfc.hce", required = false }]
backup-exclusions = [{ domain = "sharedpref", path = "fandhe_secure_credential.xml" }]  # バックアップ・端末間移行から外す（除外だけ）
gradle = ["com.google.android.gms:play-services-mlkit-document-scanner:16.0.0"]
java = ["android/java"]
res = ["android/res"]
main-activity-intent-filters = [
  { actions = ["android.intent.action.SEND"], categories = ["android.intent.category.DEFAULT"], data = [{ mimeType = "text/plain" }] },
]

[[package.metadata.fandhe.android.components]]
kind = "service"              # activity / activity-alias / service / receiver / provider
name = "com.example.NfcCardEmulationService"
exported = true
attributes = { permission = "android.permission.BIND_NFC_SERVICE" }
intent-filters = [{ actions = ["android.nfc.cardemulation.action.HOST_APDU_SERVICE"] }]
meta-data = [{ name = "android.nfc.cardemulation.host_apdu_service", resource = "@xml/apduservice" }]

[[package.metadata.fandhe.android.components]]
kind = "activity"
name = "com.example.RationaleActivity"
exported = false

# activity-alias は target-activity が必須。対象は同じ宣言の kind = "activity" の name（alias より前に書く）
[[package.metadata.fandhe.android.components]]
kind = "activity-alias"
name = "com.example.ViewPermissionUsageActivity"
exported = true
target-activity = "com.example.RationaleActivity"
attributes = { permission = "android.permission.START_VIEW_PERMISSION_USAGE" }
intent-filters = [{ actions = ["android.intent.action.VIEW_PERMISSION_USAGE"] }]

[package.metadata.fandhe.windows]
identity = true
capabilities = ["webcam"]                    # AppxManifest の DeviceCapability（許可リストのみ）

[package.metadata.fandhe.web.manifest.share_target]  # Web App Manifest のメンバー（許可リストのみ）
action = "./"
method = "GET"
params = { text = "share_text", url = "share_url" }

[[package.metadata.fandhe.web.manifest.shortcuts]]  # 配列のメンバーは [[...]] で 1 件ずつ書く
name = "デモを開く"
url = "./?url=web%2Bfandhe%3A%2F%2Fshortcut%2Fopen-demo"

[[package.metadata.fandhe.web.manifest.file_handlers]]
action = "./?file_launch=1"
accept = { "text/plain" = [".txt"] }
```

先行 5 機能の例は `crates/cargo-fandhe/tests/fixtures/` にあります。

### 2.1 欄の意味

| 欄 | 生成先 | 備考 |
|----|-------|------|
| `usage-descriptions` | Info.plist の `*UsageDescription` | キーだけ。文言は利用者が書く |
| `info-plist` | Info.plist | 説明文以外の任意キー |
| `frameworks` | リンクする framework | |
| `entitlements` | entitlements | App Group・iCloud コンテナは書かず `app-groups`・`icloud-containers` を使う |
| `app-groups` | `application-groups` entitlement | 記号名。OS ごとの正式 ID へ生成時に展開する。iOS の本体と両 OS の拡張は Info.plist の `FandheAppGroups`（記号名 → 正式 ID）にも出し、実行時はここから引く。macOS の本体は ID が Team ID を含み確定値にできないため、Info.plist に接頭辞 `FandheAppGroupPrefix` だけを出し、Rust が Team ID と組む（`.app` で起動したときだけ） |
| `icloud-containers` | `icloud-container-identifiers` entitlement | 記号名。`iCloud.<icloud-container-prefix>.<名>` へ生成時に展開する（iOS・macOS 同じ形）。Info.plist の `FandheICloudContainers`（記号名 → 正式 ID）にも出し、実行時はここから引く。`icloud-services` は機能が `entitlements` に書く。拡張には書けない |
| `extensions` | Apple の拡張ターゲット | `sources` は crate からの相対パス。拡張の `CFBundleDisplayName` はアプリの `display-name`（無ければ `$(PRODUCT_NAME)`）。`usage-descriptions` も書ける（本体と同じくキーだけで、文言の生成は #1176） |
| `permissions` | `<uses-permission>` | `max-sdk` は `maxSdkVersion`、`flags` は `usesPermissionFlags`（値は Android の原語。いまは `neverForLocation` だけ） |
| `features` | `<uses-feature>` | `required` は省略不可 |
| `gradle` | 依存の宣言 | `group:artifact:version` の固定版 |
| `java`・`res` | ソースとリソースのディレクトリ | crate からの相対パス |
| `main-activity-intent-filters` | 既存の MainActivity への追記 | |
| `main-activity-attributes` | MainActivity の開始タグの属性 | 書けるのは `supportsPictureInPicture` だけ（許可リスト） |
| `queries` | `<queries>` の `<intent>`（Android 11 以降のパッケージ可視性） | `actions` は 1 件以上のドット区切りの識別子。各 action が別々の `<intent>` になり、`<uses-feature>` の後・`<application>` の前に名前順で出す。`<package>`・`categories`・`data` は書けない |
| `application-meta-data` | `<application>` 直下の `<meta-data>` | `resource`（`@` 始まり）か `value` の一方。コンポーネントの後に `name` 順で出す |
| `components` | `<activity>`・`<activity-alias>`・`<service>`・`<receiver>`・`<provider>` | `exported` は省略不可。`attributes` は他の `android:*` 属性。`activity-alias` は `target-activity` が必須で、alias は対象の後に出す |
| `backup-exclusions` | `res/xml` のバックアップ規則 2 本と、`<application>` の `dataExtractionRules`・`fullBackupContent` | 除外だけで、`include`・`allowBackup` は書けない（`include` が 1 件でもあると「それ以外は全部外れる」に意味が反転し、依存 crate がアプリのバックアップ範囲を変えられるため）。`domain` は `root`・`file`・`database`・`sharedpref`・`external`。常に `cloud-backup`・`device-transfer`・`full-backup-content` の 3 か所へ同じ内容を出す |
| `windows.identity` | なし | パッケージ ID が要る機能の印。付けるかどうかはアプリの `fandhe-app.windows` が決める（7 節）。省略時は false |
| `windows.capabilities` | AppxManifest の `<DeviceCapability Name>` | 書けるのは `location`・`microphone`・`webcam` だけ（許可リスト）。manifest は `fandhe-app.windows` があるときだけ出る（7 節） |
| `web.manifest` | Web App Manifest のメンバー | 書けるのは `share_target`・`shortcuts`・`file_handlers` だけ（許可リスト、#1627）。基礎 manifest へ足される（7 節、#1238）。値はアプリに依らない形で書く |
| `web.files` | `cargo fandhe run\|build --os web` の成果物の直下 | crate からの相対パスで、通常ファイルだけ。写し先の名前はパスの最後の要素で、`<id>-` で始める（Service Worker のスクリプトなど、#1518）。`gen` は出さない |

選んだ理由は次のとおりです。

- `usage-descriptions` と `info-plist` を分けるのは、説明文の既定値を持たない方針（`consumer-app-structure.md` の 4 節）を型で守るためです
- `app-groups` が記号名なのは、正式 ID が iOS と macOS で形が違い、Team ID を宣言に混ぜないためです
- `icloud-containers` が記号名なのは、コンテナ ID がアプリの持ち物（作ると消せず、アプリごとに違う）で、機能 crate に固定値を置けないためです
- `permissions` を文字列でなくテーブルにしたのは、`maxSdkVersion` 付きの権限が実在し、後から形を変えると破壊的変更になるためです
- `required`・`exported` を省略不可にするのは、Android の暗黙の既定値による端末の除外や意図しない公開を防ぐためです
- `flags` を enum にするのは、綴り間違いを `check` で落とすためです。Android がフラグを足し、使う機能が出たら足します
- `queries` を action だけに限るのは、`<package>` や `QUERY_ALL_PACKAGES` で端末のアプリ一覧が見えると、不要なパッケージ可視性を依存 crate が広げられるためです。tts・音声認識のように、エンジンやサービスの検出に要る action だけを書きます
- `main-activity-attributes` を許可リストにするのは、MainActivity がアプリ本体の入口で、`exported`・`launchMode`・`taskAffinity`・`permission` などを依存 crate が書き換えると、起動不能やタスク乗っ取りにつながるためです。`web.manifest` と同じ形で、要る機能が出たら足します
- `shortcuts`・`file_handlers` を機能の宣言に置くのは、機能を外したアプリの manifest に欄が残らないようにするためです（#1627）。
  値は iOS の `UIApplicationShortcutItems`・`CFBundleDocumentTypes` と同じく機能 crate が固定で持ちます。着地 URL には受け口のクエリ
  （url-scheme の `url`）か目印のクエリ（file-association の `file_launch`）だけを入れ、`?screen=` のようなアプリ固有の値は入れません。
  どの画面を出すかは、アプリがクエリから決めます（`fandhe-web-dom` の `index.html` が `share_text` で共有の画面を選ぶのと同じ）
- alias の対象を同じ宣言内に限るのは、別機能の Activity を指すと、その機能を選ばないアプリで Manifest が壊れるためです。`target-activity` を専用の欄にしたのは、必須・参照先の検査・出力順の制御に使うためです

## 3. 検証規則

問題は 1 件で止めず、欄のパスつきで全件を返します。

- `id` は kebab-case です。`fandhe-cap-*` の crate は名前と `id` が一致し、宣言が必須です。`id` は重複できません
- `usage-descriptions` の各キーは `UsageDescription` で終わります（拡張の `usage-descriptions` も同じ）。`info-plist` に同名のキーを置くと、`-iphoneos`・`~ipad` 等の修飾子つき（`NSCameraUsageDescription~ipad`）も含めて拒否します（拡張も同じ）
- `entitlements` に `com.apple.security.application-groups`・`com.apple.developer.icloud-container-identifiers` を直接書くと拒否します
- `app-groups`・`icloud-containers` は記号名（小文字英数字とハイフン）です。`group.`・`iCloud.`・`$`・`.` を含む正式 ID は拒否します
- 拡張は `NSExtension` が必須で、`deployment-target` は `数字.数字`、`sources` は 1 件以上です
- 権限・feature・コンポーネントの `name` はドット区切りの識別子です。先頭 `.` の相対名は、利用者の applicationId で解決されて壊れるため拒否します
- `gradle` は 3 部で、版は数字始まりの固定版です（`+`・`latest`・範囲・変数・`-SNAPSHOT` は拒否）
- `attributes` のキーは英字のみで、`name`・`exported`・`targetActivity` は置けません
- `meta-data`（コンポーネントの中も `application-meta-data` も）は `resource`（`@` 始まり）か `value` のどちらか一方です。`application-meta-data` の `name` は宣言内で重複できません
- `activity-alias` は `target-activity` が必須で、同じ宣言の `kind = "activity"` の `name` を指します。alias 以外に `target-activity` は書けません
- `main-activity-attributes` のキーは許可リスト（`supportsPictureInPicture`）だけで、値は属性ごとの値域（`supportsPictureInPicture` は `"true"` / `"false"` の完全一致）を check で検査します。`flags` は `neverForLocation` のみです
- パスは相対のみです（空・絶対・`..`・`\`・`:` は拒否）。実在と、symlink 解決後に crate 内に収まることも確かめます
- `backup-exclusions` の `domain` は `root`・`file`・`database`・`sharedpref`・`external` だけです。`path` は相対パスの規則に加えて、`.` のセグメント（ドメイン全体の除外になり、依存 crate がアプリ全体のバックアップを止められるため）、空のセグメント（`a//b`・末尾 `/`。同じ対象の別の綴りが照合をすり抜けるため）、`"`（verify-scope が aapt2 の出力から値を切り出せないため）を拒否します。同じ `(domain, path)` の重複は拒否します
- 文字列と plist の値に制御文字は置けません
- `web.manifest` のキーは許可リスト（`share_target`・`shortcuts`・`file_handlers`）だけです。`start_url`・`scope`・`name`・
  `icons` などアプリの同一性に関わる値を、依存 crate が書き換えられないようにするためです。別のメンバーを機能へ移すときは
  許可リストに足します。値の形はメンバーごとに決めます（#1627）
  - `share_target`: オブジェクト
  - `shortcuts`: 1 件以上のオブジェクトの配列。要素のキーは `name`（空でない文字列）と `url` の 2 つだけで、どちらも必須です
  - `file_handlers`: 1 件以上のオブジェクトの配列。要素のキーは `action` と `accept` の 2 つだけで、どちらも必須です。
    `accept` は 1 件以上のオブジェクトで、キーは MIME 型（`type/subtype`。小文字英数字と `.`・`+`・`-`）、値は 1 件以上の拡張子
    （`.` に続く小文字英数字）の配列です
  - `shortcuts` の `url` と `file_handlers` の `action` は `./` で始まる相対 URL で、`..` のセグメント・`\`・`//` を含みません。
    依存 crate が scope の外や別のオリジンへ誘導できないようにするためです
  - `icons` などの他のキーは、要る機能が出たら足します（未知のキーは拒否します）
- `web.files` は相対パスの規則と実在に加えて、通常ファイルであること（symlink は解決後に crate 内の通常ファイルなら可）を
  確かめます。写し先の名前は `<id>-` で始め、小文字英数字と `.`・`_`・`-` だけ（末尾の `.` は不可）で、宣言内で重複できません。依存 crate が `index.html`・`manifest.webmanifest`・
  wasm-bindgen の出力（`<lib 名>.js` など。lib 名は `-` を含みません）を差し替えられないようにするためです。別の機能や
  アプリの `web/` 直下と名前が重なると、`run|build --os web` が両方を挙げて止まります（黙って上書きしません）

宣言の値は後で XML・plist・Gradle へ展開されます。エスケープは生成側（`gen`、§7）の責務で、本書はそのための入力制約を定めます。

## 4. 統合規則

機能を id 順に処理し、結果を決定的にします。
`cargo fandhe check` は解決済みの全 crate の宣言を検証するだけで、統合はしません。
統合規則は純粋関数（`merge`）で、検証済みの宣言の一覧を受け取り、統合した結果を `Merged` で返します（`web.files` は入りません）。
`gen` と Windows の manifest の生成は、対象 OS で到達する機能だけを選び、その宣言からほかの OS の欄を落としてから統合します
（対象 OS で到達する機能どうしが、ほかの OS の欄で食い違っても失敗させないため）。どの機能を統合に入れるか（到達判定）は `gen` が決めます（5 節）。
競合は、競合した葉のパスと、その葉を最初に書いた機能を報告します。
アプリの `[package.metadata.fandhe-app.android]` も宣言者の 1 つとして同じ規則で入ります（id は `[package.metadata.fandhe-app]`、§7）。

| 欄 | 規則 |
|----|------|
| `usage-descriptions`・`frameworks`・`app-groups`・`icloud-containers`・`gradle`（完全一致） | 和集合 |
| `gradle`（同じ成果物で版違い） | 両方を出力し、Gradle の解決に任せる（高い版が勝つ） |
| `permissions` | `name` で統合。`max-sdk` は大きい方。片方が無指定なら無指定。`flags` が違えばエラー（`neverForLocation` を外すと位置を求めない機能の結果が届かなくなり、付けると位置を導く機能の結果が間引かれる。どちらへ寄せても片方が黙って壊れる） |
| `features` | `name` で統合。`required` はどちらかが true なら true |
| `info-plist`・`entitlements` | 同じ値は 1 つ。配列は和集合（出現順）。オブジェクトは再帰。それ以外の不一致はエラー |
| `components`・`extensions`・`application-meta-data` | `name` で統合。内容が同じなら 1 つ、違えばエラー |
| `queries` | action の集合として統合。重複は 1 件 |
| `backup-exclusions` | `(domain, path)` の和集合。除外同士は矛盾しないので競合しない。出力は昇順 |
| `main-activity-attributes` | キーごとに統合。同値なら 1 つ、違えばエラー |
| `main-activity-intent-filters` | 内容が同じなら 1 つ |
| `java`・`res`・`sources` | 統合しない。crate ごとに集める。同名リソースの衝突は Gradle のマージに任せる |
| `web.files` | 統合しない。crate ごとに集める。写し先の名前が別の機能・アプリの `web/` 直下と重なれば `run\|build --os web` がエラー |
| `windows.identity` | どれかが true なら true |
| `windows.capabilities` | 名前の和集合。出力は名前順。Windows 向けに依存を解いて到達した機能だけ（gen は x64 MSVC、`build --os windows` はビルドする triple で解く） |
| `web.manifest` | `info-plist` と同じ（同じ値は 1 つ、配列は和集合、オブジェクトは再帰、不一致はエラー）。`share_target` は manifest に 1 つしか置けないため、2 機能が違う値を書くとエラー。`shortcuts`・`file_handlers` は配列の和集合（同じ要素は 1 つ、機能の id 順） |

エラーには欄と、食い違った 2 機能の id を含めます。

## 5. 入れなかったもの

| 項目 | 理由・足す条件 |
|------|--------------|
| `windows.capabilities` の許可リストにない名前（`bluetooth` など） | 使う機能が出たとき許可リストに足す |
| `shortcuts`・`file_handlers` の値をアプリが差し替える手段 | 作らない。iOS の `UIApplicationShortcutItems`・`CFBundleDocumentTypes` と同じく機能 crate の固定値。別の項目が要る利用者が出たら、全 OS をまとめて設計する（#1627） |
| 基礎 manifest と機能の `web.manifest` の配列の和集合 | 作らない。同じメンバーを両方が書くとエラー（7 節）。アプリ自身の項目を機能の項目と並べたい要望が出たら足す（#1627） |
| 形式の版番号 | 付けない。未知キーの拒否と crate の版で足りる（`versioning-policy.md` の 2.2 節、#1224） |
| 到達判定（対象アプリが使う機能だけを生成に入れる） | 実装済み（`crates/cargo-fandhe/src/reach.rs`、#1176）。次を満たす: `cargo tree` の文字列解析に頼らず、`cargo metadata` の `resolve` の package ID で対応付ける / feature の統合が他の workspace member から混ざらない（`resolve.nodes[].features` は使わず、アプリの `default` から feature を自前で活性化する。辺は通常依存のみ） / 対象 OS 限定の依存（`[target.'cfg(...)'.dependencies]`）を含める / 取得元違いの同名同版を区別する / default-members に左右されない |
| MainActivity を指す alias（ランチャーアイコンの切り替え等） | 使う機能が無い。必要になった issue で足す |
| `<application>` の属性（`localeConfig` 等） | アプリ全体の値で、機能の宣言に書かない。例外はバックアップ規則の 2 属性（`backup-exclusions` があるときだけ gen が出す）。アプリは `fandhe-app.android.application-attributes` で殻の Manifest に足せる（§7） |
| `neverForLocation` 以外の権限フラグ | 使う機能が出たとき enum に足す |
| 統合エラー（flags・meta-data・属性の食い違い）を利用者が上書きする手段 | 作らない。機能同士の食い違いはどちらへ寄せても片方が黙って壊れ、統合が失敗すると生成物が無く eject でも救えない。宣言は Cargo の `[patch]` で直す。アプリの追記との食い違いは、追記を外して `--eject`（§7）で書き出し、直接編集する（#1202） |
| Gradle の版の正本 | 宣言（`gradle`）が正本で、gen の出力からビルドに入る。版の選定根拠は `scripts/android/versions.env` に残し、`tests/gen.rs` が両者の一致を確かめる（#1194） |

## 6. カタログアプリの設定との突き合わせ

カタログアプリ（`fandhe-gallery`）の各 OS の設定は、機能 crate の宣言とアプリ設定から生成したものだけを使います（#1194。それまでは手書きの設定と生成物を突き合わせていました、#1161）。
殻（`platforms/android`・`platforms/apple`）に残るのはアプリ全体の値と組み立ての手順だけです。`crates/cargo-fandhe/tests/gen.rs`（生成物）と `tests/declarations.rs`（生成しない項目）が、次を毎回の `cargo test` で確かめます。

| 確かめること | 比較先 |
|------|-------|
| 殻の Android Manifest が `<application>` の属性だけを持ち、`build.gradle.kts` が gen の `fandhe.gradle` を取り込むだけであること | `platforms/android/app/src/main/AndroidManifest.xml`・`build.gradle.kts` |
| 全機能の権限・feature・コンポーネントが overlay に出て、MainActivity の filter（MAIN・SEND・`fandhe` scheme）と `lib_name` が揃うこと | 全機能の宣言 |
| `<application>` 直下の meta-data が宣言どおりの属性で出ること | 宣言の `application-meta-data` |
| Java・res の srcDirs が、`android/java`・`android/res` を持つ全 crate（共通層を含む）と一致し、Gradle 依存の版が選定根拠と一致すること | crate のディレクトリ、`scripts/android/versions.env` |
| iOS の Info.plist の確定値・アプリ全体の値（表示名・対応言語・LAN 内通信）・scene 構成 | `fandhe-app.ios`、`fandhe_ios_scene.m` |
| 説明文がアプリ設定の文言そのものであること（iOS・macOS） | `fandhe-app.<os>.usage-descriptions` |
| macOS 本体の Info.plist が確定値で、`NSServices` の `NSPortName` が実行体名になること。Widget 拡張の Info.plist・entitlements と、それを指す `project.yml` | 宣言・`platforms/apple/project.yml` |
| 機能 crate の framework のリンク指定と Widget 拡張の Swift の `import` | 機能 crate の `build.rs`、`project.yml`（`declarations.rs`） |

規則: 宣言は、その機能がいま実際に必要とするものだけを書きます。未実装の OS の欄（iOS の共有拡張 #1211、Windows のパッケージ ID #1208）は、実装する issue で足します。残すと生成で実体のない拡張と権限が出て、最小権限が崩れるためです。形式の確認は JSON を使うテストで保ちます。

### 差分として残すもの

| 項目 | 宣言しない・値が違う理由 | 扱う issue |
|------|----------------------|-----------|
| `android.hardware.nfc` | `nfc`（タグ読み取り）の宣言で、HCE の宣言ではない | 対象外 |
| `androidx.activity`・`androidx.core` | MainActivity が直接 import する共通依存。`fandhe-platform-android` の宣言（`gradle`）で決着。`fandhe-cap-*` 以外の共通層 crate も宣言を持てる（id は対応表の外） | 決着（#1259） |
| `GmsAvailability.java`（廃止済み） | かつて document-scan 以外の GMS 機能（行動認識・決済）も使う共有コードとして `platforms/android/app` に置いた。共通層（`fandhe-platform-android`）へ移さないのは、GMS を使わない機能だけを選んだ利用者に Play services の依存を乗せないため。各機能が同じ判定を Helper の private メソッドに持つ形にそろえ（document-scan #1257、activity-recognition #1329、payment-request #1335）、ファイルは削除した | #1183 |
| `RequestTracker.java`・`FeatureLifecycleProvider.java` | 全機能が使う Java の共有クラス。共通層 `fandhe-platform-android` が `android/java` として持ち、その crate の宣言（`id = "platform-android"`。`fandhe-cap-*` 以外は id と crate 名の一致を求めない）が srcDirs に載る。機能 crate は Android の依存に共通層を持つので到達判定に入る（#1257） | 決着（#1257） |
| UIKit・Foundation・CoreGraphics | 全機能の基盤リンクで機能固有ではない | #1168 |
| `NSPortName` | 宣言は `$(EXECUTABLE_NAME)`。macOS の `bundle-id` があれば gen が実行体名へ置き換え、無ければビルド設定変数のまま出す（Xcode が展開する） | 決着（#1176・#1194） |
| `FandheWidgetHost` | 素の実行体に拡張を載せるホストアプリ。生成では利用者の `.app` が親になる | #1212 |
| `FandheCountControl.swift`・`AppIntents` | quick-settings-tile の分。ソースは home-widget から分離済み（#1174）。束ねる入口 `FandheWidgets.swift` は platforms 側に残る（Xcode ターゲットの生成は #1212） | #1212 |
| `FandheAppGroupIdentifier`（廃止済み） | 宣言しない。拡張は gen が出す `FandheAppGroups.widget`、macOS の本体は `FandheAppGroupPrefix` と Team ID から ID を引く | 決着（#2037・#2045） |
| `NSMenuItem.default` | 現行どおり literal。利用者が差し替える手段は未決。生成も literal のまま出す | 未決 |
| `CFBundle*` 等の定型キー | 生成側のテンプレートの責務。iOS 本体は確定値（実行体名・bundle id・版・`MinimumOSVersion`・`UIDeviceFamily`・`UILaunchScreen`・Xcode の既定の向き〔`info-plist` で向きのキーを書けば出さない〕）、macOS 本体は `bundle-id` があれば確定値、無ければ拡張と同じくビルド設定変数 7 キーを出す | 決着（#1176・#1259・#1194） |
| Windows の `webcam` | 形式に欄がない。カメラの Windows 実装はダミー | #1208 |
| 対応表 JSON の `perm` 文 | 対応表から外し、権限欄は crate の宣言から生成する（`crate` キーで id を結合） | 決着（#1195） |

`declarations.rs` に残す項目（framework のリンク・Xcode の拡張ターゲット・Swift の `import`）は、Xcode ターゲットを生成する #1212 で撤去します。

## 7. 生成（`cargo fandhe gen`）

アプリが依存として解決した機能 crate の宣言だけから、各 OS のネイティブ設定を `<アプリの crate>/gen/` に作ります（gitignore する）。
`gen/` の中身は毎回作り直します。

### 入力

- 到達判定: OS ごとに `cargo metadata --filter-platform <triple>` を実行し（android は `aarch64-linux-android`、ios は `aarch64-apple-ios`、macos は `aarch64-apple-darwin`）、アプリの `default` から feature を活性化して辿ります。開始する feature は `default` に固定します
- アプリ側の `[package.metadata.fandhe-app]`（`fandhe` の下に置くと機能宣言として解釈されるため別キー）

```toml
[package.metadata.fandhe-app]
app-group-prefix = "com.example"            # app-groups を使う機能があるときだけ必須
icloud-container-prefix = "com.example"     # icloud-containers を使う機能があるときだけ必須。`iCloud.` は付けない
[package.metadata.fandhe-app.ios.usage-descriptions]
NSCameraUsageDescription = "撮影に使います"  # 有効な機能が要求するキーは必須。既定値は持たない
[package.metadata.fandhe-app.macos.usage-descriptions]
```

アプリ自身も Android の宣言を足せます（#1202）。`application-id`・`version-code`・`application-attributes` を除く欄は、機能の宣言（`[package.metadata.fandhe.android]`）と
同じ欄名・同じ型・同じ検証規則で、アプリを「もう 1 つの宣言者」として機能の分と §4 の規則で統合します。
宣言者の id は `[package.metadata.fandhe-app]` です（kebab-case でないので機能の id と衝突しません）。
`res`・`java` の相対パスはアプリの crate が基準で、実在と crate の外への脱出を機能と同じ規則で検査します。

```toml
[package.metadata.fandhe-app.android]
application-id = "com.example.app"          # `cargo fandhe run|build --os android` で必須（gen の出力には入らない）
version-code = 2                            # 殻の versionCode。省くと 1（`run|build --version-code` が優先。`run-build-cli.md`）
permissions = [{ name = "android.permission.INTERNET" }]
res = ["android/res"]                       # アイコン・locale_config.xml など。アプリの crate からの相対パス
backup-exclusions = [{ domain = "file", path = "cache-index" }]
application-attributes = { localeConfig = "@xml/locale_config", icon = "@mipmap/ic_launcher" }
```

- 食い違い（同じ権限で `flags` が違う、同名の `components` の内容が違う等）は上書きせずエラーです。
  エラーには欄と、アプリ（`[package.metadata.fandhe-app]`）と機能の id を含めます
- `application-attributes`（アプリだけの欄）は、`cargo fandhe run|build` が `target/` 配下に作る殻の Manifest の `<application>` へ効きます。
  gen の overlay には出しません。殻の既定（`icon`・`label`・`theme`・`allowBackup`）はキー単位で置き換え、それ以外は足します。
  キーは `android:` を除いた名前で、先頭が英字・残りが英数字です（`use32bitAbi` 等）。値は文字列で（真偽も `"true"`）、制御文字を含められません。
  殻が持つリソース名は `fandhe_app_name`（`<string>`）と `FandheAppTheme`（`<style>`）です。アプリの `res` には同名を置かないでください（重複リソースでビルドが失敗します）。
  `dataExtractionRules`・`fullBackupContent`（overlay の持ち分。`backup-exclusions` に書く）と `debuggable`（ビルド種別が決める）は拒否します
- `localeConfig`・`networkSecurityConfig` の参照先の XML は、`res` に置いたディレクトリから足します

バックアップ除外は機能の分と和集合にして同じ XML へ出します。除外が 1 件もなければ XML も属性も出しません。アプリの Manifest に `dataExtractionRules`／`fullBackupContent` を手書きして gen の overlay と併用すると、manifest merger が属性の競合でビルドを失敗させます（`tools:replace` は出しません。黙って片方の除外が消えるより失敗させるため）。手書きせず、上の欄に書いてください。

```toml
[package.metadata.fandhe-app.ios]
bundle-id = "com.example.app"               # iOS の Info.plist を出すので必須
display-name = "Example"                    # 任意。CFBundleDisplayName
localizations = ["ja", "en"]                # 任意。CFBundleLocalizations（対応する言語）
allows-local-networking = true              # 任意。ATS の NSAllowsLocalNetworking（LAN 内の相手への平文通信）

[package.metadata.fandhe-app.macos]
bundle-id = "com.example.mac"               # 任意。書くと macOS 本体の Info.plist を確定値で出す（下記）
```

表示名・対応言語・LAN 内通信の許可はアプリ全体の値で、機能の宣言には書けません（機能の `info-plist` が同じキーを書くとエラー）。
macOS の `bundle-id` を書くと、本体の Info.plist を Xcode の変数ではなく確定値（実行体名・バンドル ID・版）で出し、
機能の `info-plist` の `$(EXECUTABLE_NAME)` も実行体名に置き換えます。Xcode を通さずに素の実行体へ埋め込む・`.app` を
手で組むアプリ向けです（カタログは `build.rs` で埋め込む、#1194）。置き換えられない変数（`$(TeamIdentifierPrefix)` など）が
本体に残るとエラーです。書かなければ従来どおり Xcode の変数のまま出します。拡張は常に Xcode の変数のままです。

アプリ自身が Apple の `Info.plist`・`App.entitlements` へ任意のキーを足せます（iOS・macOS 共通、#1202）。
機能の宣言の `info-plist`・`entitlements` と同じ書き方です。
型は TOML の文字列・真偽・整数・小数・配列・テーブルが、
plist の `string`・`true`/`false`・`integer`・`real`・`array`・`dict` に対応します。

```toml
[package.metadata.fandhe-app.ios.info-plist]
ITSAppUsesNonExemptEncryption = false
UILaunchScreen = { UIColorName = "LaunchBackground" }
UIBackgroundModes = ["fetch"]

[package.metadata.fandhe-app.ios.entitlements]
"aps-environment" = "development"
```

- 統合は、殻の確定値・アプリ全体の値・機能の宣言・説明文を合わせた生成値へ、§4 と同じ規則で足します。
  同値は 1 つ、配列は和集合、テーブルは再帰で、それ以外の食い違いはエラーです。
  生成値を黙って上書きしません（`UIApplicationSceneManifest` を書き換えると iOS で起動できなくなるため、#1292）
- 機能の宣言と違い、追記だけは殻のテーブル（`UILaunchScreen`・`NSAppTransportSecurity`）の中へ足せます
- エラーには、食い違った葉のパスと両側の値（生成値と追記の値）を含めます
- 拒否するもの: 日時（`cargo metadata` では `$__toml_private_datetime` のテーブルになる。`date`・`data` は扱わない）、
  `inf`・`nan`（JSON にできず null になる）、制御文字・XML 1.0 で不正な文字（U+FFFE・U+FFFF）、確定値の Info.plist に残る Xcode の変数
- `info-plist` には `*UsageDescription` も書けます。機能が要求しないキー（`NSFaceIDUsageDescription` 等）はそのまま出ます。
  機能が要求したキーは、`usage-descriptions` の文言と同じなら 1 つにまとまり、違えば上の規則でエラーです（値は黙って消えません）。
  機能が要求したキーを `info-plist` だけに書くと、文言が無いエラーになります。`usage-descriptions` に書いてください。
  文字列で、空白だけでないことが必要です（`usage-descriptions` と同じ基準。修飾子つきも同じ）
- 修飾子つきのキー（`CFBundleName~ipad`・`-iphoneos`）は、素のキーが生成値にあるとエラーです（OS が修飾子つきを優先し、生成値を黙って上書きするため）。
  素のキーが生成値に無ければ（`UISupportedInterfaceOrientations~ipad` 等）通ります
- `entitlements` に `com.apple.security.application-groups` を書くとエラーです。App Group は機能の `app-groups` と `app-group-prefix` から生成します。
  `com.apple.developer.icloud-container-identifiers` も同じで、機能の `icloud-containers` と `icloud-container-prefix` から生成します
- 追記は本体の plist にだけ効きます。拡張の plist は機能の持ち物で変わりません
- macOS は、機能も `bundle-id` も無くても、`info-plist` か `entitlements` の追記があれば `Info.plist` を出します（`bundle-id` が無ければ Xcode の変数のまま）
- `entitlements` の追記があれば `App.entitlements` も出します（iOS・macOS 共通）

殻に要る値は、アプリの crate からも取ります。Android は `cdylib` を含む lib target が要り、iOS は bin target がちょうど 1 つと、数字とドットだけの version が要ります。

`cdylib` の無いアプリ（iOS・デスクトップだけ）は Android を対象にしないため、Android の生成物を出さずに通ります（#1200）。
飛ばしたときは成功の出力に続けて、理由と直し方を 1 行、stderr に出します（終了コードは 0 のまま。#1399）。
bin と `ios.bundle-id` は iOS の殻の必須条件で、欠けると gen 全体がエラーになります。対象 OS を明示して絞る引数は範囲外です。

Web は `cargo fandhe gen --os web` で Web App Manifest だけを出します（triple は `wasm32-unknown-unknown`）。bin や iOS 設定を持たない Web 専用のアプリでも、Android・iOS の殻の必須条件に阻まれないよう、Web に限って絞り込みを認めます。

```toml
[package.metadata.fandhe-app.web]
manifest = "web/manifest.webmanifest"       # アプリの crate からの相対パス。名前・アイコン・start_url 等の基礎
```

基礎 manifest と、wasm32 で到達した機能の両方が同じメンバー（`share_target`・`shortcuts`・`file_handlers`）を書くと、
メンバーと機能の id を挙げてエラーです。黙って上書きも和集合もしません（`web.files` とアプリの `web/` の衝突と同じ止め方、#1627）。
到達した機能が書かないメンバーは、基礎のものをアプリ自身の値としてそのまま出します。機能を外すと、その機能のメンバーは出ません。
`fandhe-app.web` が無いアプリは `--os web` がエラーで、全 OS の `gen` は `web/` を出しません（manifest を配らないアプリは共有先にならないため、嘘の成功にはなりません）。

Windows のパッケージ ID は、アプリが次の表を書いたときだけ付けられます（#1208）。書かないアプリには `windows/` を出さず、素の exe のままです。

```toml
[package.metadata.fandhe-app.windows]
identity-name = "Example.App"                # 英数字・`.`・`-` の 3〜50 文字
publisher = "CN=Example, O=Example, C=JP"    # 署名の証明書の subject と同じ値
publisher-display-name = "Example"           # 利用者に見せる発行者名
```

- 3 つとも必須です。Store へ出すなら、どれも Partner Center が割り当てた値と一致させます
- 残りは crate から取ります。版は `version` に `.0` を足した 4 つ組、実行体は唯一の bin、表示名は crate 名です。
  pre-release・build metadata のある版と、65535 を超える数字はエラーです。Store は 1 つ目の数字が 0 の版を受け付けません
- 値の形は公式スキーマに合わせて検査し、合わなければ欄の名前を挙げてエラーにします
- `gen` が出すのは manifest だけです。manifest が指す画像（`Assets\` の 3 枚）と `ProcessorArchitecture` は、
  `cargo fandhe build` がパッケージ（`.msix`、未署名）を作るときに足します（`run-build-cli.md`）。署名は利用者が行います

説明文が欠けると、OS・機能 id・キーを示してエラーにします。`usage-descriptions` は本体と拡張で共有します。

### 出力

| パス（`gen/` 配下） | 内容 |
|------|------|
| `android/AndroidManifest.xml` | manifest merger 用の overlay（アプリの `android` 欄を含む。権限と `usesPermissionFlags`・feature・コンポーネント・`<application>` 直下の meta-data、MainActivity の宣言＝`exported`・`launchMode=singleTask`・`configChanges`・`enableOnBackInvokedCallback=false`・機能の許可済み属性・`android.app.lib_name`・MAIN/LAUNCHER と機能の intent-filter） |
| `android/res/xml/fandhe_data_extraction_rules.xml`・`fandhe_backup_rules.xml` | バックアップ除外があるときだけ。API 31 以降用（`cloud-backup`・`device-transfer`）と API 30 以前用（`full-backup-content`）。overlay の `<application>` が `dataExtractionRules`・`fullBackupContent` で指す |
| `android/fandhe.gradle` | `apply from:` 用。Android を出すとき（cdylib があるとき）は常に出す。gen の `android/java` と機能 crate の `java`・`res`（バックアップ規則があれば gen の `android/res` も）を srcDirs に足し、gen の Manifest を全 variant の overlay として登録し（`androidComponents`）、`gradle` の依存（基盤を含む）を `implementation` で足す |
| `android/java/com/fandhe/platform/FandheLibrary.java` | `NAME` に cdylib 名（`[lib] name`）を持つ。殻は `System.loadLibrary(FandheLibrary.NAME)` と書き、ライブラリ名の正本を `[lib] name` 1 か所にする |
| `ios/Info.plist` | 確定値の定型キー（上記）、アプリ全体の値、説明文、`info-plist`、アプリの `info-plist` の追記。機能が無くても出す |
| `macos/Info.plist` | ビルド設定変数の定型 7 キー（`fandhe-app.macos.bundle-id` があれば確定値）、アプリ全体の値、説明文、`info-plist`、アプリの `info-plist` の追記 |
| `ios/App.entitlements`・`macos/App.entitlements` | `entitlements` と、展開した App Group（ios は `group.<prefix>.<名>`、macos は `$(TeamIdentifierPrefix)<prefix>.<名>`）、展開した iCloud コンテナ（`iCloud.<prefix>.<名>`）、アプリの `entitlements` の追記 |
| `<os>/extensions/<name>/Info.plist`・`<name>.entitlements` | 拡張ごとの plist と entitlements |
| `windows/AppxManifest.xml` | `fandhe-app.windows` があるときだけ。full trust のデスクトップアプリの manifest（Windows 10 2004 以降）。Windows で到達した機能の `windows.capabilities` を `<DeviceCapability>` に出す |
| `web/manifest.webmanifest` | `--os web` のときだけ。基礎 manifest に、wasm32 で到達した機能の `web.manifest` を足した JSON。選ばなかった機能のメンバーは入らない |
| `.fandhe-gen` | 生成物の印 |

値は出力先の文法（XML・plist・Groovy の単一引用符）でエスケープします。plist の null はエラーです。

### eject（`--eject`、#1202）

追記では足りない変更（生成値そのものを変える）のために、生成した設定ファイルを利用者のものとして書き出せます。

```sh
cargo fandhe gen --eject ios/Info.plist [--eject ...] [--manifest-path <Cargo.toml>]
```

- 書き出し先は `<アプリの crate>/eject/<gen/ からの相対パス>` です。`gen/` と違い、コミットします。
  先頭の「編集しない」コメントは「eject で書き出した。消せば生成へ戻る」に差し替えます
- 対象は設定ファイルだけです: `android/AndroidManifest.xml`・`{ios,macos}/Info.plist`・`{ios,macos}/App.entitlements`・
  `{ios,macos}/extensions/<name>/` の plist と entitlements。
  `android/fandhe.gradle`（絶対パスを含む）・`FandheLibrary.java`・バックアップ規則の XML（TOML で足せる）・Web は対象外です。
  対象外や生成対象に無いパスは、書き出せるパスの一覧つきのエラーで、1 件でも不正なら何も書きません
- 既に同じファイルがあれば上書きせずエラーにします
- 以後、`eject/<rel>` が通常ファイルなら、`gen`・`run`・`build`・`build.rs` の全経路が、生成した内容の代わりにそのファイルを使います。
  印や設定は持たず、ファイルの有無だけで決まります。消せば次の生成から元に戻ります。使うたびに「eject 済み: `<rel>`」を stderr に出します
- 描画と検証は eject 済みでも走ります（機能を足して説明文が欠ければ、今までどおりエラー）。TOML を変えても eject したファイルは変わりません
- `eject/` の `.` で始まる名前（`.DS_Store`・エディタの退避やロックファイル）は無視します。深さは 8 段までです
- `eject/` に、今回の対象 OS の生成対象に無いファイル（綴り違い・対象外のパス）があればエラーです。symlink と UTF-8 でないファイルも拒否します。
  `--os android` の `run`/`build` は `eject/ios/`・`eject/macos/` を見ません
- `generate` を呼ぶ `build.rs`（fandhe-gallery の macOS 埋め込み）は、`eject/` が在るときだけ変更を監視し、
  差し替えた分は `cargo:warning=eject 済み: <rel>` で出します。`eject/` を初めて作った回は監視に入っていないため、
  `Cargo.toml` の変更か `cargo clean -p <crate>` で作り直してください
- `android/` のパスだけを指定した `--eject` は Android の分だけ生成します（iOS の bundle-id が無いアプリでも使えます）
- `--eject` は値が要り、`--os web`・`check` とは併用できません（終了コード 2）
- `eject/android/shell/**` は `--eject` の対象ではなく、`run`/`build --os android` が殻へ重ねる入力です（`run-build-cli.md` の Android）。
  `gen` は見ず、綴り違いの検査にも入れません。`gen/` を含むと `run`/`build` が拒否します。
  `eject/windows/Assets/` の画像も同じく `gen` は見ず、`build --os windows` がパッケージに入れます

### 書き出しの安全策

- `gen/` が symlink なら拒否します
- `gen/` があって `.fandhe-gen` が無ければ、利用者のディレクトリとみなして拒否します
- 印があれば消して作り直します（選ばなくなった機能の拡張が残らない）

### 範囲外

`CFBundleSupportedPlatforms`（シミュレータか実機かは組み立て時に決まる、#1201）、
applicationId・compileSdk、`<application>` の属性（バックアップ規則の 2 属性を除く。アプリの `application-attributes` は殻の Manifest にだけ効き、gen は出さない）、拡張の Info.plist の確定値化、
framework のリンクと Xcode のターゲット（#1212）、Windows のパッケージの署名・AppxManifest の eject（#1208）、`run`/`build` への組み込み（#1201）、
eject 後の差分検知（生成結果の控えを残さない）、`--eject` による Android の殻のファイルの書き出し、`verify-scope` の Web 対応。

## 8. 選ばなかった機能の検査（`cargo fandhe verify-scope`）

成果物に、選ばなかった機能の権限・entitlement・framework・Gradle 依存・コンポーネントが混ざっていないことを確かめます（#1178）。

```sh
cargo fandhe verify-scope --catalog <全機能を含む Cargo.toml> \
  [--manifest-path <アプリの Cargo.toml>] --os android|ios|macos <観測ファイル>...
```

- 禁止集合は「カタログの宣言 − アプリが到達した宣言」から作ります。到達判定は `gen` と同じです
- 基盤の framework（`scope.rs` の `BASE_FRAMEWORKS`。UIKit・AppKit 等、選択によらずどのアプリもリンクするもの）は禁止にしません。宣言に書いても書かなくても判定は変わりません
- 到達した機能と同じ値を宣言する未選択機能の値は、正当に現れるため禁止にしません
- アプリ自身の Android の宣言（`[package.metadata.fandhe-app.android]` の権限と
  `usesPermissionFlags`・`uses-feature`・meta-data・コンポーネント・バックアップ除外・Gradle 依存・MainActivity の属性）も、
  到達した宣言として扱います。未選択機能が同じ値を宣言していても禁止にしません（#1202）
- アプリ自身が追記した `info-plist`・`entitlements` のキー（iOS・macOS）も、未選択機能が同名を宣言していても禁止にしません（キー単位。`~ipad` 等の修飾子つきで追記したときは素のキーも含む。
  外すのは Info.plist キー・説明文キー・entitlement の禁止だけで、同名の framework・拡張ターゲットの禁止は残す。#1202）
- 観測ファイルは成果物から外部ツールで取り出したテキストです。いずれかの禁止値が現れたら、機能 id・種別・値を出して終了コード 1 で終わります
- 照合はトークン境界つきです。`android.hardware.camera` は `android.hardware.camera.autofocus` に、`group:artifact` は `group:artifact-ktx` に一致しません
- 観測テキストが空なら失敗します（ツールの失敗の見逃し防止）。未選択の機能が 0 件でも、禁止トークンの照合対象が空になるだけで、空の観測の検出と Android の構造照合は行います
- 対象は次の値です
  - Android: 権限名、`uses-feature` 名、コンポーネント名（`activity-alias` を含む）、`application-meta-data` の名前、Gradle の `group:artifact`、バックアップ除外の `(domain, path)` の組（script が `<application>` の 2 属性の参照先 XML を aapt2 で dump して観測に足し、`exclude` 要素の `domain`・`path` を組で照合する。domain が違えば同名でも別の除外として扱い、組の完全一致で比べるので親子の経路は前方一致しない。属性があるのに解決できない場合と、domain・path を読めない exclude がある場合は失敗する）。`application-meta-data` の名前が、選んだ機能の依存 library の Manifest にも現れると誤検知しうる（実例が出たら `GENERIC_KEYS` と同じ除外で扱う）
  - Android の構造照合（aapt2 xmltree を要素単位で読む）: カタログにある権限の `usesPermissionFlags` が、その権限を宣言した選んだ機能のフラグの和集合に収まるか。MainActivity の `main-activity-attributes`（許可リストの属性）が、選んだ機能の宣言値だけか。MainActivity が観測テキストに無ければ失敗します。カタログ外の権限は見ません。全機能を選んだアプリでも構造照合は走ります（トークン照合の禁止集合が空になるだけ）。検出は片方向で、宣言にあるのに成果物に無いフラグ・属性は見ません。依存 library が同名の権限にフラグを付けた場合は誤検知になりえます
  - iOS・macOS: entitlement キー（App Group は `com.apple.security.application-groups`、iCloud コンテナは `com.apple.developer.icloud-container-identifiers`）、framework 名、`*UsageDescription` キー、`info-plist` のキー、拡張（`<name>.appex`）
- 観測ファイルの集め方は `scripts/audit/verify-capability-scope.sh` が担います（aapt2・codesign・otool・plutil。Gradle の依存ツリーは任意）
- 判定ロジックは `cargo test -p cargo-fandhe` で守ります。実成果物への実行は CI の必須経路には載せていません

範囲外: `queries`（統合後の Manifest には他 library 由来の同じ action が正当に現れうる）、`main-activity-intent-filters`（他 library の manifest にも正当に現れるため。漏れは機能のコンポーネント名で検出します）、Windows の identity（#1208）、AAB の直接検査。

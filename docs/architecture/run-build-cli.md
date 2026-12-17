# `cargo fandhe run` / `build` の設計

利用者のアプリを、OS ごとの手順を知らずに 1 コマンドでビルド・起動するための CLI です（REQ-21 / TASK-21.5、#1201）。
OS ごとに PR を分けて足します（デスクトップ・Web #1422、Android #1423、iOS シミュレータ #1424、iOS 実機 #1425、macOS の `.app` #1454）。

## 形

```sh
cargo fandhe run|build [--os macos|windows|linux|web|android|ios] [--release] [--device] [--version-code <N>] [--manifest-path <アプリの Cargo.toml>]
```

- `--os` を省くとホストのデスクトップ OS です。同じオプションの重複と、`-` で始まる `--manifest-path` の値は引数エラー（2）です
- `--os ios` は iOS シミュレータ、`--os ios --device` は iOS 実機です（下の「iOS（実機）」）。`--os ios` 以外での `--device` は前提の不足として終了コード 1 で止めます。
  `--device` と「`--os ios` のホストが macOS か」「デスクトップ OS がホストと同じか」は、アプリを読む（gen を走らせる）前に判定します（gen のエラーが先に出て原因が分からなくならないように）
- 終了コードは 0 正常 / 1 前提の不足・入力の不正・子プロセスの失敗 / 2 未知の引数です

## OS ごとの手順

| OS | build | run |
| --- | --- | --- |
| macos | gen（macOS の分だけ）→ `cargo build --bin <bin> --target <ホストの triple>` → `.app` を作り直す → 実行体（`Contents/MacOS/<bin>`）・Info.plist（`Contents/Info.plist`）を置く → `codesign --force --sign - --timestamp=none` | build のあと `.app` の中の実行体を直接起動する |
| windows・linux | `cargo build`。`--os` がホストと違えば止める | `cargo run` |
| windows（パッケージ ID を宣言したアプリ） | `cargo build --bin <bin> --target <ホストの triple>` → 置き場を作り直す → 実行体・`AppxManifest.xml`・画像 3 枚を置く → `makeappx pack` | `cargo run`（素の exe のままで、パッケージ ID は付かない） |
| android | gen（Android の分だけ）→ 殻を生成 → `cargo ndk -t <abi>... build --lib` → `gradle :app:assembleDebug`（`--release` は `:app:bundleRelease`、署名必須） | build のあと `adb install -r` → `adb shell am start -W -n <application-id>/com.fandhe.platform.MainActivity` → `adb shell pidof <application-id>`（`--release` は `:app:assembleRelease`） |
| ios | gen（iOS の分だけ）→ `cargo rustc --bin <bin> --target <シミュレータの triple>`（`IPHONEOS_DEPLOYMENT_TARGET` つき）→ 拡張を `xcrun swiftc` で作る → `.app` を作り直す → 実行体・Info.plist・`PlugIns/` の拡張を置く → `codesign --force --sign - --timestamp=none` | build のあと `xcrun simctl install <UDID> <.app>` → `xcrun simctl launch --terminate-running-process <UDID> <bundle-id>` |
| ios `--device` | gen（実機の triple）→ `cargo rustc --bin <bin> --target aarch64-apple-ios`（`IPHONEOS_DEPLOYMENT_TARGET` つき）→ 拡張を `xcrun --sdk iphoneos swiftc` で作る → `.app` を作り直す → 実行体・Info.plist・`embedded.mobileprovision`・`PlugIns/` の拡張（拡張ごとのプロファイルで署名）を置く → `codesign --force --sign <署名 ID> --entitlements <プロファイル由来> --timestamp=none` | build のあと `xcrun devicectl device install app --device <端末> <.app>` → `xcrun devicectl device process launch --device <端末> --terminate-existing <bundle-id>` |
| web | `cargo build --lib --target wasm32-unknown-unknown` → 出力先を作り直す → `wasm-bindgen --target web` →（`--release` は `wasm-opt -Os`）→ `web/`・機能の `web.files`・manifest・フォントを足す | build のあと、cargo-fandhe 自身が 127.0.0.1 の空きポートで配り、URL を出す（Ctrl-C で終了） |

- Web の出力先は `<target_dir>/fandhe/<package 名>/web/` です。`cargo build` が成功したあと、`wasm-bindgen` の前にこのディレクトリを消して作り直します（コンパイルに失敗しても前回の成果物は残ります）
  （`target_dir` の配下で、途中に symlink が無いことを確かめてから消します）。`wasm-bindgen` の出力は直下に置きます
- アプリの `web/` ディレクトリがあれば丸ごと写します
  （`web/` 自身が symlink なら無いものとして扱い、配下の symlink は写しません）。`web/index.html` が無ければ（symlink も無いものとして扱います）、全画面の canvas を持つ
  既定の `index.html` を出します。`[package.metadata.fandhe-app.web]` があれば、`web/` の写しのあとに
  `cargo fandhe gen --os web` と同じ manifest を置きます（テーブル以外の書き方は gen と同じエラーです）
- wasm32 で到達した機能の `web.files`（`capability-declaration.md` 2.1 節）を、`web/` の写しのあと・manifest の前に成果物の直下へ写します。
  名前が別の機能やアプリの `web/` 直下の項目と重なれば、どの 2 つが重なったかを出して何も写さずに止めます。宣言の無いアプリの成果物は変わりません。
  そのため `fandhe-app.web` の無いアプリでも、他の OS と同じく依存にある機能の宣言を全件検証し、壊れた宣言があれば止まります
- フォント（Noto Sans JP）は、依存に `fandhe-fonts` があれば
  （描画層は wasm32 以外でだけ依存するため、対象を絞らない依存解決から探します）`fonts/noto-sans-jp-regular.otf` へ写します。無ければ既定フォントで続行します。
  アプリの `web/` から写る同名（途中の `fonts/` も末尾も実体のもの。symlink は写らないので数えません）があれば、両方を出して止めます
- 配信は GET だけで、配信ディレクトリ配下の通常ファイルだけを返します（`..`・絶対パス・ドライブ文字・symlink は 400）。
  `Host` が `127.0.0.1:<port>`・`localhost:<port>` 以外のリクエストも 400 にします（DNS rebinding 対策）。
  外部プロセス（python 等）を使わないため、cargo-fandhe が終わればポートも閉じます。127.0.0.1 の外へは開きません
- 手順は cargo-fandhe が持ちます。`scripts/` は本リポジトリの gallery 専用で、利用者には配られないため呼びません

### Android

- 殻（Gradle プロジェクト）は `<target_dir>/fandhe/<package 名>/android/` に作ります。
  `gen/` に置かないのは、gen が毎回 `gen/` を作り直して Gradle の `build/`・`.gradle/` を消すためです。
  殻のソース（`app/src`。`jniLibs` を含む）は毎回作り直し、ルートの Gradle ファイルは上書きします（前回の ABI の `.so` を APK に混ぜない）。Gradle のキャッシュは消しません
- 殻の書き込みと `gen` の出力先は、`target_dir` の配下で途中に symlink が無いことを確かめてから書きます（`Reset` と同じ検査）。
  Windows ホストでは `gradle.bat` を検査・起動します
- `am start` は Activity が見つからなくても終了コード 0 を返し、`Error:` を出力に出すだけです（エミュレータで確認）。そのため `-W` で起動完了まで待ち、
  続けて `adb shell pidof <application-id>` の段（`adb-check`）でプロセスがあることを確かめます。無ければ pidof が非 0 で、段名付きで失敗します
- 殻の `versionCode` は `--version-code`、`[package.metadata.fandhe-app.android] version-code`、1 の順に採ります。
  範囲は 1〜2100000000（Play の上限）で、外れれば `--version-code` は使い方（終了コード 2）、`version-code` は gen と同じ検査で止めます。
  `--version-code` は `--os android` でだけ使え、ほかの OS ではアプリを読む前に止めます
- 殻は最小です。`MainActivity`（`GameActivity` の継承・`System.loadLibrary(FandheLibrary.NAME)`・`onCreate` で入力欄の状態を空で流す・
  `onDestroy` で終了の入口を呼ぶ、だけ）・
  Manifest（`application` の属性だけ。MainActivity の宣言・LAUNCHER・権限は gen の Manifest を overlay で重ねる）・
  テーマ（`FandheAppTheme`）・アプリ名（`fandhe_app_name`。アプリの `res` と衝突しないよう接頭辞を付けています）・
  release の R8 の規則（`app/proguard-rules.pro`。使われないクラス・メソッドを消し、`Log.d`・`Log.v` の呼び出しも消します。
  JNI が名前で引く `com.fandhe.platform`・GameActivity は残し、名前は変えません。
  R8 は互換モード（`gradle.properties` の `android.enableR8.fullMode=false`）で、依存が反射で作るクラスのコンストラクタを残します。
  `Log` は GameTextInput が入力欄の文字列をこの 2 つで logcat へ出すためです。`platforms/android` と同じ内容）。
  AGP・compileSdk・minSdk・targetSdk・build-tools は `platforms/android` と `scripts/android/versions.env` に揃えます
  （`tests/run.rs` が突き合わせます）。
  GameActivity の版は gen の `fandhe.gradle`
  （`fandhe-platform-android` の宣言）から入ります
- `applicationId` は `[package.metadata.fandhe-app.android] application-id` に書きます（必須。書式は `com.example.app`）。gen の出力には入りません
- `<application>` の属性は `application-attributes`（`android:` を除いた名前 → 値）で足します。殻の既定（`icon`・`label`・`theme`・`allowBackup`）はキー単位で置き換わります。
  `dataExtractionRules`・`fullBackupContent`・`debuggable` は書けません（前 2 つは `backup-exclusions`、`debuggable` はビルド種別が決めます）。
  `localeConfig`・`networkSecurityConfig` は、この欄に `@xml/...` の参照を書き、
  参照先の XML をアプリの `res`（`[package.metadata.fandhe-app.android] res`）に置けば足せます。
  権限・`res`・`java`・`gradle` などの欄は機能の宣言と同じで、gen の overlay に統合されます（`capability-declaration.md` §7）
- Android の `.aab` は、殻の既定（`@android:drawable/sym_def_app_icon`）のままでも作れます。
  アイコンを替えるなら、画像をアプリの `res`（`[package.metadata.fandhe-app.android] res`）に置き、`application-attributes` の `icon` で指します（新しい仕組みは要りません）。
  Play の掲載用アイコン（512x512）は `.aab` に入らず、ストアの掲載情報として別に渡します
- 殻の重ね置き（#1202）: アプリの crate の `eject/android/shell/**` を、殻のルートの同じ相対パスへ重ねます。
  置いたファイルは同じパスの殻のファイルを置き換え、殻に無いファイル（`app/google-services.json`・アイコン等）は足します。
  殻のファイルを書いたあと、cargo-ndk の前に写します（`--os android` の `run`/`build` だけ。`gen` には効きません）。
  - 手元の殻は一度 `run`/`build` すれば `<target_dir>/fandhe/<package 名>/android/` にできるので、直したいファイルをそこから `eject/android/shell/` の同じ相対パスへコピーして編集します
    （`cargo fandhe gen --eject android/shell/...` では書き出せません。殻は `run`/`build` の入力から作るためです）。
    コピーした `app/build.gradle.kts` の `applicationId`・`versionCode`・`versionName` は、そのときの値のまま固定されます
    （`version-code`・`--version-code` も効きません）
  - 殻の `app/build.gradle.kts` は gen の出力を相対パス（`../gen/android/fandhe.gradle`）で参照するため、コピーしても target の場所に依りません
  - 重ねたファイルが殻の前提を外すと、次の動作になります
    - `app/src/main/AndroidManifest.xml` を重ねると、殻の Manifest ごと置き換わるため `application-attributes` が効きません
    - `app/proguard-rules.pro` を重ねると殻の規則ごと置き換わります。`Log.d`・`Log.v` を消す規則を残さないと、
      release でも入力欄の文字列が logcat に出ます
    - `app/build.gradle.kts` の `applicationId` が TOML の `application-id` とずれると、
      `run` の `adb-start`・`adb-check` が失敗します（起動と確認は TOML の値を使うため）
  - 重ね置きした Gradle ファイル（`*.gradle.kts` など）はビルド時に任意のコードとして評価されます。
    信頼できないリポジトリの `eject/` は、中身を確かめてから `run`/`build` してください
  - `eject/android/shell/gen/` は大文字小文字を区別せず拒否します
    （gen の出力先 `<殻>/gen/` と衝突するため）。生成した設定ファイルを直したいときは `cargo fandhe gen --eject android/...` を使います
  - `.` で始まる名前は無視します。symlink（置き場の途中を含む）・特殊ファイル・UTF-8 でない名前・16 段を超える階層は拒否します
    （Java のパッケージが入るため `eject/` の 8 段より深くしています）。
    中身は検査しません（png などのバイナリも置けます）。写し先は `target_dir` の配下で途中に symlink が無いことを確かめます
  - `app/src` の外に足したファイルは、`eject/` から消したあとに target へ残らないよう、重ねた一覧を殻のルートの `.fandhe-overlay` に控え、
    次回の `run`/`build` の最初（gen の書き出しより前）にその分だけを消します。
    Gradle の `build/`・`.gradle/` と、利用者が重ねていないファイルは消しません。殻と同名のファイルは、重ね置きを外すと次回から殻の版へ戻ります
  - 使うたびに「eject 済み: android/shell（N ファイル）」を stderr に出します
- gen は Android の分だけ生成します（内部の絞り込み。`gen --os` の公開オプションではありません）。bin や iOS の bundle-id が無い Android 専用アプリでも止まりません。
  出力先はアプリの `gen/` ではなく `<target_dir>/fandhe/<package 名>/android/gen/` です。アプリの `gen/`（iOS・macOS の生成物や、印の無い利用者のディレクトリ）には触れません
- run は adb につながった端末 1 台の ABI だけ、build は arm64-v8a・armeabi-v7a・x86_64 を作ります。
  端末が 0 台・複数台なら止まります（複数のときは環境変数 `ANDROID_SERIAL`）。エミュレータは起動しません
- `--release` は `FANDHE_ANDROID_KEYSTORE`・`FANDHE_ANDROID_KEYSTORE_PASSWORD`・`FANDHE_ANDROID_KEY_ALIAS` が全部そろっていなければ止まります（無署名で成功させません）。
  値は環境変数のまま Gradle へ継承します。keystore のパスだけ、Gradle の作業ディレクトリに依らないよう絶対パスにして上書きします。
  `build --release` は `.aab`、`run --release` は `.apk` です
- Gradle wrapper は同梱せず、PATH の `gradle` を使います（`platforms/android` と同じ。wrapper jar のバイナリをコミット・生成物に入れない）

### iOS（シミュレータ）

- Xcode プロジェクトを持たず、xcodebuild にも委譲しません（#1201）。`.app` と gen の出力は `<target_dir>/fandhe/<package 名>/ios/` に置きます
  （`<package 名>.app` と `gen/`。アプリの `gen/` には触れません）。`.app` は cargo が成功したあとに作り直します（コンパイルに失敗しても前回の `.app` は残ります）
- gen は iOS の分だけ生成します（Android の application-id・macOS の bundle-id が無くても止まりません）。`eject/ios/` のファイルも通ります
- target はホストの CPU で決めます（Apple silicon は `aarch64-apple-ios-sim`、Intel は `x86_64-apple-ios`）。
  設定の生成（機能の宣言を集める依存の解決）も同じ triple で行うため、`target_abi = "sim"` で分けた依存もビルドと同じ集合になります
- Info.plist は gen の出力に `CFBundleSupportedPlatforms`（`iPhoneSimulator`）を最上位の dict の末尾へ足したものです。
  gen はシミュレータか実機かを知らないため出しません。eject した Info.plist や `info-plist` の追記に既にあれば止めます
- `.app`・`.appex` の Info.plist には、Xcode が組み立て時に足す版のキー（`DTPlatformName`・`DTPlatformVersion`・`DTPlatformBuild`・
  `DTSDKName`・`DTSDKBuild`・`DTXcode`・`DTXcodeBuild`・`DTCompiler`・`BuildMachineOSBuild`）も足します。
  値は組み立てる時に `xcrun`・`xcodebuild -version`・`sw_vers` から取ります（App Store Connect はここから SDK と Xcode の版を読みます）。
  読めなければ止め、eject した Info.plist や `info-plist` の追記に既にあっても止めます
- 最終の Info.plist の `CFBundleIdentifier`・`CFBundleExecutable`・`MinimumOSVersion` が、Cargo.toml の bundle-id・bin 名・17.0 と違えば止めます。
  gen は同じ値から作るため、食い違うのは eject した Info.plist だけです（install・launch が原因の分からない失敗になるのを防ぐ）
- cargo へ gen の Info.plist の `MinimumOSVersion` と同じ値（17.0）を `IPHONEOS_DEPLOYMENT_TARGET` で渡します。
  cargo の `[env]` は依存先から引き継がれず、無いと rustc の既定の最小 OS でリンクされて Info.plist と食い違うためです（Swift 薄層を持つ機能は止まります）
- `--release` は `cargo rustc` の追加引数 `-C strip=symbols` で実行体の記号表を除きます（Xcode の release の既定と同じ。実機も同じ）。
  最後のリンクにだけ効くため、依存は作り直しません。debuginfo は元から無いため、クラッシュの記号を読むときは debug で作ります
- `--release` は cargo へ `CARGO_PROFILE_RELEASE_LTO=fat`・`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1` を渡し、
  実行体を小さくします（実機も `submit` も同じ。`benchmarks/fandhe-app` で実行体 13.19 → 11.31 MB、冷えた組み立て 42 → 62 秒）。
  環境変数は `Cargo.toml` の profile より強いため、利用者が決めた鍵は渡しません。見る所は cargo が profile を読む所と同じで、
  ワークスペースの root の `Cargo.toml`、カレントから上と `$CARGO_HOME` の `.cargo/config.toml`、既に設定された同じ環境変数です。
  `Cargo.toml` は書き換えません。Android・デスクトップ・Web には渡しません
- entitlements（gen の `ios/App.entitlements`）は署名に入れず、実行体の `__TEXT,__entitlements` に埋めます（Xcode のシミュレータ向けと同じ形）。
  ad-hoc 署名に HealthKit などの制限付きの entitlements を入れると、シミュレータが起動を拒否します（SBMainWorkspace の拒否）。
  埋め込みは最終の bin のリンクだけに要るため `cargo rustc` の追加引数（`-C link-arg=-Xlinker -C link-arg=-sectcreate …`）で渡し、依存は作り直しません。
  cargo はリンク引数が指すファイルの中身を見ないため、`ios/entitlements/<中身のハッシュ>.entitlements` に置いて、中身が変われば引数ごと変わるようにします。
  `application-identifier` が無ければ bundle id を値として足します
  （HealthKit はシミュレータでも、これが無いと `Missing application-identifier entitlement` で失敗します）。
  DER の `__TEXT,__ents_der` は埋めません。iOS 26.5 のシミュレータで、DER だけを埋めた実行体は HealthKit が entitlement 無しと答え、
  XML だけで通ることを確かめました
- 拡張（gen の `ios/extensions/<name>/`）は、宣言の `sources` の `.swift` を `xcrun swiftc` で app-extension としてリンクし（入口 `_NSExtensionMain`）、
  `PlugIns/<name>.appex` に入れます。Info.plist の `$(…)` は本体の bundle id・版で解き、entitlements は本体と同じく実行体へ埋めます。
  ad-hoc 署名は拡張 → 本体の順です（`--deep` は使いません）。到達した機能の拡張だけが入り、選ばなかった機能の拡張は出ません。
  解いた後の `CFBundleExecutable`・`CFBundleIdentifier`・`MinimumOSVersion` が、拡張の名前・`<bundle-id>.<bundle-suffix>`・
  宣言の `deployment-target`（swiftc の `-target`）と違えば、本体と同じく組み立て前に止めます（eject した Info.plist で起きる）
- `frameworks` に `AppIntents` を持つ拡張は、Xcode と同じく swiftc に `-wmo`・`-emit-const-values-path` と定数を抽出する protocol の一覧を渡し、
  `xcrun appintentsmetadataprocessor` で作った `Metadata.appintents` を署名の前に `.appex` へ入れます（実機も同じ）。
  無いとシステムが `AppIntent` を引けず（`unableToExtractStaticMetadata`）、コントロール等の操作が拡張へ届きません。
  道具の場所（toolchain・SDK）と Xcode のビルド番号は `xcrun --find swiftc`・`--show-sdk-path`・`xcodebuild -version` から取り、取れなければ組み立て前に止めます
- アプリアイコンは `[package.metadata.fandhe-app.ios] icon`（アプリの crate からの相対パス）に、1024x1024・透過なしの PNG を 1 枚書きます。
  読み込みで crate の外・PNG でない・大きさ違い・透過あり（App Store が拒否します）を止めます。
  `ios/icon/` に 1 枚だけの asset catalog を組み、署名の前に `xcrun actool --compile` で `Assets.car` と iPhone・iPad 用の PNG を `.app` へ入れます
  （`--platform` は実機なら `iphoneos`、シミュレータなら `iphonesimulator`）。
  Info.plist には actool の `--output-partial-info-plist` と同じ `CFBundleIcons`・`CFBundleIcons~ipad` を足します（Xcode 27.1 で一致を確認）。
  既にあれば止めます。actool は画像が無くても 0 で終わるため、入力は読み込みで先に確かめます
- アイコンを書かないアプリは止めず、既定のアイコンも入れず、ホーム画面のアイコンが空白になる旨と書き方を出します。
  run・build は開発中の確認に使い、アイコンが無くても起動できます。既定の絵を入れると仮のまま提出まで気付かないため、無い提出を止めるのは提出の手順の役目です
- run は起動中の iOS シミュレータのうち、iOS が 17.0 以上のものがちょうど 1 台のときだけ進みます。0 台・複数台・古いものだけなら、端末名と直し方を出して止めます。
  シミュレータは自動で起動しません（Android のエミュレータと同じ）
- 環境変数 `FANDHE_IOS_SIMULATOR`（端末名か UDID）があれば、起動中のシミュレータからそれに当たる 1 台を選びます（Android の `ANDROID_SERIAL` と同じ考え）。
  UDID は大文字小文字を問わず、端末名は完全一致で比べます。当たらない・端末名が複数に当たる・当たったものが 17.0 より古いときは、
  起動中の端末名と直し方（UDID での指定など）を出して止めます。指定があれば 1 台だけの起動でも当たらなければ止まり、別の端末へ黙って入れません。
  エラー文に UDID と変数の値は出しません
- `simctl launch` は起動に失敗すると非 0 で終わります（拒否された起動で確認）。`--terminate-running-process` で前回の起動を止めてから起動します
- 署名は鍵の要らない ad-hoc だけで、秘密値は扱いません。Swift 薄層の `links` の出し直しはアプリの `build.rs` の役目のままです（`getting-started.md` 10.1 節）

### iOS（実機）

- 署名は環境変数 `FANDHE_IOS_CODESIGN_IDENTITY`（`security find-identity -v -p codesigning` の SHA-1 か証明書名）と
  `FANDHE_IOS_PROVISIONING_PROFILE`（開発用の `.mobileprovision` のパス）で受け取ります。どちらかが無ければ止め、無署名・ad-hoc の成果物は作りません。
  署名 ID がキーチェーンの有効な署名 ID に無い・複数に当たる（件数だけ出します）・プロファイルを `security cms -D -i` で開けないときも止めます。値はエラー文・案内に出しません
- 置き場・gen・Info.plist の検査はシミュレータと同じです（`<target_dir>/fandhe/<package 名>/ios/`）。
  target は `aarch64-apple-ios` で、設定の生成（依存の解決）も同じ triple で行います（`target_abi = "sim"` で分けた依存は入りません）。
  Info.plist の `CFBundleSupportedPlatforms` は `iPhoneOS` で、`UIRequiredDeviceCapabilities` に `arm64` を足します（Xcode と同じ。
  実行体は arm64 だけです）。既に書かれていれば、`arm64` を含む配列のときだけそのまま通します
- entitlements は実行体に埋めず、プロファイルの `Entitlements` を codesign の `--entitlements` に渡します
  （手組みの `.app` の codesign はプロファイルから継承しないため。`ios/device.entitlements` に書きます）。
  `application-identifier` が `<prefix>.<bundle-id>` か、bundle-id に前方一致するワイルドカード（`<prefix>.*` など）でなければ止めます。
  ワイルドカードは `<prefix>.<bundle-id>` に置き換えます。機能の宣言（gen の `ios/App.entitlements`）のキーがプロファイルに無ければ、
  端末が入れるのを拒むため、無いキーを挙げて止めます。宣言したキーの値はプロファイルの値（`*` や候補の配列）に代えて宣言した値にします
  （Xcode の署名と同じ。プロファイルの許す範囲かは見ず、端末の install が止めます）
- 署名に残すのは、宣言したキーと、署名に要る基本のキー（`application-identifier`・`com.apple.developer.team-identifier`・
  `get-task-allow`・`keychain-access-groups`・`beta-reports-active`）だけです。App ID で有効なだけの capability
  （プロファイルにあって宣言に無いキー）は外します（Xcode に倣う。一覧の根拠は `ios_device.rs` の `PROFILE_KEYS`）。
  `keychain-access-groups` はプロファイルのワイルドカード（`<prefix>.*`）を許す範囲とみなし、宣言が無ければ
  `<application-identifier の接頭辞>.<bundle-id>` 1 つで署名します（Xcode と同じ既定のグループ）。宣言があれば宣言の値で、
  値の `$(AppIdentifierPrefix)` も置き換えます
  例外として、iCloud（`com.apple.developer.icloud-services`）を宣言したときは CloudKit の環境
  （`com.apple.developer.icloud-container-environment`）を、プロファイルの候補の配列でなく文字列 1 つで署名に入れます。
  開発用のプロファイル（`get-task-allow` が true）なら `Development`、ほか（App Store・Ad Hoc）は `Production` です
  （`xcodebuild -help` の `iCloudContainerEnvironment` の既定と同じ）。配列のまま署名すると、CloudKit がコンテナを作るときに
  例外を投げてアプリが落ちます（CloudKit 内の dispatch のブロックで投げられるため、アプリ側の `@try` では受けられません）
- プロファイルは `.app` の `embedded.mobileprovision` として同梱します。プロファイルに端末が含まれるか・期限切れかは見ません（`devicectl` の install が止めます）
- run は `xcrun devicectl list devices` のうち、ペアリング済みで到達できる iOS の実機（シミュレータを除く）がちょうど 1 台のときだけ進みます。
  0 台・複数台なら止めます（端末の名前・識別子は出しません）。一覧は一時ファイルに JSON で出して読み、読んだら消します
- 署名 ID・プロファイルのパス・端末の識別子を扱う段（プロファイルの同梱・実機の codesign・devicectl-install・devicectl-launch）は、
  子の出力を捕まえて捨て、段の名前と終了状態だけを出します。プロファイルを写せないときも、失敗理由にそのパスを出しません
- 拡張はシミュレータと同じく `PlugIns/<name>.appex` に入れます。swiftc は `--sdk iphoneos`・`-target arm64-apple-ios<deployment-target>` で、
  entitlements は実行体に埋めません。Info.plist の `CFBundleSupportedPlatforms` は `iPhoneOS` です
- 拡張ごとのプロファイルは `FANDHE_IOS_PROVISIONING_PROFILE_<bundle-suffix>`（大文字、`-` は `_`）で受け取ります。
  bundle-suffix は App ID（`<bundle-id>.<bundle-suffix>`）を決める値で、宣言の中で拡張ごとに決まるためです。
  無い・開けない・`application-identifier` が拡張の bundle id に合わない・宣言のキーが無いときは、変数名と拡張の名前を挙げて組み立て前に止めます
- 拡張のプロファイルは `<name>.appex/embedded.mobileprovision` として同梱し、本体と同じ作り方の entitlements
  （`<target_dir>/fandhe/<package 名>/ios/extensions/<name>.entitlements`）と本体と同じ署名 ID で、拡張 → 本体の順に実署名します（`--deep` は使いません）
- 本体・拡張とも、宣言した App Group（`com.apple.security.application-groups`）がプロファイルの App Group に無ければ止めます。
  gen は同じ ID（`app-group-prefix` から作る）を Info.plist の `FandheAppGroups` にも出し、本体・拡張は実行時にそれを引くため、
  entitlements を見れば足ります
  ほかのキーの値はプロファイルの許す範囲かを見ません（端末の install が止めます）
- App Attest の環境（`com.apple.developer.devicecheck.appattest-environment`）と push の環境（`aps-environment`）は、宣言の値をプロファイルが許さず、
  プロファイルの値が `development`・`production` の 1 つだけなら、その値で署名します（App Store 用のプロファイルが production だけを
  許す場合への備え。実際のプロファイルの形は実機確認で見ます）
- submit は拡張のプロファイルも App Store 用か（端末の一覧が無いか）を見ます

### macOS

- 素の `cargo build` の実行体には gen の Info.plist が届きません（埋め込むのは gallery の `build.rs` だけです）。
  説明文（`*UsageDescription`）が無い `.app` を `open` で起動すると、許可を求めた時点で TCC に異常終了させられ、説明文があれば許可ダイアログが出ます。
  そのため iOS と同じく `.app` に包みます（#1454）。素の `cargo run` は変えません
- `.app` と gen の出力は `<target_dir>/fandhe/<package 名>/macos/` に置きます（`<package 名>.app` と `gen/`。アプリの `gen/` には触れません）。
  `--release` も同じ置き場の `.app` を作り直します。`.app` は cargo が成功したあとに作り直します
- gen は macOS の分だけ生成します（iOS の bundle-id・Android の application-id が無くても止まりません）。`eject/macos/` のファイルも通ります
- target はホストの CPU で決めます（Apple silicon は `aarch64-apple-darwin`、Intel は `x86_64-apple-darwin`）。設定の生成（依存の解決）も同じ triple で行います。
  `--target` を明示するのは、アプリの `build.target`（`CARGO_BUILD_TARGET`）で出力先がずれ、古い実行体を `.app` に入れないためです
- `[package.metadata.fandhe-app.macos]` の `bundle-id` は必須です。
  無いと gen の Info.plist が Xcode の変数（`$(PRODUCT_BUNDLE_IDENTIFIER)` 等）のままになるため、組み立て前に止めます。
  最終の Info.plist に `$(` が残っていれば（eject した Info.plist）止めます。`CFBundleIdentifier`・`CFBundleExecutable` が bundle-id・bin 名と違っても止めます
- Info.plist は gen の出力をそのまま置きます。実行体は `<target_dir>/<triple>/<profile>/<bin>` から写します
- entitlements（gen の `macos/App.entitlements`）は署名に入れません。ad-hoc 署名では `$(TeamIdentifierPrefix)` を解決できないためです。
  宣言があれば、この `.app` では効かない旨を出します。拡張（`macos/extensions/<name>/`）も `.app` に入れず、その旨を出します
- run は `open` ではなく `.app` の中の実行体を直接起動します。標準出力と終了コードを残すためです（`open` は子の出力も終了コードも返しません）。
  この起動では、TCC は起動元のターミナルの許可で判定します。アプリ自身の名前で許可ダイアログを確かめるときは `open <.app>` を使うよう案内を出します

### Windows のパッケージ（#1208）

- `[package.metadata.fandhe-app.windows]`（`capability-declaration.md` 7 節）を書いたアプリだけ、`build` が
  `<target_dir>/fandhe/<package 名>/windows/<package 名>.msix` を作ります。書かないアプリは `cargo build` のままです
- できる `.msix` は未署名で、署名するまで入りません。証明書はフレームワークから出さず、署名は利用者が `publisher` と同じ subject の証明書で行います。
  証明書と暗証番号を受け取る口はありません
- 画像は、アプリの crate の `eject/windows/Assets/` に同じ名前で置くと差し替わります（Android の `eject/android/shell/` と同じ置き方）。
  置かない分は無地の仮の画像です
- 名前・大きさ・PNG の形（チャンクの並びが最後まで揃うこと）が違えば、ビルドの前に止まります。CRC と圧縮データの中身は見ません。
  大きさは次のとおりです

  | ファイル | 大きさ（PNG） |
  | --- | --- |
  | `eject/windows/Assets/StoreLogo.png` | 50x50 |
  | `eject/windows/Assets/Square150x150Logo.png` | 150x150 |
  | `eject/windows/Assets/Square44x44Logo.png` | 44x44 |

- `makeappx` は Windows でしか動かないため、テストは入れるファイルと引数を固定するだけです。実物で通るかは未確認です

## 前提の検査

- 実行前に不足を全件集め、1 件 1 行で「何が無いか。直し方」を出します。環境を黙って変えません（`rustup target add` などは案内だけ）
- 見るもの: Rust の target（rustup があるとき）、bin（デスクトップ）・cdylib（Web・Android）の有無、`wasm-bindgen` CLI の有無と
  Cargo.lock の `wasm-bindgen` との版の一致、`--release` の `wasm-opt`。Android は application-id、`ANDROID_HOME`（または `ANDROID_SDK_ROOT`）、NDK、
  `cargo-ndk`・`gradle`・JDK（`gradle --version` が動くか）、run は `adb` と端末 1 台、`--release` は署名の環境変数と keystore ファイルの実在。
  iOS はホストが macOS か（ほかのホストではその 1 行だけ）、`xcrun`・iOS シミュレータの SDK（Xcode が選ばれているか）、
  run は `xcrun simctl` と起動中のシミュレータ 1 台（`FANDHE_IOS_SIMULATOR` があればそれに当たる 1 台）、bundle-id と bin 1 つ（gen と同じ条件）。
  iOS の実機は、iOS 実機の SDK、署名の環境変数 2 つ・署名 ID がキーチェーンにあること・プロファイルが読めて bundle-id と機能の entitlements に合うこと、
  run は `xcrun devicectl` と接続中の実機 1 台。
  macOS は bundle-id と bin 1 つ、Info.plist に `$(` が残っていないこと、
  Info.plist の `CFBundleIdentifier`・`CFBundleExecutable` が bundle-id・bin 名と一致すること。
  Windows でパッケージ ID を宣言したアプリの build は bin 1 つと `makeappx`（Windows SDK）。
  デスクトップ OS（macOS・Windows・Linux）がホストと違えば、アプリを読む前にその 1 行だけで止めます
- エラーに環境変数の値を出しません（`security.md`）
- 子プロセスの失敗は出力をそのまま流し（iOS 実機の署名・端末を扱う段は除く）、最後にどの段（cargo・wasm-bindgen・wasm-opt・cargo-ndk・gradle・adb-install・adb-start・adb-check・
  codesign・makeappx・simctl-install・simctl-launch・devicectl-install・devicectl-launch・app）で止まったかを 1 行出します
  （`app` は macOS の run で起動したアプリ自身の非 0 終了）

## 作り

`crates/cargo-fandhe/src/run/` は 3 層です。

- `prepare`: アプリ情報・オプション・環境のスナップショットから、不足の一覧か手順（書くファイル・実行するコマンドの列）を返す純粋関数。
  `crates/cargo-fandhe/tests/run.rs` が OS ごとの手順と検査の分岐を固定します
- `load_app`・`detect_env`: `cargo metadata` と実環境から入力を作ります
- `execute`: 手順を順に実行するだけです

## eject との関係（#1202）

`run`/`build --os android` の gen 出力も `eject/` を通ります（`load_app` が差し替えて「eject 済み: `<rel>`」を stderr に出す）。
`eject/ios/`・`eject/macos/` 配下の中身は `--os android` では検査せず、それらを理由に止めません。
`eject/` 直下の余分なファイルや、`eject/android/` の綴り違いでは止まります。
`eject/` を辿る深さの上限（8 段）は OS で絞り込む前に効くため、`--os android` でも深すぎる `eject/ios/...` では止まります。
UTF-8 でない名前の拒否も、OS の絞り込みより前に効きます。手順は
`capability-declaration.md` §7 を参照。
`eject/android/shell/` は殻への重ね置きの入力で、生成物の差し替えではありません（`gen` は見ません。上の「殻の重ね置き」）。

## `cargo fandhe submit`

ストアの内部テストへ送ります（REQ-21 / TASK-21.6、#1213）。iOS は TestFlight、Android は Play の内部テストです。

```sh
cargo fandhe submit --os ios|android [--dry-run] [--manifest-path <アプリの Cargo.toml>]
```

- `--os` は必須です。同じオプションの重複・未知のオプション・`ios`・`android` 以外の `--os` は引数エラー（2）です
- 手順は `build --os ios --device --release` と同じ `.app`（上の「iOS（実機）」）→ `<target_dir>/fandhe/<package 名>/ios/submit/` を作り直す →
  `ditto` で `Payload/<package 名>.app` へ写す → `ditto -c -k --norsrc --noextattr --keepParent Payload <package 名>.ipa` →
  `xcrun altool --upload-package <ipa> --api-key … --api-issuer … --p8-file-path …` です
- altool の形は Xcode 27.1（altool 27.0.5）の `--help` に合わせています。例が `--upload-package` と API キーで、`--upload-app` は UDP 転送の節にだけ残ります
- 前提は実機の build の検査に、次を足して全件集めます。値は出しません
  - 署名 ID が当たった証明書が配布用（`Apple Distribution:`・`iPhone Distribution:`）でなければ止めます
  - プロファイルに `ProvisionedDevices`・`ProvisionsAllDevices` があれば（開発用・Ad Hoc・Enterprise）止めます
  - `FANDHE_IOS_ASC_KEY_ID`・`FANDHE_IOS_ASC_ISSUER_ID`・`FANDHE_IOS_ASC_KEY_FILE` が非空か、鍵のパスが通常ファイルか
  - `fandhe-app.ios.icon` が無ければ止めます。run・build は続けますが、アイコンの無い `.ipa` はストアの検証で落ちます
- API キーの 3 つは手順（`Op`）に値を持たせません。`Op::EnvArgs` が変数名だけを持ち、実行器が環境変数を読んで altool の引数へ直接渡します
  （シェルを通しません）。altool の出力は `Op::Sealed` と同じく捕まえて捨て、段の名前（`altool`）と終了状態だけを出します。
  理由は利用者が同じ `.ipa` を altool で手で送って見ます（getting-started 9.3 節）
- `--dry-run` は前提検査まで行い、手順を 1 行ずつ出して何も実行しません。署名 ID・プロファイルを扱う段は段の名前だけ、
  altool の値は `$FANDHE_IOS_ASC_KEY_ID` のように変数名で出します
- 利用者が用意するものと入れ方は `docs/guide/getting-started.md` 9.3 節です。App Store Connect のアプリは作りません（先に作っておく前提です）

Android は次のとおりです。

- 手順は `build --os android --release` と同じ（上の「Android」）で、殻に Gradle Play Publisher（`com.github.triplet.play`、
  版は `scripts/android/versions.env` の `GPP_VERSION`）と `play { }` の設定を足し、`:app:bundleRelease` のあとに
  `:app:publishReleaseBundle` を実行します。送り先は `internal`、`versionCode` は殻の値と Play にある最大 + 1 の大きい方です
  （`ResolutionStrategy.AUTO` は殻の値が Play の最大以下のときだけ最大 + 1 に替えます）。submit は `--version-code` を受け取りません
- プラグインは submit の殻にだけ足します（`Options::publish`）。run・build はプラグインを取りに行きません
- 前提は release の build の検査に、`FANDHE_ANDROID_PLAY_CREDENTIALS` が非空で通常ファイルを指すことを足します。
  パスは keystore と同じく絶対パスにして Gradle へ環境変数で渡し、殻には書きません
- 送る段の出力はパッケージ名・版を含むため `Op::Sealed` で捨てます。bundle を作る段の出力はそのまま出します
- 利用者が用意するものと入れ方は `docs/guide/getting-started.md` 9.4 節です。Play Console のアプリと最初の 1 本は手で作ります

## 範囲外

- macOS の拡張の組み込み
- iOS 実機の端末の指定（複数台から選ぶ環境変数）・プロファイルの端末と期限の事前検査
- macOS の実署名・entitlements の署名・notarization
- Windows のパッケージの署名（利用者が行う）、画像の倍率別の版（`scale-200` など）（#1208）
- `--eject` による殻のファイルの書き出し
- 既存の `scripts/` を CLI 呼び出しへ寄せること
- ストアでの受理の確認は #1214 です

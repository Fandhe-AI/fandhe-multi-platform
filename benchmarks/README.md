# Flutter・ネイティブとの比較（起動・メモリ・大きさ）

- 対応: #1971・#2163（大きさを削った前後）・#2162（iOS の最初の描画を早めた後）・#2184（iOS の release の LTO）・
  #2207（Android の GPU の用意を窓より先に始めた後）・#2171（iOS・Android のフォントを OS のものに替えた後）
- 実機（Pixel 10a・iPhone 15）の値と、Mac 上のシミュレーター・エミュレーターの参考値を載せます

## 結論

実機の値で書きます。

- 勝つ所: Android の起動は Flutter より 83 ms 速い（207 ms 対 290 ms）。
  iPhone の待機メモリは Flutter より少ない（64.8 MB 対 80.9 MB）。
  大きさは R8・記号表の除去（#2163）で Flutter より小さくなった（APK 15.6 MB 対 15.7 MB、iPhone の `.app` 13.2 MB 対 14.9 MB）。
  フォントを OS のものに替えて（#2171）APK は 11.1 MB、iPhone の `.app` は 6.8 MB（見積もり）になった
- 負ける所: iPhone の起動はネイティブ・Flutter の約 2.7〜2.9 倍（674 ms 対 232 ms・252 ms）。シミュレーターより差が大きい。
  Android の待機メモリは Flutter の 1.8 倍・Compose の 2.8 倍（PSS 286.7 MB）で、大半が Graphics（GPU のメモリ）。
  エミュレーターでは Flutter より少なかった。大きさは APK がネイティブの 1.4 倍、`.app` がネイティブの約 36 倍
- 次の一手: iPhone の起動の内訳と、Android の Graphics の内訳（描画の面・バッファの数と大きさ）を切り分ける

## 表

各値は中央値です。かっこ内は最小〜最大です。
「前」「後」は #2163（Android の殻の R8・iOS の記号表の除去）の前後の fandhe です。
実機の「後」は大きさだけを測りました（起動・メモリは未測で「—」）。
シミュレーター・エミュレーターは「前」も「後」と同じ日に測り直しました（Flutter・ネイティブは 2026-12-10 の値のまま）。

### Android 実機（Pixel 10a、各 7 回）

| 項目 | fandhe（前） | fandhe（後） | Flutter | ネイティブ（Compose） |
| --- | --- | --- | --- | --- |
| 起動（ms） | 207（186〜221） | — | 290（273〜329） | 171（163〜180） |
| 待機メモリ（PSS、MB） | 286.7 | — | 158.9 | 100.9 |
| 大きさ（APK、MB） | 17.1 | 15.6 | 15.7 | 8.2 |

### iPhone 実機（iPhone 15、各 10 回）

| 項目 | fandhe（前） | fandhe（後） | fandhe（#2184 後） | Flutter | ネイティブ（SwiftUI） |
| --- | --- | --- | --- | --- | --- |
| 起動（ms） | 674（659〜702） | — | — | 252（238〜472） | 232（205〜341） |
| 待機メモリ（phys footprint、MB） | 64.8 | — | — | 80.9 | 14.5 |
| 大きさ（`.app`、MB） | 15.6 | 13.2 | 11.3 | 14.9 | 0.19 |

「#2184 後」は release に LTO（`lto = "fat"`・`codegen-units = 1`）を入れた後で、大きさだけを測りました。
同じ日に「後」と 1 回ずつ作り比べた値は、実行体 13.19 → 11.31 MB、`.app` 13.2 → 11.3 MB、
空の target からの `cargo fandhe build --os ios --device --release` 41.8 → 61.7 秒です。

### OS のフォントに替えた前後（#2171）

どちらも #2184 の後・#2207 の前のコードから、同じ日に作り比べた値です。ほかの表の fandhe の列は、どれも #2171 の前の値です。

| 項目 | 前（Noto Sans JP を同梱） | 後（OS のフォント） |
| --- | --- | --- |
| 大きさ（APK、MB） | 15.6 | 11.1 |
| 大きさ（iPhone 実機向けの実行体、MB） | 11.26 | 6.74 |
| 大きさ（iOS シミュレーターの `.app`、MB） | 11.2 | 6.7 |

- iPhone 実機の `.app` 6.8 MB は、実行体に `Info.plist`・署名・プロファイル（合わせて約 0.03 MB）を足した見積もりです
- Android エミュレーター（API 34）の待機メモリは PSS 50.0 → 50.5 MB、起動は 256（152〜339）→ 147（137〜273）ms です
  （前・後・後・前の順に 4・4・3・3 回）。計測中に Mac の load average が 20 から 10 へ下がったため、
  起動の差はフォントの効果とは読みません
- 実機の起動・待機メモリの測り直しは、ほかの実機確認とまとめます

### Android エミュレーター（各 7 回）

| 項目 | fandhe（前） | fandhe（後） | fandhe（#2207 後） | Flutter | ネイティブ（Compose） |
| --- | --- | --- | --- | --- | --- |
| 起動（ms） | 167（161〜212） | 172（164〜224） | 137（117〜232） | 393（359〜1368） | 170（148〜293） |
| 待機メモリ（PSS、MB） | 57.5 | 54.1 | — | 78.6 | 46.8 |
| 大きさ（APK、MB） | 17.1 | 15.6 | — | 15.7 | 8.2 |

「#2207 後」は起動だけを測りました。同じ日に交互に測った値は、入れる前の fandhe が 149（124〜233）、ネイティブが 154（115〜356）です。
差（12 ms）は 1 回ごとの揺れより小さく、各 34 回の中央値で比べています。実機の値は未測です。

### iOS シミュレーター（各 10 回）

| 項目 | fandhe（前） | fandhe（後） | fandhe（#2162 後） | Flutter（debug、比較外） | ネイティブ（SwiftUI） |
| --- | --- | --- | --- | --- | --- |
| 起動（ms） | 548（514〜1189） | 520（507〜586） | 363（350〜376） | 722（707〜765） | 419（374〜428） |
| 待機メモリ（phys footprint、MB） | 23.5 | 23.0 | — | 108.7 | 21.5 |
| 大きさ（`.app`、MB） | 15.5 | 13.2 | — | 95.1 | 0.15 |

「#2162 後」は起動だけを測りました。同じ日に「後」と交互に測った「後」の値は 525（509〜548）です。
iPhone 実機の測り直しは、ほかの実機確認とまとめます。

Flutter は iOS シミュレーター向けに release も profile も作れません（`flutter build ios --simulator` が拒否します）。
debug（JIT）の値なので、比べる値に使いません。

## 比べるアプリ

3 種とも `fandhe::sample_screen()` と同じ画面です（題「サンプル画面」・見出し・メモ入力・ボタン 2 つ・リスト・カウント表示）。

| 種 | 置き場 | 作り方 |
| --- | --- | --- |
| fandhe | `benchmarks/fandhe-app/` | 入口 crate `fandhe` と `#[fandhe::main]` だけで作る。`cargo fandhe run --os android --release`・`cargo fandhe build --os ios --release` |
| Flutter | `benchmarks/memory/flutter/` | Android は `flutter build apk --release --target-platform android-arm64`。iOS は同じディレクトリの README の「iOS」（実機は「iPhone 実機（release）」） |
| ネイティブ | `benchmarks/coldstart/android-native/`・`ios-native/` | Android は `gradle assembleRelease`。iOS は `xcodegen generate` のあと `xcodebuild -configuration Release -sdk iphonesimulator`（実機は `-sdk iphoneos`） |

iPhone 実機には、開発用のプロファイル 1 つ（bundle id が 1 つに決まっている）で 3 種とも入れます。
fandhe は `cargo fandhe build --os ios --release --device`、Flutter・ネイティブは署名なしで作り、
`Info.plist` の bundle id をプロファイルのものに替えて `codesign` で署名し直します。

## 測り方

- 起動: 起動を指示した時刻から、アプリが最初のフレームを描いた後の時刻まで
  - 各アプリは最初の 1 回だけ、その時刻（UNIX 時刻の ms）を一時ディレクトリの `first_frame_epoch_ms` に書きます
    （fandhe は 2 つ目のフレームの頭、Flutter は `addPostFrameCallback`、SwiftUI は `onAppear`、Compose は `LaunchedEffect`）。
    描画の提出の前後 1 フレームほどの差があります
  - fandhe には描画の後に呼ばれる口が無いため、最初のフレームを描いた後の 2 つ目のフレームの頭で書きます。
    ほかより最大 1 フレーム（60 Hz で約 17 ms）遅い側、つまり fandhe に不利な側へずれます
  - iOS の起点は `xcrun simctl launch` を呼ぶ直前の Mac の時刻です（シミュレーターは Mac と同じ時計）
  - Android の起点は logcat の `ActivityTaskManager: START u0` の時刻です。
    値は「印までの時間」と `am start -W` の `TotalTime` の遅い方にします。
    中身はどちらより前にも見えないためです（fandhe は窓の初回表示が中身より先、Flutter は印が初回表示より先に来ます）
  - 毎回プロセスを止めてから起動します（OS のファイルキャッシュは温まった状態）。最初の 1 回は捨てます
- 待機メモリ: 印が出てから 5 秒後。Android は `dumpsys meminfo` の TOTAL PSS、iOS は `footprint` の phys footprint
- 大きさ: Android は arm64-v8a だけを入れた APK のファイルの大きさ、iOS は `.app` の `du -sk`
- 3 種は 1 回ずつ順番を回しながら交互に測ります。MB は 10^6 バイトです
- Android は全アプリを 1 度起動したあと `cmd package compile -m speed-profile -f` をかけます（ストアから入れたときに近づける）

### 実機での違い

- Android 実機: release のアプリの cache は adb から読めない（`run-as` は debuggable だけ）ため、
  各アプリが同じ値を logcat にも出し（タグ `first_frame_mark`、Flutter は `flutter`）、そこから読みます。起点は上と同じです
- iPhone 実機: 印は `xcrun devicectl device copy from`（アプリの data container の `tmp/`）で読みます
  - 起点は、`xcrun devicectl --verbose device process launch` のログの `Acquired usage assertion` の時刻（Mac の時計）です。
    起動の要求を送る直前の行で、その前の接続の待ち（約 2 秒）を含めないためです
  - 印は iPhone の時計なので、iPhone と Mac の時計のずれを引きます。ずれは、ネイティブのアプリを `-clockProbe` を付けて
    `--console` で起こし、iPhone が 1 ms ごとに出す時刻と Mac が受けた時刻の差の最小から求めます。
    各巡の前と最後に測り、その間は時刻に沿って線形に補います（今回は 1 巡 5 分で 1〜2 ms 動いた）。
    転送の遅れの最小のぶん、起動は数 ms 長めに出ます（3 種に同じ向き）
  - bundle id が 1 つなので交互にできません。1 種ずつ入れ替え、入れた後の 1 回を捨てて 5 回測ります。
    これを順番を変えて 2 巡します（ネイティブ・fandhe・Flutter、ネイティブ・Flutter・fandhe）
  - 待機メモリは、印から 5 秒後以降に `xcrun xctrace record --instrument 'Activity Monitor' --all-processes` を 1 秒とり、
    `activity-monitor-process-live` の Memory（phys footprint）を読みます。xctrace の立ち上がりのぶん、5 秒より数秒遅れます
  - 大きさは `.app` の `du -sk` で、署名に入れたプロファイル（16 KB）を含みます。App Store の配信時の大きさ（端末別に削った後）とは違います

## 環境

| 項目 | 値 |
| --- | --- |
| Android 実機 | Pixel 10a、Android 17（CP3A.261005.005）。電池 82 %、画面は点けたまま |
| iPhone 実機 | iPhone 15、iOS 27.2.1。画面は点けたまま、USB で Mac につなぐ |
| 実機を測った日 | 2026-12-16。Mac の load average は Android の計測中 4〜10、iPhone の計測中 3〜5 |
| Mac | Mac17,2（Apple M5、10 コア、32 GB）、macOS 26.6.2、Xcode 27.1 |
| iOS シミュレーター | iPhone 17、iOS 26.5 |
| Android エミュレーター | Pixel 6 相当、API 34 google_apis arm64-v8a、RAM 2 GB、エミュレーター 36.1.9、`-gpu host -no-window`（AVD は新規作成） |
| ビルド | fandhe・ネイティブは release。Flutter は Android・iOS 実機が release、iOS シミュレーターが debug（release を作れないため） |
| 版 | Flutter 3.38.5、Compose BOM 2026.06.01、AGP 9.3.1 |
| シミュレーター・エミュレーターを測った日 | 2026-12-10。fandhe の前後（#2163）と #2162 の後は 2026-12-17、#2207・#2171 の前後は 2026-12-28 |
| 同時に動いていたもの | 別の作業の pnpm・Gradle・OrbStack・Spotlight の索引作り。load average は Android の計測中 4〜12、iOS の計測中 6〜36。Android は load average 40〜75 の回を捨てて測り直した。12-17 は load average が 20 を切るのを待って始め、Android の計測中 14〜20、iOS の計測中 7〜17。12-28 の計測中は #2207 が 7〜12、#2171 が 10〜20 |

## 注記

- Android 実機の PSS の内訳（印から 5 秒後、1 回の値）: fandhe は Graphics 224.8 MB・Native Heap 29.6 MB、
  Flutter は Graphics 93.2 MB・Native Heap 27.0 MB。差の大半は Graphics です
- Flutter 3.38.5 の生成する iOS の Runner は UIScene に移っていないため、iOS 27 の実機では起動の直後に止まります。
  実機では UIScene に移してから測りました（`benchmarks/memory/flutter/README.md`）
- fandhe の APK の内訳（後）: `libfandhe_bench_app.so` 14.8 MB（うち同梱フォント 4.5 MB。#2171 で外した）、
  `classes.dex` 0.9 MB（前は殻が R8 で縮めず 5.5 MB）。
  dex は APK の中で圧縮されるため、APK は 1.5 MB だけ縮みます
- ネイティブ（Compose）の APK も R8 をかけていません（`isMinifyEnabled = false`）。かければ小さくなり、差は広がります
- fandhe の前後（#2163）は、同じアプリ ID のため同時に入れられず、前・後・後・前の順に入れ替えて測りました
  （Android は 4・4・3・3 回、iOS は 5 回ずつ）。起動・メモリの差は揺れの範囲で、R8・記号表の除去は大きさに効きます。
  実機の APK はエミュレーターと同じもの（arm64-v8a だけ）、iPhone 実機の `.app` は `--device` で作って測りました
- #2162 の前後（iOS シミュレーター）も同じく 1 つの ID で、後・#2162 後・#2162 後・後の順に、入れた後の 1 回を捨てて 5 回ずつ測りました。
  load average は 10〜17 です
- #2207 の前後（Android エミュレーター）も同じく 1 つの ID で、前・後・後・前を 5 回ずつ、続けて前・後・後・前・前・後を 8 回ずつ、
  入れた後の 1 回を捨てて測りました（前後とも計 34 回）。ネイティブは毎回交互に挟みました（計 68 回）。
  エミュレーターは同じ設定で新しく作ったものです
- Flutter の Android の起動は、Flutter が最初のフレームを描くまで Android の窓の表示を待たせるため `TotalTime` で決まります
- iOS シミュレーターの表の `.app` の大きさはシミュレーター向けの値です。iPhone 実機の表の値は実機向け（`aarch64-apple-ios`）で、中身が違います

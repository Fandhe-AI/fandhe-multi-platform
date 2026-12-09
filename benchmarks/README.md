# Flutter・ネイティブとの比較（起動・メモリ・大きさ）

- 対応: #1971
- 値は Mac 上のシミュレーター・エミュレーターの参考値です。実機の値は後で足します

## 結論

- 勝つ所: Android の起動は Flutter の約半分（191 ms 対 393 ms）で、Compose（170 ms）に近い。
  待機メモリは Flutter より少ない（Android の PSS 62.4 MB 対 78.6 MB）
- 負ける所: 大きさ。APK はネイティブの 2.1 倍、iOS の `.app` はネイティブの約 100 倍。
  起動はネイティブより iOS で 151 ms（570 ms 対 419 ms）、Android で 21 ms 遅い。
  Android の待機メモリも Compose（46.8 MB）より 15.6 MB 多い
- 次の一手: 同梱フォント（Noto Sans JP 4.5 MB）と殻の dex（R8 なし 5.8 MB）を削る。iOS の起動差の内訳を切り分け、実機で測り直す

## 表

各値は中央値です。かっこ内は最小〜最大です。

### Android エミュレーター（各 7 回）

| 項目 | fandhe | Flutter | ネイティブ（Compose） |
| --- | --- | --- | --- |
| 起動（ms） | 191（156〜302） | 393（359〜1368） | 170（148〜293） |
| 待機メモリ（PSS、MB） | 62.4 | 78.6 | 46.8 |
| 大きさ（APK、MB） | 17.3 | 15.7 | 8.2 |

### iOS シミュレーター（各 10 回）

| 項目 | fandhe | Flutter（debug、比較外） | ネイティブ（SwiftUI） |
| --- | --- | --- | --- |
| 起動（ms） | 570（530〜579） | 722（707〜765） | 419（374〜428） |
| 待機メモリ（phys footprint、MB） | 24.7 | 108.7 | 21.5 |
| 大きさ（`.app`、MB） | 15.5 | 95.1 | 0.15 |

Flutter は iOS シミュレーター向けに release も profile も作れません（`flutter build ios --simulator` が拒否します）。
debug（JIT）の値なので、比べる値に使いません。

## 比べるアプリ

3 種とも `fandhe::sample_screen()` と同じ画面です（題「サンプル画面」・見出し・メモ入力・ボタン 2 つ・リスト・カウント表示）。

| 種 | 置き場 | 作り方 |
| --- | --- | --- |
| fandhe | `benchmarks/fandhe-app/` | 入口 crate `fandhe` と `#[fandhe::main]` だけで作る。`cargo fandhe run --os android --release`・`cargo fandhe build --os ios --release` |
| Flutter | `benchmarks/memory/flutter/` | Android は `flutter build apk --release --target-platform android-arm64`。iOS は同じディレクトリの README の「iOS」 |
| ネイティブ | `benchmarks/coldstart/android-native/`・`ios-native/` | Android は `gradle assembleRelease`。iOS は `xcodegen generate` のあと `xcodebuild -configuration Release -sdk iphonesimulator` |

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

## 環境

| 項目 | 値 |
| --- | --- |
| Mac | Mac17,2（Apple M5、10 コア、32 GB）、macOS 26.6.2、Xcode 27.1 |
| iOS シミュレーター | iPhone 17、iOS 26.5 |
| Android エミュレーター | Pixel 6 相当、API 34 google_apis arm64-v8a、RAM 2 GB、エミュレーター 36.1.9、`-gpu host -no-window`（AVD は新規作成） |
| ビルド | fandhe・ネイティブは release。Flutter は Android が release、iOS が debug |
| 版 | Flutter 3.38.5、Compose BOM 2026.06.01、AGP 9.3.1 |
| 測った日 | 2026-12-10 |
| 同時に動いていたもの | 別の作業の pnpm・Gradle・OrbStack・Spotlight の索引作り。load average は Android の計測中 4〜12、iOS の計測中 6〜36。Android は load average 40〜75 の回を捨てて測り直した |

## 注記

- fandhe の APK の内訳: `libfandhe_bench_app.so` 14.7 MB（うち同梱フォント 4.5 MB）、`classes.dex` 5.8 MB（殻が R8 をかけない）
- ネイティブ（Compose）の APK も R8 をかけていません（`isMinifyEnabled = false`）。かければ小さくなり、差は広がります
- Flutter の Android の起動は、Flutter が最初のフレームを描くまで Android の窓の表示を待たせるため `TotalTime` で決まります
- iOS の `.app` の大きさはシミュレーター向けです。実機向け（`aarch64-apple-ios`）とは中身が違います

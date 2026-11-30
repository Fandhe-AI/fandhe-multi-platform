# 運用手順: Android クロスビルド・成果物検証パイプライン

- 対応: REQ-11（ストア提出パイプライン・開発署名まで）/ TASK-11.2（M3）系列・TASK-11.3（M4）。
  親 issue #224、sub-issue の責務対応は S1（#225: パイプライン構成設計）/
  S2（#226: cargo-ndk 成果物の Gradle 統合実装。`build-aab.sh`・`platforms/android/`）/
  S3（#227: 開発署名鍵による署名処理）/ S4（#228: 本文書）。実機/エミュレータへの
  インストール・起動確認は TASK-11.3（#246、`scripts/android/verify-aab-install.sh`）が担う。
- 設計書: `docs/architecture/android-aab-pipeline.md`（S1 成果物。パイプライン全体の
  4 フェーズ構成・sub-issue 分界を定義）。
- 検証: TASK-11.2-S4（#228）・TASK-11.3（#246）がこの手順書の実行根拠。

## 1. 位置付けとスコープ

`scripts/android/build-aab.sh` から単一コマンドで `.aab` を生成できる。
`FANDHE_ANDROID_KEYSTORE` 環境変数を指定すれば開発用署名鍵で署名済みの `.aab` を、
未指定であれば未署名の `.aab` を生成する（詳細は `docs/operations/android-aab-signing.md`）。

REQ-11 受け入れ基準「単一コマンドから Android `.aab`（開発用署名鍵）が生成され、
エミュレータへインストール・起動できる」のうち、「単一コマンドから `.aab` が生成され、
開発用署名鍵で署名される」までを本パイプラインが担う。「エミュレータ（実機を含む）へ
インストール・起動できる」は TASK-11.3（#246、`scripts/android/verify-aab-install.sh`）が
担う（4.4 節参照）。

本書は、`scripts/android/build-android.sh`（cargo-ndk による `fandhe-core` のみの
クロスビルド）・`scripts/android/build-aab.sh`（S2/S3、`.aab` 生成・開発署名）・
`scripts/android/verify-android-artifacts.sh`（`.so` / `.aab` 成果物の検証）・
`scripts/android/verify-aab-install.sh`（TASK-11.3、実機/エミュレータへのインストール・
起動確認）の 4 スクリプトの利用手順を扱う。

## 2. 前提環境

- `scripts/android/setup-android-env.sh` 実行済み（JDK 21.0.12+8 / Android SDK
  commandline-tools / NDK 27.3.13750724 / Gradle 9.6.1 / bundletool 1.18.3 /
  cargo-ndk 4.1.2 を導入）。セットアップ手順の詳細は
  `docs/environment/android-ndk-gradle-setup.md` 参照。
- バージョン・チェックサムは `scripts/android/versions.env` を単一の SSOT として参照する
  （個別ツールのバージョンをここに重複記載しない）。
- 本パイプラインは Linux 上で `.aab` 生成まで完結する（iOS と異なり Apple SDK 相当の
  クロスリンク制約がない）。macOS 実機・エミュレータでの追加確認は不要。
- 実機/エミュレータへのインストール・起動確認（`verify-aab-install.sh`）は端末接続が
  前提となるため、本開発環境では未接続時の fail-fast のみを担保する
  （4.4 節参照）。

## 3. 環境変数インターフェース

| 環境変数 | 既定値 | 説明 |
|----------|--------|------|
| `ANDROID_NDK_HOME` 等 | `android-env.sh` が `versions.env` から導出 | `setup-android-env.sh` 導入先を指す。`build-android.sh`・`build-aab.sh`・`verify-android-artifacts.sh` はいずれも本スクリプトを source する前提 |
| `RUST_ANDROID_TARGETS` | `aarch64-linux-android armv7-linux-androideabi x86_64-linux-android`（`versions.env`） | cargo-ndk がビルドする 3 ABI（arm64-v8a / armeabi-v7a / x86_64）に対応する rustup/cargo の triple |
| `ANDROID_MIN_API` | `24`（`versions.env`） | cargo-ndk `--platform` フラグに渡す Android 最小 API レベル |
| `FANDHE_ANDROID_PROFILE` | `release`（`build-aab.sh` のみ） | `release` のみ対応。デバッグ署名鍵付きの `bundleDebug` を既定経路にしないための意図的な制限（security.md A05 対策） |
| `FANDHE_ANDROID_ABIS` | `"arm64-v8a armeabi-v7a x86_64"`（`build-aab.sh`・`verify-android-artifacts.sh`、空白区切り） | cargo-ndk へ渡す ABI 一覧と、成果物検証の対象 ABI。同じ一覧が `-PfandheAndroidAbis` として Gradle 側の `ndk.abiFilters` にも反映される。両スクリプトが `scripts/android/lib/abis.sh` で同じように解決し、許可する ABI（arm64-v8a・armeabi-v7a・x86_64）だけの値はその ABI に絞る。未設定・空・集合外の語（カンマ区切り・glob・改行などを含む）を 1 つでも含む値は 3 ABI に倒す（集合外の語は標準エラーに警告）。CI では ABI 別のジョブが 1 ABI ずつ渡す（5 節）。計測用の `measure-*.sh`・`verify-aab-install.sh` は既定 `arm64-v8a` の別の扱い |
| `FANDHE_ANDROID_AAB_STAGE` | `all`（`build-aab.sh` のみ） | 行う段。`all` は `.so` の作成と `.aab` の生成・検証を続けて行う（従来どおり）。`so` は jniLibs を作り直して対象 ABI の `.so` を作るまで（Gradle を呼ばない）。`package` は cargo を呼ばず、既にある `target/android/jniLibs/` を消さずに `.aab` を組み立てる（jniLibs の ABI のディレクトリが対象 ABI とちょうど一致し、各 ABI の `.so` があることを先に確かめる）。それ以外の値は非 0 で終了する |
| `FANDHE_ANDROID_DEEP_LINK_HOST` | 未設定 | ディープリンク（App Links）で受ける https のホスト。設定時だけ `autoVerify` の intent-filter を manifest に重ね、Rust の許可ホストにも使う。未設定なら filter なし・URL は全件拒否。形式が不正ならビルド失敗 |

`FANDHE_ANDROID_KEYSTORE` / `FANDHE_ANDROID_KEYSTORE_PASSWORD` / `FANDHE_ANDROID_KEY_ALIAS` /
`FANDHE_ANDROID_KEY_PASSWORD`（`build-aab.sh` / `verify-aab-install.sh` 共通の
インターフェース）は `docs/operations/android-aab-signing.md` 参照。CI
（`.github/workflows/ci.yml`）へは keystore シークレットを設定しない方針のため、CI 経路は
未署名 `.aab` の生成・検証のままとなる（4 節・5 節参照）。

## 4. 使い方

### 4.1 fandhe-core のみのクロスビルド

```bash
scripts/android/build-android.sh          # debug
scripts/android/build-android.sh --release
```

対象パッケージは `fandhe-core`（rlib のみ）。TASK-1.5-S1 時点からの既存スクリプトで、
本 issue（S4）では変更していない。

### 4.2 .aab の生成（S2/S3、`build-aab.sh`）

```bash
scripts/android/build-aab.sh                                    # 未署名 .aab
FANDHE_ANDROID_KEYSTORE=/path/to/dev.jks \
FANDHE_ANDROID_KEYSTORE_PASSWORD=xxxx \
  scripts/android/build-aab.sh                                  # 開発署名済み .aab
```

`fandhe-gallery`（cdylib、TASK-1.5-S2 の Vulkan バックエンド分岐を含む。Issue #1165 で egui-proxy から移した）を 3 ABI 向けに
`cargo ndk` でビルドし、`target/android/jniLibs/` へ配置した上で
`gradle -p platforms/android :app:bundleRelease` を実行して
`platforms/android/app/build/outputs/bundle/release/app-release.aab` を生成する。
生成直後にスクリプト自身が (a) 各 ABI の `.so` 収載、(b) 要求外 ABI の混入なし、
(c) 署名有無（`FANDHE_ANDROID_KEYSTORE` の指定に応じて署名済み/未署名のいずれか）、
を検証する。開発署名鍵の生成手順・環境変数インターフェースは
`docs/operations/android-aab-signing.md`（S3、#227）参照。

`FANDHE_ANDROID_PROFILE`・`FANDHE_ANDROID_ABIS` は 3 節の環境変数インターフェース参照。

### 4.3 成果物検証（`verify-android-artifacts.sh`）

```bash
scripts/android/verify-android-artifacts.sh                    # debug（.so のみ）
scripts/android/verify-android-artifacts.sh --release           # release（.so のみ）
scripts/android/verify-android-artifacts.sh --release --aab     # release + .aab 検証
scripts/android/verify-android-artifacts.sh --release --aab --jnilibs target/android/jniLibs
                                                                # release + .aab 検証（fandhe-gallery は jniLibs の実物を検査）
scripts/android/verify-android-artifacts.sh --release --aab --jnilibs target/android/jniLibs --no-build
                                                                # cargo を呼ばず jniLibs の実物と .aab だけを検査
```

対象 ABI は `FANDHE_ANDROID_ABIS`（3 節。既定は 3 ABI）で、以下の「3 ABI」は既定のときの数。
`build-aab.sh` と同じ値を渡す（`--jnilibs` のディレクトリ・`.aab` に対象外の ABI があれば、
検証がビルドより狭いとみて非 0 で終了する）。1 ABI だけを作って検査する例（CI の ABI 別のジョブと同じ形）:

```bash
FANDHE_ANDROID_AAB_STAGE=so FANDHE_ANDROID_ABIS=arm64-v8a scripts/android/build-aab.sh
FANDHE_ANDROID_ABIS=arm64-v8a scripts/android/verify-android-artifacts.sh --release --jnilibs target/android/jniLibs
```

`--release`/`--aab` なしの `.so` 検証部分は、内部で `fandhe-core`（rlib）・
`fandhe-gallery`（cdylib）の両方を 3 ABI 向けに単一の
`cargo ndk ... build -p fandhe-core -p fandhe-gallery --lib --target-dir
target/android-verify` 呼び出しでビルドし、以下の成果物存在を確認する
（`--target-dir` で専用ディレクトリを使う理由は 4.6 節参照）。

- `target/android-verify/<triple>/<profile>/libfandhe_core.rlib`
- `target/android-verify/<triple>/<profile>/libfandhe_gallery.so`

`--lib` を明示することで、`fandhe-gallery` が併せ持つ `[[bin]]
fandhe-gallery-desktop`（native/デスクトップ向け、Android 非対応）をビルド対象から
除外する。成果物が期待パスに見つからない場合は `fail()` により標準エラーへメッセージを
出力し、非 0 で終了する。

`--jnilibs <dir>`（`--release` と併用）を付けると、`fandhe-gallery` を
`target/android-verify` で作り直さず、`build-aab.sh` が `cargo ndk -o` で書き出した
`<dir>/<abi>/libfandhe_gallery.so`（`.aab` に収載されるのと同じ実物）の 3 ABI 分の存在と
固定シンボル（`android_main`・`Java_com_fandhe_platform_*`・`nativeOnShareReceived`・
`nativeOnCameraResult`・`nativeOnDocumentScanResult`）を NDK の `llvm-nm -D --defined-only` で
検査する。`fandhe-core` の rlib は `-p fandhe-core` だけを `target/android-verify` でビルドして
3 ABI 分を確かめる。ディレクトリ・ABI 別の `.so`・固定シンボル・`llvm-nm`・`fandhe-core` の rlib の
どれかが欠ければ非 0 で終了する。`--release` なし・値なしも非 0 で終了する。失敗経路は
`bash scripts/android/tests/verify-android-artifacts-jnilibs-test.sh`（偽の cargo・cargo-ndk・
llvm-nm を使い NDK 不要）で確かめられる。`FANDHE_ANDROID_ABIS` の解決の規則は
`bash scripts/android/tests/android-abis-test.sh` で確かめられる。

`--no-build`（`--jnilibs` と併用）を付けると、cargo を呼ばず、`fandhe-core` の rlib の検査も行わずに、
jniLibs の対象 ABI の `.so` の存在と固定シンボル（`--aab` を付ければ `.aab` の検証も）だけを行う。
CI の組み立てのジョブが、ABI 別のジョブから受け取った `.so` を再検査するために使う（5 節）。
`--jnilibs` なしは非 0 で終了する。

`--aab`（本 issue、S4 で追加）を付けると、`build-aab.sh` が生成した
`platforms/android/app/build/outputs/bundle/release/app-release.aab` を対象に
独立した事後検証を行う。

- `.aab` の存在（未生成時は「先に `build-aab.sh` を実行してください」と案内して非 0 終了）
- zip 構造妥当性（`unzip -l` / `python3 -m zipfile` フォールバック）
- `base/manifest/AndroidManifest.xml` の収載
- 3 ABI 分の `base/lib/<abi>/libfandhe_gallery.so` の収載
- 対象外の ABI の `base/lib/<abi>/` が無いこと

`build-aab.sh` 自身も生成直後に同様の検証を内蔵しているが、`--aab` は
「生成済み成果物への独立した事後検証」として役割を分けている（生成ロジックの
cargo-ndk 呼び出し・Gradle 呼び出しは `build-aab.sh` 側にのみ存在し、二重管理しない）。

### 4.4 実機/エミュレータへのインストール・起動確認（TASK-11.3、`verify-aab-install.sh`）

```bash
FANDHE_ANDROID_KEYSTORE=/path/to/dev.jks \
FANDHE_ANDROID_KEYSTORE_PASSWORD=xxxx \
  scripts/android/verify-aab-install.sh
```

REQ-11 受け入れ基準「エミュレータへインストール・起動できる」を実証する。`.aab` は adb で
直接インストールできないため、Google 公式ツール bundletool
（`scripts/android/versions.env` の `BUNDLETOOL_*` が SSOT、`setup-android-env.sh` で導入）で
接続端末向けの `.apks`（split APK 集合）へ変換してからインストールする。

1. `build-aab.sh` へ委譲して開発署名済み `.aab` を生成（4.2 節と同一ロジック。二重実装しない）
2. `bundletool build-apks --connected-device`（同じ開発署名鍵で `.apks` 側も署名。
   `.aab` 自体の署名ブロックはデバイスのインストール検証には使われないため、
   インストールを通すには `.apks` 生成時にも鍵指定が必要）
3. `bundletool install-apks` でインストール
4. `adb shell am start` で起動し、`pidof` / `logcat --pid` / `dumpsys activity activities`
   による機械的起動判定（`verify-android-launch.sh`、TASK-1.6 と同じロジック）
5. `adb exec-out screencap` で証跡取得、既定では検証後に `adb uninstall`

REQ-11 が「開発用署名鍵」を明示するため、`FANDHE_ANDROID_KEYSTORE` 未設定時は
未署名 `.aab` での代替検証を行わず fail-closed で終了する。デバイス（実機/エミュレータ）
未接続時もフェーズ 2 で fail-fast する。本ホストには KVM が無くエミュレータが実用速度で
動作しないため、実機（Pixel 10a）を主経路とする。CI 組み込みは
行わない（CI runner にデバイスが存在しないため対象外）。

### 4.5 終了コード

| 状況 | 終了コード |
|------|-----------|
| 正常終了（要求した検証項目すべて確認） | `0` |
| `cargo` / `cargo-ndk` / `gradle` / `adb` 未導入、`ANDROID_NDK_HOME`・`GRADLE_HOME`・`JAVA_HOME`・`BUNDLETOOL_JAR` 不在 | `1`（前提チェックで即時 `fail()`） |
| cargo-ndk ビルド・Gradle ビルド自体が失敗（コンパイルエラー等） | `1`（`set -euo pipefail` により子プロセスの終了コードを継承） |
| ビルド成功後、期待パスに成果物が見つからない（`.so` / `.aab` いずれも） | `1`（`fail()` が該当パスを明示） |
| `.aab` 内に要求外 ABI が混入（`build-aab.sh` のみ） | `1`（stale ABI 残置の疑いとして明示） |
| 不明な引数（`verify-android-artifacts.sh` のみ） | `1`（使い方を案内して `fail()`） |
| `FANDHE_ANDROID_KEYSTORE` 未設定・デバイス未接続（`verify-aab-install.sh` のみ） | `1`（fail-closed／fail-fast） |

### 4.6 冪等性

過去に「ビルド開始直前のマーカーより新しいか」で成果物の鮮度を再検証する実装だったが、
ソース差分がなく cargo-ndk 呼び出しが実質 no-op で完了するケースで偽陽性の失敗を起こして
いたため、現在は cargo 自身の終了コードにビルド成否判定を委ね、検証は「期待パスに成果物が
存在するか」のみに絞っている（`verify-android-artifacts.sh` 冒頭コメント参照）。同一コマンドを
繰り返し実行しても同じ結果になる。`build-aab.sh` は実行のたびに `target/android/jniLibs/` を
`rm -rf` してから ABI を再配置するため、過去に広い ABI 集合で実行した際の残置 ABI が
`.aab` へ混入することもない。

`verify-android-artifacts.sh` の release 検証ビルドは `--target-dir
target/android-verify` でメインの `target/` から隔離したディレクトリを使う。
メインの `target/` を共有すると `target/<triple>/release/libfandhe_core.rlib` が
見つからない事象が CI runner 環境で再現する（`fandhe-core` は
`fandhe-gallery` の依存クレートでもあり、直前のステップ（`build-aab.sh` の
`-p fandhe-gallery -o <jniLibs dir>` 呼び出し）の影響を受けていると推測されるが、
cargo・cargo-ndk 側の詳細な原因は特定できていない。参照: PR #483）。他ステップが
一切触れない専用ディレクトリへ隔離することで、本スクリプト自身が要求したビルド結果
のみが確実に存在する状態を保証する。`target/android-verify` 自体は本スクリプトの
実行間でキャッシュとして機能するため、2 回目以降の実行では冪等性・実行速度とも
損なわれない。

### 4.7 配信サイズの計測と 20 MiB 判定（`measure-binary-size.sh`）

`bash scripts/metrics/measure-binary-size.sh <成果物パス>...` は REQ-5 の 20 MiB 判定を
**端末が受け取るサイズ**で行う（#1179 の決定、#1294）。

- 物差し: `.aab` に対し bundletool の `get-size total --dimensions=ABI` を実行し、ABI ごとの
  MAX のうち最大値を 20 MiB と比べる。判定は標準エラーに `判定 OK` / `判定 NG` で出る
  （NG でも終了コードは `0`）
- AAB ファイル自体のサイズは、CSV に参考値として残す。ファイルには配信されない
  デバッグシンボル（`BUNDLE-METADATA`）と全 ABI 分が同梱されるため、配信サイズより大きく出る
- `build-apks` は署名鍵なしで実行する。署名ブロック分の数 KB は物差しの誤差として扱う
- `.apk`・`.so` 等は端末が受け取るサイズではないため判定対象外（参考値のみ）。iOS（IPA）は対象外
- 前提: `scripts/android/setup-android-env.sh` で導入した bundletool と JDK。無いとき・bundletool が
  失敗したときは、ファイルサイズへ切り替えず終了コード `1` で終わる
- 自己チェック: `bash scripts/metrics/tests/measure-binary-size-test.sh`（偽の java を使い実機不要）

## 5. CI 統合について

debug のクロスビルド（`build-android.sh`、3 ABI）は `.github/workflows/ci.yml` の `android-env`
ジョブ（`android NDK/Gradle 導入`）が導入の検証の後に行う。後段の release の `.aab` 生成・検証は
この成果物を使わないため、`android-build` の直列の経路から外して並列にしている。

release の `fandhe-gallery` の `.so` は ABI ごとの 3 ジョブ（`android-so-arm64-v8a`・
`android-so-armeabi-v7a`・`android-so-x86_64`。名前は `android クロスビルド (<abi>)`）で並列に作る
（2026-11-30。`build-aab.sh` の cargo が 3 ABI を順にビルドし、1 ABI 約 4.5〜5 分かかっていた）。
matrix は使わない（job-level の `if` と必須チェックの context 名を固定するため）。PR でも 3 ABI の
release ビルドとシンボル検査を行う（ABI を絞らない）。各ジョブはジョブの `env` の
`FANDHE_ANDROID_ABIS` にその ABI を置き、次を行う。

1. `FANDHE_ANDROID_AAB_STAGE=so bash scripts/android/build-aab.sh`（その ABI の `.so` を
   `target/android/jniLibs/<abi>/` へ作る）
2. その ABI の検証（`verify-android-artifacts.sh`。4.6 節の対策で `fandhe-core` は専用の target-dir で
   作り直す）。イベントで引数を変える
   - pull_request: `--release --jnilibs target/android/jniLibs`。作った `.so` の実物の固定シンボルと
     `fandhe-core` の rlib を検査する
   - main への push: `--release`。`fandhe-core` と `fandhe-gallery` を `target/android-verify` で
     作り直す独立した検証
3. `scripts/android/jnilibs-digest.sh print` で `jniLibs/<abi>/` のダイジェスト（ディレクトリの下の
   ファイルの名前と中身の SHA-256 の一覧の SHA-256）をジョブの出力に出し、ディレクトリを成果物
   （`actions/upload-artifact`、名前 `android-jnilibs-<abi>`、保持 1 日）として渡す

`android-build` ジョブ（`android クロスビルド`）は 3 ジョブを `needs` に取り、次を行う。

1. `cargo ndk clippy`（workspace・arm64-v8a）
2. 3 ジョブの成果物を `actions/download-artifact` で `target/android/jniLibs/<abi>/` へ受け取る
3. `scripts/android/jnilibs-digest.sh check` で、受け取った jniLibs が 3 ABI ちょうどであり、各 ABI の
   ダイジェストがジョブの出力（成果物とは別の経路）と一致することを確かめる。期待値が空・64 桁の
   16 進以外・ABI の欠けや重複・対象外の ABI やファイルは非 0 で終了する
4. `FANDHE_ANDROID_AAB_STAGE=package bash scripts/android/build-aab.sh`（cargo を呼ばず、受け取った
   jniLibs で未署名 `.aab` を生成。keystore シークレットは CI に設定しないため、常に未署名経路を通る）
5. `.aab` の事後検証（`verify-android-artifacts.sh --release --aab --jnilibs target/android/jniLibs --no-build`）。
   受け取った 3 ABI の `.so` の固定シンボルを再検査し、`.aab` の 3 ABI の収載を確かめる

どれかの ABI のジョブが失敗すると `android-build` は skipped になる（必須チェックの
`android クロスビルド` 自体は skipped で満たされる）。不合格にするのは `ci-complete` で、
`changes` が `heavy=true` を返したときの skipped を許容しない。

| 検査 | ジョブ | main への push | pull_request |
|------|--------|----------------|--------------|
| release の cargo-ndk（`fandhe-gallery`） | ABI 別（3 並列） | 各 1 ABI・計 3 ABI | 同左 |
| `fandhe-core` の rlib | ABI 別 | `target/android-verify` で作り直して存在を確認 | 同左（`-p fandhe-core` だけ） |
| `libfandhe_gallery.so` の存在・固定シンボル 5 種（`llvm-nm -D --defined-only`） | ABI 別 | `target/android-verify` で作り直した `.so` | `target/android/jniLibs/<abi>/` の実物 |
| 成果物のダイジェストの照合（3 ABI ちょうど） | `android-build` | 確認する | 確認する |
| 受け取った 3 ABI の `.so` の存在・固定シンボル 5 種 | `android-build` | 確認する | 確認する |
| `.aab` の存在・`AndroidManifest.xml`・3 ABI の `.so` 収載・対象外の ABI の不在 | `android-build` | 確認する | 確認する |
| 欠けたとき・食い違うとき | — | 非 0 で終了 | 非 0 で終了 |

`android-build` ジョブの `timeout-minutes` は 90、ABI 別のジョブは 60 とする（初回実行時に AGP・Gradle
依存パッケージのダウンロードが発生するため）。使い捨て VM のため `~/.gradle` はジョブ間で共有されない
（導入先 `~/.fandhe/android` のみ `actions/cache` で復元し、保存は `android-env` だけが行う）。

## 6. 既知の制約・残課題

- `verify-android-artifacts.sh` と `build-android.sh` の cargo-ndk 呼び出しロジックが
  二重管理になっている件（TASK-1.5-S3 からの既知の引き継ぎ、
  `docs/architecture/android-aab-pipeline.md` 9 節でも言及）は本書・本 issue のスコープ外。
  別途 Issue で追跡するかはユーザー確認が必要なため、事実の記録のみに留める
  （`out-of-scope-tracking.md` 準拠）。
- `verify-aab-install.sh`（TASK-11.3 / #246）は本開発環境に実機・エミュレータが接続
  されていないため、デバイス検出フェーズでの fail-fast・keystore 未設定時の
  fail-closed までを担保する。実機での実インストール・起動確認は人間担当手順で行う。
- Android エミュレータ環境（`emulator` パッケージ・system-images）は、本ホストに
  KVM が無く実用速度で動作しない（TASK-1.6 / #230）ため対象外とする。実機
  （Pixel 10a）を主経路とする。
- Android 16（API 36.x）のエミュレーターでは、起動直後にアプリのプロセスが SIGSEGV で落ちる（#1270）。
  落ちるのはイメージに同梱された guest 側の Vulkan ドライバ（`vulkan.ranchu.so` の `on_vkQueueSubmit`）で、
  `-gpu` の指定（host・swiftshader_indirect・guest）を変えても避けられない。wgpu を GLES にすると動くため、
  エミュレーター側の制約とみている。エミュレーターで確かめるときは API 34 のイメージを使う。

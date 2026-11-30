# Android のバーコード・QR 読み取り: ML Kit と写真選択のつなぎ方

- 対応: Issue #1570（barcode-scan の Android）。方針は #335（GMS が無い端末では `Unsupported` を返す条件で GMS 依存を許す）
- 契約の正: `crates/fandhe-cap-barcode-scan/src/contract.rs`（結果の形・失敗の区別・守る範囲）。本書は Android 固有の決定だけを書く
- 状態: 実装済み（#1705）。ML Kit の依存は利用者の承認の記録の範囲（`com.google.mlkit:barcode-scanning` 17.3.0 だけ）で足した
- 形は文字認識の Android（`android-image-recognition.md`）と同じ。違う所と共有する所は 8 節

## 1. 範囲

写真選択（`fandhe-cap-photo-picker`）で選んだ画像 1 枚のバーコード・QR を読み、中身の文字列の一覧を返す。iOS・macOS・Web と同じ範囲で、
カメラのライブ読み取り・位置枠・形式の絞り込み・形式名の返却は扱わない。

Android には画像のバーコード検出の公開 API が無い（対応表 `docs/device/capabilities/barcode-scan.json` の note）。
ML Kit Barcode Scanning を使い、GMS が無い・使えない端末では `Unsupported` を返す。

## 2. 決定の要約

| 項目 | 決定 | 理由 |
| --- | --- | --- |
| 使う package | bundled の `com.google.mlkit:barcode-scanning` 17.3.0 | 画像を渡して複数のコードを返す API を持ち、モデルが APK に入る。候補の比較は 3 節 |
| GMS の判定 | 読み取りの前に `GoogleApiAvailability.isGooglePlayServicesAvailable` を見て、`SUCCESS` 以外は `Unsupported`。更新ダイアログは出さない | document-scan・activity-recognition・文字認識と同じ方針（#335）。bundled 版が GMS 無しで動くかは未確認のため、確かめていない経路を成功に使わない |
| 写真の受け取り | 写真選択の `present_android_photo_picker(deliver)`（#1700）へ要求ごとの受け取りを登録する | iOS の `present_ios_photo_picker` と同じ形。写真選択の crate に手を入れない |
| 公開入口 | iOS と同じ begin / poll / discard（`begin_barcode_scan` 等）を Android でも返す。同期の `platform_barcode_scan` は Android では `Unsupported` のまま | 写真選択も ML Kit も結果がコールバックで届き、同期の入口では実機能に届かない |
| 要求の追跡 | 既存の `driver::bridge`（`RequestSlot`・`SCREEN_OWNER`・`PUBLIC_OWNER`）を iOS と共用する | 持ち主の区別・busy・未取得の結果の扱いを新しく書かない |
| 画像の向き | 向きを渡さない（`InputImage.fromBitmap(bitmap, 0)`）。EXIF は読まない | iOS の `.m` も向きを渡さず Vision へ渡している。返すのは中身の文字列だけで位置枠を返さない。読めるかどうかの OS ごとの違いは守らない範囲（`contract.rs`） |
| 期限 | 掛けない | 他の OS と同じ（`contract.rs` の守らない範囲） |

## 3. 依存の選定

| 候補 | 版 | 画像 1 枚を渡せるか | 返す件数 | モデル | AAR |
| --- | --- | --- | --- | --- | --- |
| `com.google.mlkit:barcode-scanning`（bundled） | 17.3.0 | 渡せる（`BarcodeScanner.process(InputImage)`） | 複数（`Task<List<Barcode>>`） | APK に入る | 9.9 MB |
| `com.google.android.gms:play-services-mlkit-barcode-scanning`（unbundled） | 18.3.1 | 渡せる（同じ API） | 複数 | GMS が端末へ取得する | 0.5 MB |
| `com.google.android.gms:play-services-code-scanner`（Google code scanner） | 16.1.0 | 渡せない（公開 API は `GmsBarcodeScanner.startScan()` だけ） | 1 件（`Task<Barcode>`） | GMS の画面と一緒に GMS 側 | 0.3 MB |

- Google code scanner は GMS が出すカメラの画面で 1 件を読む API で、画像を渡す口が無い。写真選択の画像を読む本機能の範囲に合わず、
  カメラのライブ読み取りは範囲外（対応表の note）のため使わない
- unbundled 版はモデルを GMS が後から取得する。取得前の呼び出しは失敗し、非対応と区別できない一時的な状態を作る。bundled 版は初回から
  モデルがあり、この状態が無い（文字認識が bundled を選んだ理由と同じ）
- bundled 版の POM は unbundled 版（18.3.1）も直接依存に持つため、bundled を選ぶと両方が入る。unbundled の AAR はクラスだけで、
  モデルとネイティブライブラリは bundled の AAR にある
- ライセンスは 3 つとも ML Kit Terms of Service（OSS ではない。AAR に `third_party_licenses` を同梱）

## 4. 流れ

```text
画面 effect / begin_barcode_scan（Rust、描画スレッド）
  └ bridge に要求を登録（busy なら断る）
  └ present_android_photo_picker へ受け取りを登録して提示を依頼（false なら Internal("barcode_scan present") を slot へ置く）
写真選択の結果（写真選択の Java のワーカー → JNI → Rust の受け取り）
  ├ キャンセル → slot へ Ok(None)
  ├ 失敗 → slot へ写真選択の失敗を 1:1 で写した Err（iOS の scan_picked_raw と同じ写像）
  └ 選択 → validate_photo → precheck_dimensions → BarcodeScanHelper.scan を JNI で呼ぶ（すぐ戻る）
BarcodeScanHelper（Java、自前の直列のワーカー）
  └ GMS 判定 → 縮小して復号 → ML Kit process(InputImage)
ML Kit の完了（Java の完了リスナー、同じワーカー）
  └ nativeOnBarcodeScanResult(requestId, code, payloads) を 1 回だけ呼ぶ → slot へ置く → request_repaint
画面 effect / poll_barcode_scan
  └ slot から 1 回だけ取り出す
```

- 写真選択の受け取りの中では読み取りを待たない。JNI 呼び出しは Java のワーカーへ積むだけで戻り、写真選択のワーカーを塞がない
- 読み取りの入力は Rust が検査した後のバイト列だけ。Java は Uri・ファイルを開かない
- `scan` の JNI 呼び出しが失敗した（メソッド未検出・例外）ときは、結果が来ないため Rust が `Internal("barcode_scan read")` を slot へ置く
- 画像の内容・読んだ中身はログへ出さず、URL でも開かない

## 5. Java と Rust の取り決め

`BarcodeScanHelper`（機能 crate の `android/java/com/fandhe/platform/`）は static の入口 2 つだけを持つ。

- `scan(Context, long requestId, byte[] bytes, int maxSide)`: 署名 `(Landroid/content/Context;J[BI)V`。Rust は
  `fandhe_platform_android::with_activity_class` で得た Activity を渡し、Java は `getApplicationContext()` だけを使う
  （読み取りは画面を出さないため、Activity の前面・破棄の確認は要らない）
- `nativeOnBarcodeScanResult(long requestId, int code, String[] payloads)`: 要求ごとに 1 回だけ呼ぶ

| code | 意味 | `payloads` | Rust の写像 |
| --- | --- | --- | --- |
| 0 | 読めた | 非 null（0 件は「コードが無い」成功） | `normalize_payloads` を通して `Ok(Some(payloads))` |
| 1 | 非対応（GMS の判定が `SUCCESS` 以外、または ML Kit が `MlKitException.UNAVAILABLE`） | null | `Unsupported("barcode_scan")` |
| 2 | 失敗（復号できない・`OutOfMemoryError`・ML Kit のそれ以外の失敗・結果の一覧が null） | null | `Internal("barcode_scan read")` |
| 上以外 | 取り決めの外 | — | `Internal("barcode_scan read")` |

- 中身は `Barcode.getRawValue()` を ML Kit の返す順に集める。`getRawValue()` が null のコード（文字列にできない値）は除く。
  `contract.rs` の「文字列にできない値は含めない」と、iOS の `.m` が `payloadStringValue == nil` を除くのと同じ。
  コードの一覧そのものが null なら code 2 にする（0 件の成功へ畳まない。契約表 6）
- Java が詰める `payloads` に null の要素は無い。Rust は null の要素を見たら取り決めの外として `Internal("barcode_scan read")` にする
  （残りだけで成功にしない。契約表 6）
- 縮小の上限 `maxSide` は Rust の定数を正にして引数で渡す（Java に同じ値を書かない。契約表 5）。値は長辺 4096 で、文字認識の Android
  と同じ。`BitmapFactory.Options.inJustDecodeBounds` で寸法を読み、`inSampleSize`（2 の冪）で長辺を `maxSide` 以下へ落としてから
  復号する（`precheck_dimensions` を通った 64 Mi 画素の画像をそのまま ARGB で展開しない）
- 形式は絞らない（`BarcodeScannerOptions` を渡さず全形式。iOS・Web と同じ）
- 中身は trim しない（契約表 8）。空文字列の除去は Rust の `normalize_payloads` だけが行う

## 6. 並行・取り消し・期限

- 進行中の要求は 1 件。busy の判定は `driver::bridge` が持つ（画面と公開入口で共有。iOS と同じ規則）。
  写真選択が開いている間の新しい要求は、写真選択の Java（`RequestTracker`）が OS の観測で busy を返し、失敗で届く
- `discard_barcode_scan` は Rust の記録だけを空にする。写真選択の画面も ML Kit の処理も止めない。後から届いた結果は
  `RequestSlot` の id 照合で捨てる
- ML Kit の処理は取り消さない（`Task` に取り消しの口が無い）。結果は捨てるが、処理は最後まで走り、資源は 7 節のとおり解放する
- 期限は掛けない。ML Kit の完了が来ない場合は要求が残り、画面 effect は busy で断られ続け、公開入口は discard で捨てるまで
  確定しない（iOS の写真選択・文字認識の Android と同じ既知の天井）

## 7. ライフサイクルと資源

- ホストの破棄ではプロセスごと終わる（`android-process-lifecycle.md` 2.3 節）。進行中の読み取りは途中で切れ、結果は届かない。
  再生成をまたぐ要求の引き継ぎ・`reset_*`・`register_teardown()` の Android 分は足さない
- `Bitmap` は ML Kit の完了（成功・失敗の両方）まで持ち、完了リスナーの中で `recycle()` する。`process` の前に失敗した経路でも
  `recycle()` する（契約表 5・9）
- ML Kit の `BarcodeScanner`（`BarcodeScanning.getClient()`）は Java の static に 1 つだけ作り、プロセスの間使い続ける（`close()` しない）。
  プロセスの終了で OS が解放する。要求ごとに作って閉じる形にしないため、閉じ損ねの経路が無い
- Java のワーカーは 1 本の直列の `Executor`（契約表 11）。GMS 判定・復号・`process` の呼び出し・完了リスナーをすべてここで回す

## 8. 文字認識の Android（#1568）との違いと共有

| 項目 | 扱い |
| --- | --- |
| 写真選択の受け口 | 共有する。`present_android_photo_picker`（#1700）を使うだけで、写真選択の crate は触らない |
| Gradle の推移依存 | 共有される。両方の POM が `com.google.mlkit:common` 18.11.0・`play-services-basement` 18.4.0 を持ち、`vision-common`・datatransport・firebase-components も同じ系統。Gradle が 1 つに揃える。モデルとネイティブライブラリ（バーコードは `libbarhopper_v3.so`、文字認識は OCR のライブラリ）は別で、増分は足し算になる |
| GMS の判定 | 共有しない。document-scan と同じ 1 式（`isGooglePlayServicesAvailable(ctx) == ConnectionResult.SUCCESS`）を各 helper に書く。共通層へ出すほどの量が無い |
| 復号 | 共有しない。文字認識は EXIF の向き（#1699 で鏡像も）を当てるが、本機能は向きを使わず（2 節）、`inSampleSize` の縮小だけ |
| Rust の要求の追跡 | 形は同じで、各 crate の `driver::bridge` を使う（iOS と共用している既存のもの） |
| 結果コードの表 | 形は同じで、値の意味も揃える（0 成功・1 非対応・2 失敗）。Java のクラスは別 |

両方を選んだアプリでは ML Kit の共通部分が 1 つになる。どちらか一方だけを選んだアプリには、もう一方のモデル・ネイティブライブラリは入らない
（機能ごとに crate の宣言で依存を足すため。`verify-capability-scope.sh` で確かめる）。

## 9. 宣言と依存（実装の本で足す）

- `[package.metadata.fandhe.android]`: `gradle = ["com.google.mlkit:barcode-scanning:17.3.0"]`、`java = ["android/java"]`。
  アプリが使う権限は無いが、推移依存の manifest が合成で持ち込む `INTERNET`・`ACCESS_NETWORK_STATE` を `permissions` に載せる
  （文字認識と同じ。載せないと、この機能だけを選んだアプリの検査で、選ばなかった文字認識の宣言が成果物に混じったと見なされる）
- `fandhe-cap-photo-picker` への依存を Android でも張る（`Cargo.toml` の target の cfg から `target_os = "android"` を外す）。
  写真選択の Java・provider がアプリに入るのは意図どおり（Android で写真を選ぶため）
- `jni`・`fandhe-platform-android` を Android の依存に足す（workspace の既存の依存。新しい crate は増えない）
- `lib.rs` の unsafe の属性を写真選択と同じ形にする（Android は `deny(unsafe_code)`。JNI 受け口の `#[unsafe(no_mangle)]` だけ `allow`）
- driver の cfg: `bridge`・begin / poll / discard の分岐を `target_os = "ios"` から iOS・Android へ広げ、`unsupported_effect` の対象から
  Android を外す。広げた cfg に依存する import も同じ OS 集合へ揃える（契約表 7）
- 推移依存の manifest が `INTERNET`・`ACCESS_NETWORK_STATE` を持つ（`transport-backend-cct`・`transport-runtime`）。
  document-scan・文字認識の依存と同じ。実装の本で合成後の manifest を確かめ、`verify-capability-scope.sh` の結果を PR に書く
- APK の増分はネイティブライブラリ（`libbarhopper_v3.so`、AAR の展開後で arm64-v8a 約 4.9 MB・armeabi-v7a 約 3.2 MB・x86_64 約 5.9 MB）と
  モデル（tflite 3 件で約 0.9 MB）。入る ABI は `abiFilters` に従う。実装の本で実測して対応表の note に書く

## 10. 実装の分け方

| 本 | 中身 | 依存の追加 |
| --- | --- | --- |
| 1（#1704） | 本書と、#1570 の本文・子 issue | なし |
| 2（#1705） | Android の実装（`BarcodeScanHelper.java`・`src/android.rs`・driver の Android 分岐・宣言・`scripts/android/versions.env`・対応表） | ML Kit（承認の後） |

- 写真選択の受け口（文字認識の設計 7 節の 2 本目）は #1700 で main に入っているため、本機能では本を立てない
- 2 本目が目安（`docs/operations/pr-size.md`）を明らかに超える見込みなら、Java・JNI（`android.rs`）と driver の配線・対応表で分ける

## 11. 守る範囲と守らない範囲

守る範囲は他の OS と同じ（1 プロセス内の要求と完了の順序、嘘の成功の禁止、バイト列と `Bitmap` の解放、読んだ中身と画像をログへ出さないこと）。
Android で加わる守らない範囲:

- GMS が無い・古い・無効な端末での読み取り（`Unsupported` を返す）
- 実行中の読み取りの取り消し（結果は id 照合で捨てる。処理は最後まで走る）
- ML Kit の完了が来ない場合の回収（期限を掛けない）
- ホストの破棄で切れた要求の結果（プロセスごと終わる）
- 縮小（長辺 4096）で小さくなったコードが読めないこと、OS・ML Kit の版ごとの検出結果・順序の違い

## 12. 未確認

- bundled 版が GMS の無い端末で動くか。動くと分かっても、方針（#335）を変えるまでは GMS の判定を外さない
- bundled 版で `MlKitException.UNAVAILABLE` が実際に返るか（返れば code 1 に写す。返らなくても写像は残す）
- APK の増分（2 本目と実機確認 #554）
- ML Kit の完了リスナーが要求ごとに必ず 1 回呼ばれるか（成功・失敗のどちらか）。公式文書の `Task` の契約に従う前提で、
  2 本目で fake を使わずエミュレータで 1 度通す（契約表 5）

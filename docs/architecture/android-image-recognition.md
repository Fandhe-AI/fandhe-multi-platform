# Android の画像の文字認識: ML Kit と写真選択のつなぎ方

- 対応: Issue #1568（image-recognition の Android）。方針は #335（GMS が無い端末では `Unsupported` を返す条件で GMS 依存を許す）
- 契約の正: `crates/fandhe-cap-image-recognition/src/contract.rs`（結果の形・失敗の区別・守る範囲）。本書は Android 固有の決定だけを書く
- 状態: 実装済み（#1697。反転を含む EXIF の向きは #1699）。Android 実機での確認は #13。ML Kit の依存は #1697 で利用者の承認を得て足した（`AGENTS.md`「依存クレートの無断追加」）

## 1. 範囲

写真選択（`fandhe-cap-photo-picker`）で選んだ画像 1 枚の文字を OCR し、行の一覧を返す。iOS・macOS・Windows と同じ範囲で、
位置枠・顔・矩形・カメラのリアルタイム入力は扱わない。

Android には OS 標準の画像 OCR の公開 API が無い（対応表 `docs/device/capabilities/image-recognition.json` の note）。
ML Kit Text Recognition v2 を使い、GMS が無い・使えない端末では `Unsupported` を返す。

## 2. 決定の要約

| 項目 | 決定 | 理由 |
| --- | --- | --- |
| 使う package | bundled の `com.google.mlkit:text-recognition-japanese` | モデルが APK に入り、初回でもモデルの取得待ちが無い。日本語のモデルはラテン文字も読む（AAR のモデル名が `japanese_and_latin`）ため、ラテン文字用の `text-recognition` は足さない |
| GMS の判定 | OCR の前に `GoogleApiAvailability.isGooglePlayServicesAvailable` を見て、`SUCCESS` 以外は `Unsupported`。更新ダイアログは出さない | document-scan・activity-recognition と同じ方針（#335）。bundled 版が GMS 無しで動くかは未確認のため、確かめていない経路を成功に使わない |
| 写真の受け取り | 写真選択の Android にも、iOS と同じ「要求ごとの受け取りの登録」を足して使う | iOS の文字認識・バーコード読み取りが PHPicker の受け口を共有する形（`crates/fandhe-cap-photo-picker/src/pending.rs`）と揃える。バーコード読み取りの Android（#1570）も同じ受け口を使う |
| 公開入口 | iOS と同じ begin / poll / discard（`begin_image_recognition` 等）を Android でも返す。同期の `platform_image_recognition` は Android では `Unsupported` のまま | 写真選択も ML Kit も結果がコールバックで届き、同期の入口では実機能に届かない |
| 要求の追跡 | 既存の `driver::bridge`（`RequestSlot`・`SCREEN_OWNER`・`PUBLIC_OWNER`）を iOS と共用する | 持ち主の区別・busy・未取得の結果の扱いを新しく書かない |
| 期限 | 掛けない | 他の OS と同じ（`contract.rs` の守らない範囲） |

## 3. 流れ

```text
画面 effect / begin_image_recognition（Rust、描画スレッド）
  └ bridge に要求を登録（busy なら断る）
  └ 写真選択へ「受け取り」を登録して提示を依頼（present_android_photo_picker、本書 §7 の 2 本目）
写真選択の結果（写真選択の Java のワーカー → JNI → Rust の受け取り）
  ├ キャンセル → slot へ Ok(None)
  ├ 失敗 → slot へ写真選択の失敗を 1:1 で写した Err
  └ 選択 → validate_photo → precheck（辺・画素数）→ EXIF の向きを読む → ImageRecognitionHelper.recognize を JNI で呼ぶ（すぐ戻る）
ImageRecognitionHelper（Java、自前の直列のワーカー）
  └ GMS 判定 → 縮小して復号 →（反転があれば）左右反転 → ML Kit process(InputImage、回転角つき)
ML Kit の完了（同じワーカーが Tasks.await で待つ。待つ間、次の要求は始まらない）
  └ nativeOnImageRecognitionResult(requestId, code, lines) を 1 回だけ呼ぶ → slot へ置く → request_repaint
画面 effect / poll_image_recognition
  └ slot から 1 回だけ取り出す
```

- 写真選択の受け取りの中では OCR を待たない。JNI 呼び出しは Java のワーカーへ積むだけで戻り、写真選択のワーカーを塞がない
- OCR の入力は Rust が検査した後のバイト列だけ。Java は Uri・ファイルを開かない
- 画像の内容・認識した文字はログへ出さない

## 4. Java と Rust の取り決め

`ImageRecognitionHelper`（機能 crate の `android/java/com/fandhe/platform/`）は static の入口 2 つだけを持つ。

- `recognize(Context, long requestId, byte[] bytes, int maxSide, int degrees, boolean mirror)`: 署名
  `(Landroid/content/Context;J[BIIZ)V`。Rust は
  `fandhe_platform_android::with_activity_class` で得た Activity を渡し、Java は `getApplicationContext()` だけを使う
  （OCR は画面を出さないため、Activity の前面・破棄の確認は要らない）
- `nativeOnImageRecognitionResult(long requestId, int code, String[] lines)`: 要求ごとに 1 回だけ呼ぶ

| code | 意味 | `lines` | Rust の写像 |
| --- | --- | --- | --- |
| 0 | 認識できた | 非 null（0 件は「文字が無い」成功） | `normalize_lines` を通して `Ok(Some(lines))` |
| 1 | 非対応（GMS の判定が `SUCCESS` 以外、または ML Kit が `MlKitException.UNAVAILABLE`） | null | `Unsupported("image_recognition")` |
| 2 | 失敗（復号できない・`OutOfMemoryError`・ML Kit のそれ以外の失敗・結果が null） | null | `Internal("image_recognition ocr")` |
| 上以外 | 取り決めの外 | — | `Internal("image_recognition ocr")` |

- 縮小の上限 `maxSide` は Rust の定数を正にして引数で渡す（Java に同じ値を書かない。契約表 5）。値は長辺 4096 で、
  iOS の `.m` が HEIC を変換する長辺と同じ。`BitmapFactory.Options.inJustDecodeBounds` で寸法を読み、`inSampleSize` で
  長辺を `maxSide` 以下へ落としてから復号する（`precheck` を通った 64 Mi 画素の画像をそのまま ARGB で展開しない）
- 向きは Rust が EXIF を読んで決める（`src/android.rs` の `exif_orientation`・`exif_transform`。`image` crate の読み取りを使い、
  変換の表は `image` の `apply_orientation` と突き合わせるテストで固定する）。EXIF が無い・読めないときは 1（そのまま）。
  渡すのは「先に左右反転するか」`mirror` と「その後に時計回りに回す角度」`degrees` の 2 つ（#1699）

  | EXIF | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 |
  | --- | --- | --- | --- | --- | --- | --- | --- | --- |
  | `mirror` | 偽 | 真 | 偽 | 真 | 真 | 偽 | 真 | 偽 |
  | `degrees` | 0 | 0 | 180 | 180 | 270 | 90 | 90 | 270 |

- Java は `mirror` が真なら `Matrix.preScale(-1, 1)` の `Bitmap.createBitmap` で左右反転した `Bitmap` を作り、回転は
  `InputImage.fromBitmap(bitmap, degrees)` に任せる。反転を回転だけで近似しない（2・4・5・7 で文字が鏡像になる）
- 行は `Text.getTextBlocks()` → `TextBlock.getLines()` → `Line.getText()` の順に集める。順序は ML Kit の返す順
- 失敗を 0 行の成功へ畳まない。`lines` に null の要素があれば code 2 にする（契約表 6）
- LANGUAGE_UNAVAILABLE は Android では返さない。日本語のモデルは APK に入っている

## 5. 並行・取り消し・期限

- 進行中の要求は 1 件。busy の判定は `driver::bridge` が持つ（画面と公開入口で共有。iOS と同じ規則）。
  写真選択が開いている間の新しい要求は、写真選択の Java（`RequestTracker`）が OS の観測で busy を返し、失敗で届く
- `discard_image_recognition` は Rust の記録だけを空にする。写真選択の画面も ML Kit の処理も止めない。後から届いた結果は
  `RequestSlot` の id 照合で捨てる
- ML Kit の処理は取り消さない（`Task` に取り消しの口が無い）。結果は捨てるが、処理は最後まで走り、資源は §6 のとおり解放する
- 期限は掛けない。ML Kit の完了が来ない場合は要求が残り、画面 effect は busy で断られ続け、公開入口は discard で捨てるまで
  確定しない（iOS の写真選択と同じ既知の天井）

## 6. ライフサイクルと資源

- ホストの破棄ではプロセスごと終わる（`android-process-lifecycle.md` 2.3 節）。進行中の OCR は途中で切れ、結果は届かない。
  再生成をまたぐ要求の引き継ぎ・`reset_*`・`register_teardown()` の Android 分は足さない
- `Bitmap` は ML Kit の完了（成功・失敗の両方）まで持ち、`run` の `finally` の 1 か所で `recycle()` する。`process` の前・
  結果の収集で失敗した経路（`OutOfMemoryError` を含む）でも同じ `finally` で解放し、code 2 で 1 回だけ返す（契約表 5・9）
- 左右反転では、反転後の `Bitmap` ができた時点で元の `Bitmap` を `recycle()` する（`createBitmap` が同じものを返したときは除く）。
  反転に失敗したときも元は上の `finally` で `recycle()` し、code 2 で返す。同時に持つのは反転の間の 2 枚まで（#1699）
- ML Kit の `TextRecognizer` は Java の static に 1 つだけ作り、プロセスの間使い続ける（`close()` しない）。プロセスの終了で OS が
  解放する。要求ごとに作って閉じる形にしないため、閉じ損ねの経路が無い
- Java のワーカーは 1 本の直列の `Executor`（契約表 11）。GMS 判定・復号・`process` の呼び出しと、その完了を
  `Tasks.await` で待つところまでをすべてここで回す。前の `Task` が終わるまで次の要求の `process` を始めないため、共有の
  `TextRecognizer` に `process` が重ならない（discard の直後に次を選んだときも同じ。discard した要求の結果は §5 のとおり捨てる）

## 7. 実装の分け方

| 本 | 中身 | 依存の追加 |
| --- | --- | --- |
| 1 | 本書と、#1568 の本文・子 issue | なし |
| 2 | 写真選択の Android に要求ごとの受け取りの登録を足す（`present_android_photo_picker`。`pending.rs` を Android でも使い、id の発行元を 1 つにして写真選択自身の slot と重ならないようにする）。写真選択の挙動は変えない | なし |
| 3 | 文字認識の Android（`ImageRecognitionHelper.java`・`src/android.rs`・driver の Android 分岐・宣言・`scripts/android/versions.env`・対応表） | ML Kit（承認の後） |

- 2 本目はバーコード読み取りの Android（#1570）と共有する。先に入った方の PR が作り、後の方は使うだけにする
- 3 本目が目安（`docs/operations/pr-size.md`）を明らかに超える見込みなら、Java・JNI（`android.rs`）と driver の配線・対応表で分ける

## 8. 宣言と依存

- `[package.metadata.fandhe.android]`: `gradle = ["com.google.mlkit:text-recognition-japanese:16.0.1"]`、`java = ["android/java"]`、
  `permissions` に `INTERNET`・`ACCESS_NETWORK_STATE`（次の項の推移依存が持ち込む 2 つ。アプリの処理は使わない）
- `fandhe-cap-photo-picker` への依存を Android でも張る（`Cargo.toml` の target の cfg から `target_os = "android"` を外す）。
  写真選択の Java・provider がアプリに入るのは意図どおり（Android で写真を選ぶため）
- `jni`・`fandhe-platform-android` を Android の依存に足す（workspace の既存の依存。新しい crate は増えない）
- 推移依存の manifest が `INTERNET`・`ACCESS_NETWORK_STATE` を持つ（`transport-backend-cct`・`transport-runtime`）。
  document-scan の依存と同じ。合成で必ず入るため宣言に載せる（載せないと `verify-capability-scope.sh` が、同じ権限を
  宣言する他の機能の混入と判定する）
- APK の増分は実測で arm64-v8a の 1 ABI 分が約 14.1 MB（OCR のネイティブライブラリ `libmlkit_google_ocr_pipeline.so` 約 11.1 MB、
  モデルの assets 約 2.6 MB、dex 約 0.4 MB）。ML Kit の `.so` は ABI ごとに入るため、ABI を絞らない APK では 4 ABI 分で約 44 MB 増える

## 9. 守る範囲と守らない範囲

守る範囲は他の OS と同じ（1 プロセス内の要求と完了の順序、嘘の成功の禁止、バイト列と `Bitmap` の解放、認識した文字と画像をログへ出さないこと）。
Android で加わる守らない範囲:

- GMS が無い・古い・無効な端末での文字認識（`Unsupported` を返す）
- 実行中の OCR の取り消し（結果は id 照合で捨てる。処理は最後まで走る）
- ML Kit の完了が来ない場合の回収（期限を掛けない）
- ホストの破棄で切れた要求の結果（プロセスごと終わる）
- OS・ML Kit の版ごとの認識結果・行の分け方・順序の違い

## 10. 未確認

- bundled 版が GMS の無い端末で動くか。動くと分かっても、方針（#335）を変えるまでは GMS の判定を外さない
- 日本語の精度（実機確認 #13）。APK の増分は §8 の実測
- ML Kit の `Task` が要求ごとに必ず完了するか（成功・失敗のどちらか）。公式文書の `Task` の契約に従う前提で、
  エミュレータ（GMS あり）で成功の経路を fake なしで通した（#1697）。失敗の経路は実機確認 #13 で見る

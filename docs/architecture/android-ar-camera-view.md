# Android の AR のカメラ映像: ARCore の CPU 画像を `ar` のセッションから出す

- 対応: Issue #1571（ar-camera-view の Android）。方針は #335（GMS が無い端末では `Unsupported` を返す条件で GMS 依存を許す）
- 契約の正: `crates/fandhe-cap-ar/src/contract.rs`（`ArTracking::read_frame` とモジュール doc の「カメラ映像」節）。
  本書は Android 固有の決定だけを書く
- 前提: `ar` の Android（`docs/architecture/android-ar.md`、実装 #1709）。`Session`・ワーカー・許可・ライフサイクル・解放は
  そのまま使い、本書は映像を足す所だけを決める
- 状態: 設計（#1714）。実装は #1715

## 1. 範囲

iOS と同じく、追跡の値が届いている間、同じセッションの最新のカメラ映像を長辺 320 ピクセル以下で `ar_show` の 3 行の上に出す。
画面（`fandhe-core` の `ar_show`）と driver（`driver.rs` の `read_frame` の呼び出し・`to_pixels` の検査・`apply_frame`）は
main にあり、触らない。足すのは Android の `read_frame` の実装だけ。

3D 物体・水平面の輪郭・アンカーの描画、映像の向きの補正、`ArCoreApk` の導入の誘導は扱わない（11 節）。

## 2. 決定の要約

| 項目 | 決定 | 理由 |
| --- | --- | --- |
| セッション | `ar` の `Session`・ワーカー・33 ms の `update` をそのまま使う。映像のために別のセッション・タイマー・リスナーを足さない | iOS と同じく AR のセッションを 2 本持たない。カメラは 1 本の `Session` しか持てない |
| 映像の元 | `update()` が返した `Frame` の `acquireCameraImage()`（`YUV_420_888` の CPU 画像） | GL のテクスチャを読み戻す（`glReadPixels`）より単純で、ワーカーのオフスクリーン EGL を描画に使わずに済む |
| 取る場所 | `update` の直後に同じワーカー・同じ処理の中で取り、Rust へ渡し終えたら `Image.close()` する | `Frame` は次の `update` までしか使えない。OS の画像を処理の外で持たない（契約表 5） |
| Rust への渡し方 | Java が native の受け口 `nativeOnArFrame` を呼び、3 面の direct buffer を渡す。Rust がその呼び出しの中で `downscale_yuv420` で縮めて写しを持つ | camera-preview-stream の Android（`CameraPreviewHelper.java` と `src/android.rs` の `nativeOnCameraPreviewFrame`）と同じ部品・同じ形。Java に生の面の写し（640×480 で約 460 KB）を持たせない |
| `read_frame` | Rust が持つ写しを、直前の `read` の `epoch` と照合して複製で返す | `Frame` はワーカーにしか無く、描画スレッドの `read_frame` から OS の画像に触れない。複製にするのは、`None` を返すと driver が表示中の映像を消すため（`apply_frame(None)`） |
| 変換の頻度 | `read_frame` が直近 1000 ms（`MAX_AGE_MS`）以内に呼ばれているときだけ、`update` ごと（33 ms）に縮める | 映像を読む画面が無いとき（`ar` の数値だけの利用）に縮めない。間隔の定数を Java に複製しない（契約表 5） |
| CPU 画像の解像度 | 既定の `CameraConfig` のまま選ばない | 長辺 320 へ縮めるので元の解像度を選ぶ理由が無い。`CameraConfig` を変えると `ar` の追跡に影響しうる |
| 依存 | 足さない | ARCore 1.57.0・`jni`・`fandhe-platform-android`・`fandhe-device` は main にある |

## 3. 流れ

```text
ワーカー（Java、ar の 33 ms の update）
  └ Session.update() → 追跡の値を保持値へ書く（ar のまま。同じロックの中で epoch を控える）
  └ 映像: Frame.acquireCameraImage() → 形式と面を検査 → nativeOnArFrame(epoch, 寸法, 3 面) → finally で Image.close()
Rust の受け口（ワーカーのスレッドで同期に呼ばれる）
  └ 変換の頻度の条件を満たさなければ何もしない
  └ downscale_yuv420 で縮める（ロックの外）→ 停止の回数が変わっていなければ (epoch, 受信時刻, 写し) を保持
driver の 100 ms の pull（描画スレッド）
  └ AndroidAr::read → 値ありなら、その epoch を控える
  └ AndroidAr::read_frame → 控えた epoch と写しの epoch が一致し、写しが 1000 ms 以内なら複製を返す。他は None
driver の立ち下がり・失敗（AndroidAr::stop）・背景（nativeOnArBackground(true)）
  └ 写し・控えた epoch・変換の頻度の記録を捨てる
```

## 4. Java と Rust の取り決め

`ArHelper` に native の受け口を 1 つ足す。

| 受け口 | 署名 | 呼ぶ所 |
| --- | --- | --- |
| `nativeOnArFrame(long epoch, int width, int height, ByteBuffer y, int yRowStride, ByteBuffer u, ByteBuffer v, int uvRowStride, int uvPixelStride)` | `(JIILjava/nio/ByteBuffer;ILjava/nio/ByteBuffer;Ljava/nio/ByteBuffer;II)V` | ワーカーの `update` の中、保持値を書いた後でロックの外 |

Java の決まり:

- 映像を取るのは、`update` が保持値を書いた（世代・状態・背景の照合を通った）ときだけ。照合で戻る経路・`update` の例外の経路では取らない
- `epoch` は保持値を書いたのと同じロックの中で読んだ値を渡す
- 渡すのは `getFormat()` が `ImageFormat.YUV_420_888`、面が 3 つ、Y の pixel stride が 1、U と V の pixel stride・row stride が
  等しい画像だけ。他は映像なし（camera-preview-stream と同じ検査）
- 各面は `getBuffer().slice()`（position から remaining 分。U と V が 1 つの割り当てを共有する端末で先頭から読まないため）で渡す。
  必要長の検査は Rust の `downscale_yuv420` が行う
- `Image.close()` は `finally` で必ず呼ぶ。native の受け口から戻った後に閉じる
- `acquireCameraImage()` の例外（`NotYetAvailableException`・`DeadlineExceededException`・`ResourceExhaustedException`・その他）と
  検査の不合格は映像なしで、追跡の失敗にしない。ログへは例外の型名も出さない（毎フレーム出うるため）

Rust の決まり（`src/android.rs`）:

- 受け口は `unsafe` を direct buffer から slice を作る所だけに閉じる（camera-preview-stream の受け口と同じ根拠。slice は呼び出しの間だけ使う）。
  null・direct でないバッファ・負の寸法と stride・`downscale_yuv420` の不合格は映像なし
- 写しは長辺 `PREVIEW_MAX_SIDE`（320）以下の RGBA8 の `ScaledFrame`。driver の `to_pixels` がもう一度寸法と長さを検査する
- 写しと控えた epoch と変換の頻度の記録と停止の回数は、受け口（static）から届くようプロセスで 1 つの `Mutex` に置く。
  縮める処理はロックの外で行い、格納の前に停止の回数を照合する（停止の後に届いた写しを残さない）
- `read` は `ArHelper.read` が値あり（1）を返したときだけ `out[2]` の epoch を控え、他は控えを消す
- `read_frame` は控えた epoch と写しの epoch が一致し、受信から `MAX_AGE_MS` 以内のときだけ複製を返す。呼ばれた時刻を変換の頻度の記録に書く
- 受信時刻は `Instant`（単調時計。契約表 3）

## 5. 世代・停止・背景

`epoch` は `ArHelper` が (再)開始（`start` による `resume` と、背景から戻った後の `resume`）のたびにプロセスの中で 1 進める値で、
戻らない。写しの世代の照合はこれで足りる。

- 停止の後に始めた新しいセッションは新しい epoch になる。ワーカーは直列なので、古い `update` の写しは新しいセッションの
  `resume` より前に届き、epoch が合わずに捨てられる
- 背景から戻ると epoch が進むので、背景の前の写しは出ない
- `AndroidAr::stop` は写し・控えた epoch・変換の頻度の記録を捨て、停止の回数を進める。ワーカーで縮めている途中の写しは
  格納の前の照合で捨てる
- `nativeOnArBackground(true)` は写しを捨てる（背景の間は Java の `read` が値なしを返すので `read_frame` は呼ばれない。メモリを持ち続けない）
- 失敗は Java が保持値を捨てて `read` が失敗を返し、driver が `stop` を呼ぶので、上の停止と同じに捨てる
- 停止・失敗・背景のどれでも、直前の映像は画面に残らない（driver が `read_frame` を呼ばず、`apply_frame(None)` を送る。main の driver のまま）

## 6. `ar` から引き継ぐ不変条件

映像は `Session` の生成・許可・ライフサイクル・解放の経路を増やさない。#1709 の自動レビューで繰り返し突かれた次の 4 点は
`ArHelper` に実装済みで、実装の本はこれらの経路を変えない。変えるなら先に本書と `android-ar.md` を直す。

- 許可を出せるかは、ホストの `onResume` を受けた後の自前の印（`resumed`）で判定する（`Lifecycle` の状態を見ない）
- `Session` を閉じるときは `pause` の成否によらず `close` を試す
- 閉じ損ねた `Session` は上書きせず `unreleased` に残し、`stop`・失敗・次の開始のたびに閉じ直す。閉じるまで次の開始を失敗にする
- 許可の結果は要求を出した時の世代と照合し、違えば捨てて今の要求を許可の状態から評価し直す

映像で加わる資源は CPU 画像だけで、`update` の処理の中で取って閉じる。`Session` の `close` はワーカーの別の処理なので、
閉じる時点で開いた画像は残らない。

## 7. 宣言と依存

- 宣言は `ar` の本で足したものを使う（`ar-camera-view` は対応表の `crate` キーで `ar` を指す）。権限・features・meta-data・components は増やさない
- 依存は増やさない（2 節）。`downscale_yuv420` は `fandhe-device` の `camera_preview_stream` にある

## 8. 試験

ホストの試験で固める純関数:

- 受け口の面から写しを作る関数（camera-preview-stream の `frame_from_planes` と同じ形）: 正しい面で長辺 320 以下になる・負の寸法と stride・
  短い面は映像なし
- `read_frame` の選び方: epoch の一致・不一致・控えなし、受信から 1000 ms を超えた写し
- 変換の頻度: `read_frame` が呼ばれていない・1000 ms を超えて呼ばれていないときは縮めない
- 停止の後に届いた写しを格納しない（停止の回数の照合）、停止・背景で写しと控えを捨てる

driver の側（値ありの読み取りでだけ `read_frame` を呼ぶ・不正な写しは映像なし・停止で映像を消す）は main の試験が固めている。

## 9. 実装の分け方

| 本 | 中身 | 依存の追加 |
| --- | --- | --- |
| 1（#1714） | 本書と、`android-ar.md` 8 節・`contract.rs` の「カメラ映像」節の書き直し、#1571 の本文・子 issue | なし |
| 2（#1715） | `ArHelper.java` の映像の取得と `nativeOnArFrame`、`src/android.rs` の受け口・写しの保持・`read_frame`・`read` での epoch の控え・停止と背景での破棄、8 節の試験、対応表 `ar-camera-view` の Android のセル | なし |

2 本目は Java 約 40 行・Rust 約 150 行（試験を含む）の見込みで、目安（`docs/operations/pr-size.md`）に収まる。

## 10. 守る範囲

- 嘘の映像を出さない: 形式違い・未着・検査不合格は映像なしで、成功にも失敗にもしない
- OS の画像を `update` の処理の外で持たない。`Image.close()` を全経路で呼ぶ
- 古い世代の映像を出さない: 停止・失敗・背景・(再)開始をまたいだ写しは epoch と停止の回数で捨てる
- 映像の失敗で追跡を止めない（映像は付け足しで、`ar` の値と失敗の三値を変えない）
- 映像・例外をログへ出さない

## 11. 守らない範囲

- 映像の向き（CPU 画像はセンサーの向きのまま。iOS と同じく回さない）
- 表示のなめらかさと遅れ（最大 100 ms の pull と 33 ms の `update`。表示は最大 10 fps）
- 映像と数値が同じフレーム由来であること（同じ `update` の値だが、`read` と `read_frame` の間に次の `update` が入りうる）
- 色の厳密さ（`downscale_yuv420` は BT.601 full range とみなす。CPU 画像の色域は確かめない）と解像度の指定
- 3D 物体・水平面の輪郭・アンカーの描画
- `read_frame` の呼び出しが途切れてから 1000 ms の間に縮める無駄
- Google Play Services for AR の導入・更新の誘導と、GMS・Play Store の無い端末（`ar` と同じく `Unsupported`）

## 12. 未確認

- 既定の `CameraConfig` の CPU 画像の解像度（多くの端末で 640×480 とされるが、端末ごとに違いうる）。実装の本で
  エミュレータか実機で 1 度測り、PR に書く
- `acquireCameraImage()` の画像の U・V の並び（pixel stride が 2 の交互配置か）。どちらでも `downscale_yuv420` が受けるので困らない
- エミュレータ（Google Play 入りのイメージ）の ARCore で映像まで出るか。出なければ `Unsupported` までを PR に書き、映像は
  実機確認（#1000）で見る

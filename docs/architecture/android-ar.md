# Android の AR 表示: ARCore のセッションと追跡の数値

- 対応: Issue #1569（ar の Android）。方針は #335（GMS が無い端末では `Unsupported` を返す条件で GMS 依存を許す）
- 契約の正: `crates/fandhe-cap-ar/src/contract.rs`（結果の形・三値・守る範囲）。本書は Android 固有の決定だけを書く
- 状態: 実装済み（#1702。写像の共有と原点の換算は #1707）。ARCore 1.57.0 の依存は #1702 のコメントで利用者が承認した
- 後に乗るもの: `ar-camera-view` の Android（#1571）は本書のセッションに映像を足す。共有する所は 8 節

## 1. 範囲

iOS と同じく、追跡状態・開始地点からの位置・水平面の数を `ArTracking`（`start` / `read` / `stop`）で返す。
姿勢（回転）・hit-test・アンカー・3D 物体・カメラ映像（`ar-camera-view` の範囲）は扱わない。

Android には OS 標準（AOSP）の AR API が無い（対応表 `docs/device/capabilities/ar.json` の note）。
ARCore（`com.google.ar:core`）を使い、端末に「Google Play Services for AR」が無い・古い・非対応機では `Unsupported` を返す。

## 2. 決定の要約

| 項目 | 決定 | 理由 |
| --- | --- | --- |
| 使う package | `com.google.ar:core` 1.57.0 | ARCore の SDK はこれだけ。POM の依存は `androidx.annotation` だけで、play-services の Gradle 依存を持たない |
| AR の位置づけ | AR Optional（`<meta-data android:name="com.google.ar.core" android:value="optional">`） | AR Required にすると Play Store が非対応機へアプリを配らなくなる。AR は多くの機能の 1 つ |
| 可否の判定 | `ArCoreApk.checkAvailabilityAsync` の結果を正にする。`SUPPORTED_INSTALLED` 以外で進めない。導入・更新の画面（`requestInstall`）は出さない | 端末の観測を正にする。GMS の有無を別に判定しない（`GoogleApiAvailability` のための `play-services-base` を足さない）。更新の画面を出さないのは document-scan・image-recognition と同じ |
| カメラの許可 | `android.permission.CAMERA` を実行時に要求する。待ちの間の `read` は `AwaitingPermission` | iOS と同じ。期限に数えない |
| 公開入口 | 同期の `platform_ar()` の Android 分岐が Android の実装を返す。begin / poll は足さない | `ArTracking` は開始・停止と最新値の読み戻しに分かれた pull 型で、`read` は保持値を返すだけで待たない |
| ARCore の実行場所 | 機能 crate の Java のワーカー（1 本の `HandlerThread`）に、オフスクリーンの EGL コンテキストを持たせて全部ここで呼ぶ | `Session.update()` は GL コンテキストとカメラのテクスチャが要る（無いと `MissingGlContextException`・`TextureNotSetException`）。egui の描画面とは結ばない |
| 結果コード | iOS（`fandhe_ios_ar.m`）と同じ値の表を使い、Rust の写像を iOS と共用する | 写像を 2 つ書かない |
| 原点 | (再)開始のたびに、最初の `TRACKING` の姿勢から平行移動と鉛直軸まわりの向きを取り直し、以後の位置をその座標へ写す。換算は Rust | `contract.rs` の座標（y 上・右手系・-z が前方）に揃える。ARCore の世界座標は y 上だが原点と x/z の向きが開始の姿勢と一致する保証が無い |
| 期限 | 新しく掛けない | driver の値なしの期限（`NO_READING_TIMEOUT_MS`）をそのまま使う |

## 3. 流れ

```text
driver（Rust、描画スレッド）の立ち上がり
  └ AndroidAr::start → ArHelper.start(Activity) を JNI で呼ぶ（世代を進めてワーカーへ積むだけで戻る）
ワーカー（Java、直列）
  └ checkAvailabilityAsync → SUPPORTED_INSTALLED 以外は失敗を確定
  └ 許可が無ければ UI スレッドで許可を要求（待ちの間 read は 4）→ 拒否は失敗を確定
  └ new Session → configure → setCameraTextureName → resume
  └ 33 ms ごとに update → 追跡状態・カメラの姿勢・水平面の数を保持値へ書く（変化したら nativeOnArChanged）
driver の 100 ms ごとの pull
  └ AndroidAr::read → ArHelper.read(Activity, maxAgeMs, out) で保持値を写す → Rust が原点を換算して ArSample に
driver の立ち下がり・失敗
  └ AndroidAr::stop → ArHelper.stop(Activity)（世代を進め、ワーカーで pause・close、保持値と失敗を捨てる）
```

- JNI の 3 つの入口は描画スレッドから同期に呼ばれ、ロックの中で保持値を読み書きするか、ワーカーへ積むだけで戻る。
  ARCore の呼び出しを描画スレッドで待たない
- 位置・姿勢・例外のメッセージはログへ出さない

## 4. Java と Rust の取り決め

`ArHelper`（機能 crate の `android/java/com/fandhe/platform/`）は static の入口 3 つと native の受け口 2 つを持つ。

| 入口 | 署名 | 戻り値 |
| --- | --- | --- |
| `start(Activity)` | `(Landroid/app/Activity;)I` | 0 = 受け付けた（冪等。動作中・開始中なら何もしない）、3 = 失敗（helper が無い・破棄済み） |
| `read(Activity, long maxAgeMs, double[] out)` | `(Landroid/app/Activity;J[D)I` | 下の表 |
| `stop(Activity)` | `(Landroid/app/Activity;)V` | 冪等で失敗しない |

`read` の戻り値は iOS の `fandhe_ios_ar_read` と同じ値にする。

| code | 意味 | Rust の写像 |
| --- | --- | --- |
| 0 | 値なし（未開始・可否の判定中・開始中・背景・停止後・`maxAgeMs` を超えた古い値） | `Ok(Waiting)` |
| 1 | 値あり（`out` に書く） | `tracking` が 1 なら下の換算を通して `Ok(Reading)`（換算できなければ `Ok(Waiting)`）。1 以外は位置なしの `Ok(Reading)` |
| 2 | 権限拒否 | `Err(PermissionDenied)` |
| 3 | 失敗 | `Err(Failed)` |
| 4 | 許可待ち | `Ok(AwaitingPermission)` |
| 5 | 非対応 | `Err(Unsupported)` |
| 上以外 | 取り決めの外 | `Err(Failed)` |

- `out` は長さ 8: `[tracking, planes, epoch, tx, ty, tz, fx, fz]`。`tracking` は iOS と同じ値（0 NotAvailable / 1 Normal /
  10 Initializing / 11 ExcessiveMotion / 12 InsufficientFeatures / 19 Other。Relocalizing の 13 は ARCore に無いので使わない）。
  `epoch` は 5 節の取り直しの番号、`t` は世界座標のカメラの位置、`f` はカメラの前方（`-Z` 軸）の水平成分。長さが違えば
  Java は書かずに 3 を返す
- `maxAgeMs` は Rust の定数を正にして引数で渡す（Java に同じ値を書かない。契約表 5）。値は iOS の保持値の寿命と同じ 1000 ms。
  受信の時刻は `SystemClock.elapsedRealtimeNanos()`（単調時計。契約表 3）で測る
- 写像（`start_result`・`tracking_from_code`・`read_result`）は今 `ios.rs` にある。Android の実装の本で共有のモジュールへ移し、
  iOS と Android から使う（移す前に今の挙動を `ios.rs` の試験が固めている）
- 共有する `read_result` は位置を `Option<[f64; 3]>` で受ける形に広げる。`Some` は今と同じく `checked_reading` に通し、
  不正なら標本ごと `Waiting`。`None` は検査せず位置なしの `ArReading`（追跡状態・水平面の数はそのまま）にする。
  iOS は常に `Some` を渡すので挙動は変わらない（今の `ios.rs` の試験がそのまま通ることで確かめる）。
  Android は `tracking` が 1 のときだけ換算した位置を `Some` で渡し、それ以外は `None` を渡す（`t`・`f` を読まない）
- `nativeOnArChanged()`: 追跡状態・水平面の数・値の有無・失敗が変わったときだけ呼ぶ。Rust は
  `fandhe_runtime::request_repaint()` を呼ぶ（契約表 4）。位置だけの変化では呼ばず、driver の 100 ms の pull で拾う
- `nativeOnArBackground(boolean)`: 背景へ入った（true）・戻った（false）を知らせる。Rust は driver の
  `note_backgrounded` / `note_resumed` を呼ぶ（今は iOS とテストに限った cfg を Android にも開く）

ARCore の値から `tracking` への写像:

| `Camera.getTrackingState()` | `getTrackingFailureReason()` | tracking | 位置 |
| --- | --- | --- | --- |
| `TRACKING` | — | 1 | 出す |
| `PAUSED` | `NONE` | 10 | 出さない |
| `PAUSED` | `EXCESSIVE_MOTION` | 11 | 出さない |
| `PAUSED` | `INSUFFICIENT_FEATURES` | 12 | 出さない |
| `PAUSED` | `BAD_STATE`・`INSUFFICIENT_LIGHT`・`CAMERA_UNAVAILABLE`・その他 | 19 | 出さない |
| `STOPPED` | — | 0 | 出さない |

- `PAUSED` の間の `Camera.getPose()` は最後の値で、今の位置ではない。位置を `None` にして Limited を返す（嘘の値を出さない）。
  Java は `PAUSED`・`STOPPED` で `t`・`f` を書かなくてよく、Rust は上の `None` の経路で返すので、古い値・未初期化の値が
  `checked_reading` に届いて標本ごと `Waiting` になることはない
- ARCore の初期化中（`PAUSED`・`NONE`）は `Limited(Initializing)` の値ありで、driver の値なしの期限（3 秒）に数えない。
  iOS の初期化中（ARKit の `limited(.initializing)`）が値ありで期限に数えないのと揃える。`update` が 1 度も済む前は 0（値なし）で、
  期限に数える（6 節）
- 水平面の数は `Session.getAllTrackables(Plane.class)` のうち、`getType()` が `HORIZONTAL_UPWARD_FACING` か
  `HORIZONTAL_DOWNWARD_FACING`、`getTrackingState()` が `TRACKING`、`getSubsumedBy()` が null のものを数える

開始の各段の例外・判定から失敗への写像:

| 段 | 値・例外 | 失敗 |
| --- | --- | --- |
| 可否の判定 | `UNSUPPORTED_DEVICE_NOT_CAPABLE`・`SUPPORTED_NOT_INSTALLED`・`SUPPORTED_APK_TOO_OLD` | 非対応（5） |
| 可否の判定 | `UNKNOWN_ERROR`・`UNKNOWN_TIMED_OUT`・`UNKNOWN_CHECKING`（非同期の結果に来たとき）で、`com.google.ar.core` が入っていない | 非対応（5） |
| 可否の判定 | 同上で、`com.google.ar.core` が入っている | 失敗（3） |
| 許可 | 拒否 | 権限拒否（2） |
| `new Session` | `UnavailableException` の各派生（未導入・APK が古い・SDK が古い・非対応機・導入の拒否） | 非対応（5） |
| `configure` | `UnsupportedConfigurationException` | 非対応（5） |
| `resume` | `SecurityException`（許可が後から外れた） | 権限拒否（2） |
| `resume`・`update` | `CameraNotAvailableException`（他のアプリ・他の機能がカメラを持つ等）・その他の例外 | 失敗（3） |
| EGL の用意 | 失敗 | 失敗（3） |

- 判定できない値は、Play ストアの導入サービスに繋がらない端末（GMS の無い端末・エミュレータ）で来る。導入の案内は出さない
  （AR Optional）ので、ARCore が入っていなければ動くことは無く、#335 の方針どおり非対応にする
- 失敗は次の `start` か `stop` まで `read` が返し続ける。失敗を確定する前にセッションを `pause`・`close` する（契約表 9）
- 失敗を値なし・0 枚の成功へ畳まない（契約表 6）

## 5. 原点と座標

- Java は (再)開始のたびに `epoch` を 1 進める。(再)開始は `start` による `resume` と、背景から戻った後の `resume`
- Rust（`android.rs`）は `epoch` が変わったら原点を捨て、その `epoch` で最初の `TRACKING` の値から原点を取る。
  原点は位置 `t0` と、前方の水平成分 `(fx, fz)` の向き。`(fx, fz)` の長さが 1e-3 未満（真上・真下を向いている）の値では
  原点を取らず `Waiting` を返し、次の値で取り直す
- 位置は `d = t - t0` を鉛直軸まわりに回し、原点の前方が `-z` になるようにする。y はそのまま（ARCore の y は重力の上向き）
- 換算した位置は `checked_reading` に通す（有限・`MAX_ABS_POSITION_M` 以内でなければ値なし）
- `stop` で原点を捨てる。原点は Rust のプロセス内の 1 か所（`AndroidAr` の中の `Mutex`）だけに持つ

換算は純関数にし、取り直し・回転・無効値を host の試験で固める。

## 6. 並行・停止・期限

- ワーカーは 1 本の直列の `HandlerThread`（契約表 11）。可否の判定の結果・許可の結果・`Session` の生成から `close` まで・
  33 ms ごとの `update`・背景と前景の切り替えを、すべてここへ積んで順に回す。`Session` は他のスレッドから触らない
- 保持値（tracking・位置・前方・水平面の数・受信時刻・`epoch`）と失敗と状態（停止・判定中・許可待ち・動作中・背景）は 1 つの
  ロックで守る。native の受け口はロックの外で呼ぶ
- 世代: `start` と `stop` が世代を進める。ワーカーに積んだ処理・可否の判定の結果・許可の結果は、受け取った時点の世代と
  今の世代を比べ、違えば捨てる（後から届いた `Session` は作らない・作った後なら `close` する。契約表 2）
- `stop` は停止の確定とワーカーへの閉じる処理の投入を同じロックの中で行う。閉じる処理は `stop` の世代までの `Session`
  だけを閉じ、間に入った `start` が作る新しい世代の `Session` は閉じない
- 許可の要求は UI スレッドで出す。出す直前に、世代と Activity の状態（ホストの `onResume` を受けた後で `onPause` の前・
  `isFinishing` でない）を見直す。満たさなければ要求を出さず、前景へ戻ったときにもう一度評価する（契約表 2）
- 許可の結果は要求を出した時の世代と照合する。違えば捨て、今の要求を許可の状態から評価し直す（許可済みなら進め、未許可なら要求を出す）
- 許可ダイアログによる `onPause` は背景にしない（camera-preview-stream と同じ。契約表 1）
- 期限は新しく掛けない。可否の判定・`Session` の用意から最初の `update` までにかかる時間は driver の値なしの期限（3 秒）に数える。
  許可ダイアログの待ちは数えない（`AwaitingPermission`）。最初の `update` の後は `PAUSED` でも Limited の値ありなので数えない（4 節）
- `stop` の後に、走り終わっていない `update` の結果が保持値へ書かれないよう、書く前に世代を照合する

## 7. ライフサイクルと資源

- 背景（ホストの `onPause`。許可ダイアログによるものを除く）: 動作中なら `Session.pause()`、保持値を捨て、
  `nativeOnArBackground(true)`。前景（`onResume`）: 動作中だったなら `resume`・`epoch` を進め、`nativeOnArBackground(false)`。
  ARCore の公式の使い方（`onPause` で `pause`、`onResume` で `resume`）に従い、背景でカメラを持たない
- 背景か否かは AR の状態（停止中を含む）に関係なく記録する。背景の間に `start` された `Session` は `resume` せず、
  前景に戻ったときに `resume` する
- Activity のライフサイクルへの参加は `FeatureLifecycleProvider` を継承した非公開 provider（`ArLifecycle`）を宣言の
  `components` に書く。許可の launcher は `onHostCreated` で登録する（STARTED より前の契約）
- ホストの破棄ではプロセスごと終わる（`android-process-lifecycle.md` 2.3 節）。再生成をまたぐ引き継ぎ・`reset_*`・
  `register_teardown()` の Android 分は足さない
- `Session` は `start` ごとに作り、`stop`・失敗で、`pause` の成否によらず `close` を試す。作った経路と閉じる経路を
  1 か所に集める（ワーカーの `closeSessionUpTo()`）。`close` の例外は失敗として扱い、握りつぶさない（契約表 9）。閉じられなかった `Session` は
  ワーカーに残して `stop`・失敗のたびに閉じ直し、閉じられるまで次の `start` を失敗（3）にする
- EGL のコンテキスト・1×1 の pbuffer・`GL_TEXTURE_EXTERNAL_OES` のテクスチャはワーカーに 1 組だけ作り、プロセスの間使い続ける。
  プロセスの終了で OS が解放する（要求ごとに作って壊す形にしないため、壊し損ねの経路が無い）。作る途中で失敗したら、
  current を外して作った pbuffer・コンテキストを壊し、開始の失敗（3）にする（次の `start` で作り直す）
- 33 ms の `update` の予約は動作中だけ持ち、`stop`・失敗・背景で外す

## 8. `ar-camera-view`（#1571）と共有するもの

`ar-camera-view` の Android は、本書のセッションに映像を足す（iOS と同じく `ARSession` 相当を 2 本持たない）。
`ar` の実装の本は次を変えずに残し、#1571 はそこへ足すだけにする。

- 同じ `Session`・同じワーカー・同じ 33 ms の `update`。映像のために別のセッション・タイマー・リスナーを足さない
- 映像は `update` の直後に同じワーカーで `Frame.acquireCameraImage()`（`YUV_420_888` の CPU 画像）から取り、面をワーカーの
  持つ配列へ写してから、同じ処理の中で `Image.close()` する（OS の画像を処理の外で持たない。契約表 5）。
  `NotYetAvailableException` は映像なし
- Rust の `read_frame` は `read` が値ありを返した同じ読み取りでだけ写しを引き取り、`fandhe_device::camera_preview_stream::downscale_yuv420`
  で縮める（camera-preview-stream の Android と同じ部品）
- 停止・失敗・背景・世代の交代で、保持値と同じロック・同じ場所で映像の写しも捨てる。`ar` の本は保持値を捨てる処理を 1 か所に
  まとめておく
- 宣言・依存・許可は `ar` の本で足したものを使う（`ar-camera-view` は対応表の `crate` キーで `ar` を指す）
- 映像の写しの頻度・CPU 画像の解像度（`CameraConfig`）は #1571 で決める

## 9. 宣言と依存（実装の本で足す）

- `[package.metadata.fandhe.android]`:
  - `gradle = ["com.google.ar:core:1.57.0"]`、`java = ["android/java"]`
  - `permissions = [{ name = "android.permission.CAMERA" }]`
  - `features` に `android.hardware.camera` と `android.hardware.camera.autofocus` を `required = false` で書く（CAMERA の
    権限が暗に要求する機能で、カメラの無い端末を Play Store の配布から外さないため。camera-preview-stream と同じ）
  - `application-meta-data = [{ name = "com.google.ar.core", value = "optional" }]`
  - `components` に `ArLifecycle`（provider、`exported = false`）
- AAR の manifest が足すもの: `<queries>`（`com.google.ar.core`・`com.android.vending`・
  `com.google.android.play.core.install.BIND_INSTALL_SERVICE`）、`com.google.ar.core.min_apk_version` の meta-data、
  `com.google.ar.core.InstallActivity`（`exported=false`。本書の設計では起動しない）。権限は足さない
- POM の直接依存は `androidx.annotation:annotation` 1.3.0 だけで、アプリは既に新しい版を解決している
- APK の増分は AAR の約 359 KB（ネイティブライブラリ `libarcore_sdk_c.so`・`libarcore_sdk_jni.so` が arm64-v8a で計約 170 KB）。
  実装の本で実測して対応表の note に書く
- `jni`・`fandhe-platform-android` を Android の依存に足す（workspace の既存の依存。新しい crate は増えない）
- 実装の本で合成後の manifest を確かめ、`verify-capability-scope.sh` の結果を PR に書く

## 10. 実装の分け方

| 本 | 中身 | 依存の追加 |
| --- | --- | --- |
| 1（#1701） | 本書と、#1569 の本文・子 issue | なし |
| 2（#1702） | Android の実装（`ArHelper.java`・`ArLifecycle.java`・`src/android.rs`・写像の共有と `read_result` の位置の `Option` 化・dispatch の Android 分岐・driver の背景通知の cfg・宣言・`scripts/android/versions.env`・対応表） | ARCore（承認の後） |

- 2 本目が目安（`docs/operations/pr-size.md`）を明らかに超える見込みなら、依存の要らない部分（写像の共有のモジュールへの移動と、
  5 節の換算の純関数と試験）を先の本に分ける。その本では dispatch を変えない（Android は `Unsupported` のまま）

## 11. 守る範囲と守らない範囲

守る範囲は他の OS と同じ（嘘の値を出さない・二重に開始しない・停止と失敗の全経路でセッションを止めて閉じる・古い世代の結果を捨てる・
位置と例外をログへ出さない）。Android で加わる守らない範囲:

- Google Play Services for AR の導入・更新の誘導（`Unsupported` を返す。`requestInstall` を使わない）
- GMS・Play Store の無い端末での AR（`Unsupported` を返す）
- 可否の判定・`Session` の用意が 3 秒を超えた場合（driver の期限で `NoReading`。やり直しは利用者の再操作）
- 他のアプリ・他の機能（camera-preview-stream・camera-capture 等）と同時のカメラ利用（`CameraNotAvailableException` で失敗）
- 位置の向きの厳密さ（原点の前方は最初の `TRACKING` の 1 回の値で決める）。OS 間の値の一致
- マルチウィンドウで前景のまま `onPause` を受けたときの扱い（背景と同じにセッションを止める）
- ホストの破棄で切れたセッション（プロセスごと終わる）
- 表示の遅れ（最大 100 ms の pull と 33 ms の `update`）

## 12. 未確認

- オフスクリーンの EGL（pbuffer）で `Session.update()` が通り、egui の描画（wgpu）と同じプロセスで干渉しないか。
  実装の本でエミュレータ（Google Play 入りのイメージ）で 1 度通す（契約表 5）
- `checkAvailabilityAsync` の結果がどのスレッドで届くか、`UNKNOWN_CHECKING` が非同期の結果として来るか
- 許可が外れた後の `resume` の例外が `SecurityException` か
- 33 ms より粗い `update` で追跡が保てるか（今の設計は 33 ms で回すので、確かめなくても困らない）
- エミュレータの ARCore 対応（仮想の部屋）で追跡の値まで見られるか。見られなければ `Unsupported` までを PR に書き、
  追跡の値は実機確認（#306）で見る

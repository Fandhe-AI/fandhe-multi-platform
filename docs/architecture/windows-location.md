# Windows の測位の開始・取り消し・解放（プロセス内の Geolocator）

- 対応: Issue #1208 の前段（location の Windows 実装を PowerShell の子プロセスからプロセス内の
  `Windows.Devices.Geolocation.Geolocator` へ替える。実装は別 PR）
- 対象: `fandhe-cap-location` の Windows 経路（`driver.rs` の `ensure_windows_driver`・`restart_location`・
  `stop_shared_location`、新設する `windows.rs`）。geofence は同じ測位を使うので、この形に従う
- 上位の決まり: [device-bridge-contracts.md](device-bridge-contracts.md) 類型 2・3・11、
  [windows-winrt-async.md](windows-winrt-async.md)。この文書は類型 11 の「直列キューに集約する」
  「ワーカー上で完了を待たない」「停止をキューの外から割り込ませない」を location に当てはめる

## 1. 守る範囲

- 許可の要求（`RequestAccessAsync`）は、測位を始める呼び出し元（UI スレッド）で出す
- 測位の操作（`GetGeopositionAsync`）はプロセス全体で同時に 1 つまで。再起動しても新旧の測位は並行しない
- 共有状態（`SharedLocation`）への書き込みは、その時点の世代のものだけ。再起動・停止の呼び出しが戻った後に、
  前の世代の結果は書かれない
- ワーカーは OS の操作の完了を待たない（`.get()` を使わない）。完了は `winrt_async::spawn` でキューへ積む
- 拒否・サービス無効・失敗を座標へ畳まない（今の写し方を変えない）

## 2. 許可を聞く所

`Geolocator.RequestAccessAsync` は、アプリが前面にあり UI スレッドから呼んだときにだけ同意の画面を出す
（Microsoft Learn の `Geolocator.RequestAccessAsync` の Remarks）。そのため許可の要求だけはワーカーではなく
呼び出し元で出す。

- 出す所: `platform_location()`・`begin_location()`・`location_effect`・`restart_location` の Windows 経路。
  画面から呼ばれるので UI スレッド（egui のイベントループ）で動く
- 出した操作（`IAsyncOperation<GeolocationAccessStatus>`。`Send`）はその場で待たず、`Start` 命令に入れて
  ワーカーへ渡す。完了の登録（`winrt_async::spawn`）はワーカーが行う
- サービスが無効で拒否が返り、後で有効に戻ったときの聞き直しは、ワーカーが `RequestAccessAsync` を出す。
  UI スレッドではないので同意の画面は出ず、決まっている許可を読むだけになる（未回答なら拒否。利用者が
  「再試行」を押すと UI スレッドから聞き直す）
- この形は radio-control の `begin_access`（UI スレッドで出して待たずに返る）と同じ。違いは完了の受け取りを
  自前の `SetCompleted` ではなく `winrt_async` に任せること

## 3. 部品と状態

### 3.1 世代

`SharedLocation` に世代（`u64`）を持たせる。世代を進める操作と、世代を照合して書く操作は、どちらも
`SharedLocation` 自身のロックの内側で行う。停止のために別のロックや門（フラグ）を足さない。

| 操作 | 呼ぶ所 | すること |
| --- | --- | --- |
| 世代を進めて「取得中」へ戻す | 開始・再起動（UI 側） | 世代を 1 進め、状態を `Waiting` にし、新しい世代を返す |
| 世代を進めるだけ | 停止（UI 側） | 世代を 1 進める。状態は変えない |
| 世代つきの書き込み | ワーカー・UI 側 | 渡された世代が今の世代と同じときだけ書き、書いたかを返す |

Android・Apple・Web は今の `push_fix`・`push_failure` を使い続け、世代は使わない。

### 3.2 UI 側の手順

開始・再起動・停止は、今の `WINDOWS_DRIVER` に当たる 1 つのロックの内側で次を行う。ロックの内側で送るので、
命令は世代の順にキューへ入る。`RequestAccessAsync` は待たずに戻るので、ロックの内側で呼んでよい。

- 開始・再起動
  1. ワーカーが無ければ作る（プロセスに 1 本）。作れなければ新しい世代に書いて終わる。`Geolocator` を作れない
     （位置情報の API が無い）なら `Unsupported`、スレッドを作れない・送れないなら `Failed`。失敗の後も動いている
     扱いのままで、作り直すのは次の再起動（`force`）。毎回の開始では試さない（失敗の書き直しで画面が往復しない）
  2. 世代を進めて「取得中」へ戻す（3.1）。これより後、前の世代の結果は書かれない
  3. `Geolocator::RequestAccessAsync()` を出す。`Err`（この環境に位置情報の API が無い）なら、新しい世代で
     `Unsupported` を書く。`begin_location` の「起動できなければ `Unsupported`」は今どおり共有状態を読んで返す
  4. `Start { epoch, access }`（`access` は 3 の結果）をキューへ送る
- 停止（`stop_shared_location`）: 世代を進め、`Stop` をキューへ送る。戻った後は書かれない。
  ワーカーが取り消しを処理するのを待たない

### 3.3 ワーカーの命令と状態

ワーカーはキューの受信（`recv_timeout`）だけを待つ。状態はワーカーのローカル変数に置き、ロックを持たない。
測位の間隔（5 秒）とサービスの見直しは、`recv_timeout` の期限（単調時計の `Instant`）で起こす。

| 命令 | 送り手 | 中身 |
| --- | --- | --- |
| `Start` | UI 側 | 世代と、許可の操作（または出せなかった印） |
| `Stop` | UI 側 | なし |
| `Access` | `winrt_async` | 世代と許可の結果 |
| `Position` | `winrt_async` | 世代と測位の結果、出してから完了までの経過（単調時計） |

| 状態 | 意味 |
| --- | --- |
| `Idle` | 測位していない（停止後・拒否・失敗の後） |
| `Asking { epoch, op }` | 許可の結果を待つ |
| `Waiting { epoch, due, disabled }` | 次の測位（`disabled` ならサービスの見直し）の時刻を待つ |
| `Pending { epoch }` | 測位を出したいが、前の世代の測位（`in_flight`）の終わりを待つ |
| `Measuring { epoch }` | 測位の結果を待つ |

状態と別に、出ている測位の操作 `in_flight: Option<IAsyncInfo>` を 1 つだけ持つ。測位は `in_flight` が空のとき
だけ出す。

### 3.4 遷移

| 受けたもの | 条件 | すること |
| --- | --- | --- |
| `Start` | 常に | 出ている許可の操作を `Cancel`。`in_flight` があれば `Cancel`（`in_flight` は完了が届くまで残す）。許可の操作が無ければ `Idle`。あれば `spawn` して `Asking`（`spawn` が `Err` なら `Failed` を書いて `Idle`） |
| `Stop` | 常に | `Start` と同じ取り消しをして `Idle` |
| `Access` | 世代が今の状態と違う | 捨てる |
| `Access` | 許可 | 測位へ進む（下の「測位を出す」） |
| `Access` | 拒否・サービスは有効 | `PermissionDenied` を書いて `Idle` |
| `Access` | 拒否・サービスが無効 | `ServiceDisabled` を書いて `Waiting { disabled: true }` |
| `Access` | 取り消し・失敗 | `Failed` を書いて `Idle` |
| 期限 | `Waiting { disabled: true }`・まだ無効 | 次の見直しを予約（`Waiting { disabled: true, due: 今 + 5 秒 }`） |
| 期限 | `Waiting { disabled: true }`・有効に戻った | ワーカーから `RequestAccessAsync` を出して `spawn` し `Asking`（2 節）。どちらかが `Err` なら `Failed` を書いて `Waiting { disabled: true, due: 今 + 5 秒 }`（5 秒後に聞き直す） |
| 期限 | `Waiting { disabled: false }` | 測位へ進む |
| `Position` | 常に | `in_flight` を空にする |
| `Position` | 世代と状態が一致（`Measuring`） | 結果を写して書き、`Waiting { disabled: false, due: 今 + 5 秒 }`（失敗でも測位を続ける） |
| `Position` | 世代が違う（取り消した前の測位） | 捨てる。今の状態が `Pending` なら、ここで測位を出す |

測位を出す: サービスが無効なら `ServiceDisabled` を書いて `Waiting { disabled: false, due: 今 + 5 秒 }` に戻る
（許可は済んでいるので、5 秒後に測位からやり直す。聞き直さない）。`in_flight` があれば（前の世代の測位が
まだ終わっていない）出さずに `Pending` で待ち、その `Position` を受けたときに出す。無ければ
`GetGeopositionAsyncWithAgeAndTimeout` を出して `spawn` し、`in_flight` に入れて `Measuring`。
`GetGeopositionAsyncWithAgeAndTimeout`・`spawn` のどちらかが `Err` なら、`Failed` を書いて
`Waiting { disabled: false, due: 今 + 5 秒 }` に戻る（5 秒後に出し直す。PowerShell の経路の再試行と同じ）。

失敗の後に `Idle` へ落とすのは、許可の結果が拒否・取り消し・失敗のときと、`Start` で許可の操作を `spawn`
できなかったときだけ。どれも利用者の「再試行」（UI スレッドからの開始）で聞き直す。

## 4. 期限つきの測位

- 期限は OS に渡す（`GetGeopositionAsyncWithAgeAndTimeout` の timeout に `LOCATION_TIMEOUT`）。ワーカーは期限まで
  待たず、完了（成功・失敗・期限切れ・取り消し）を `Position` で受ける
- 失敗の写し方は今の `position_failure` のまま。出した時刻から完了までの経過（単調時計）が期限以上なら
  `Timeout`、サービスが無効なら `ServiceDisabled`、それ以外は `Failed`
- ワーカー側で別の期限を持たない。`begin_location` の期限は今どおり `driver.rs` の要求追跡が持つ
- OS が期限を守らず操作が終わらないときは [windows-winrt-async.md](windows-winrt-async.md) 5 節と同じ扱い
  （6 節）

## 5. 再起動の順序

`restart_location`・`begin_location` の失敗中のやり直し・画面の「再試行」は、どれも 3.2 の開始・再起動を通る。

1. UI 側: 世代を進めて「取得中」へ戻す。この時点で前の世代の書き込みは止まる
2. UI 側: 新しい許可の操作を出し、`Start` を送る
3. ワーカー: `Start` で前の世代の許可・測位を `Cancel`。前の測位は `in_flight` に残る
4. ワーカー: 新しい許可が届いたら測位へ進む。前の測位の完了がまだなら待つ
5. ワーカー: 前の測位の `Position`（取り消し）が届くと `in_flight` が空き、新しい世代の測位を出す。
   前の測位の結果は世代が違うので書かない

この順で、#1961 の指摘（操作を出してから保存するまでの間に停止が入ると、取り消されない操作が残り新旧の
測位が並行する）は起きない。操作を出すのも取り消すのもワーカーだけで、両者がキューの上で順に処理される。

## 6. 守らない範囲と前提

- **UI スレッド以外・前面でないときの呼び出し**: 同意の画面は出ず、未回答なら拒否が返る（OS の扱い）。
  `restart_location` はどのスレッドから呼んでもよいが、Windows で同意を聞くには UI スレッドから呼ぶ
- **再起動の直後の許可の画面**: 前の世代の許可の操作は `Start` を受けてから取り消すので、短い間、新旧の
  許可の要求が同時に出ている。前の結果は世代が違うので書かない
- **終わらない測位**: 取り消しても終わらない操作は `in_flight` に残り、以後の測位は出さない（新旧を並行させない
  側に倒す）。画面は「取得中」のまま、`begin_location` は期限で `Timeout`。プロセスを起動し直すまで測位は
  戻らない（windows-winrt-async.md 5 節）
- **パッケージ ID**: パッケージ無しの素の exe で同意の画面が出るか、AppxManifest の `location` の宣言は #1208 で扱う
- **プロセスの終了**: 出ている操作は OS に任せる。`Geolocator` に閉じる順の要る資源は無い

## 7. #1961 をこの形に直すときに変えるもの

- `windows.rs` の独自スレッドと `.get()`（許可・測位とも）をやめ、ワーカー 1 本の直列キュー（3.3）にする。
  完了は `fandhe_platform_windows::winrt_async::spawn` で `Access`・`Position` として積む
- `Gate`（停止のフラグと `Condvar`）と `current` の `Mutex` をやめる。書き込みの照合は `SharedLocation` の世代
  （3.1）、停止は `Stop` 命令、間隔は `recv_timeout` にする
- `WinrtLocation::start` は UI 側の手順（3.2）にする。`RequestAccessAsync` を出して `Start` で渡すだけで、
  スレッドは作らない。ワーカーはプロセスに 1 本で、`ensure_windows_driver` が初回に作る
- `ensure_windows_driver` の `reset_to_waiting` と `push_failure(Unsupported)` を、世代を進める操作と世代つきの
  書き込みに替える。`stop_shared_location` は世代を進めて `Stop` を送る
- `SharedLocation` に世代と、3.1 の 3 つの操作を足す（`contract.rs`。他の OS の書き込みは変えない）
- サービス無効が直った後の聞き直しはワーカーから出す（2 節）。測位は `in_flight` が空のときだけ出す（3.4）
- 遷移（3.4）を OS に依らない関数にして host の `cargo test` で試す。命令と時刻を 1 つずつ与え、固定の sleep を
  使わない。少なくとも次を試す
  - 測位中の再起動で、前の測位の `Position` が届くまで新しい測位を出さない
  - 再起動・停止の後に届いた前の世代の結果を書かない
  - 許可を出せなかった `Start` で `Unsupported` が残り、前の世代の操作を取り消す
  - サービス無効 → 有効で、ワーカーから聞き直してから測位する
- PR 本文の device-bridge-contracts の自己点検（類型 11）を、この文書の形に合わせて書き直す

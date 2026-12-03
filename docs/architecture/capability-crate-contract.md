# 機能 crate の契約

- 状態: 採用
- 対応: #1203、REQ-21 / TASK-21.5。上位の方針は `consumer-app-structure.md` の 3.2 節・8 節

## 1. 位置づけ

本書は、端末機能を 1 つの crate として足すときに守る契約（crate の構成・公開 API・宣言・アプリへの組み込み）を定めます。
標準機能（`crates/fandhe-cap-<id>`）も第三者の機能も同じ契約に従います。

- 配布・登録の仕組み（レジストリ・機能の一覧・検索）は作りません。第三者の機能は普通の crate として配り、
  利用者は `Cargo.toml` の依存に足して選びます
- 標準機能も、入口 crate `fandhe` の feature を経由せず依存の追加で選べます（5.1 節）。
  終了処理と Activity 再生成時の破棄は、どの選び方でも機能 crate が自分で登録します（3.4 節。#1453 以降）。
  起動前の登録だけは、feature を選んだときに入口が行い、それ以外は利用者が呼びます（5.3 節）
- 宣言の欄と検証・統合の規則は `capability-declaration.md`、標準機能を移す手順は
  `docs/operations/capability-crate-migration.md` が正です。本書はそれらのうち第三者にも効く部分をまとめます

## 2. crate の構成

- 1 機能 1 crate にします。中身は契約（trait・型）、失敗の種類、OS ごとの実装、宣言（`Cargo.toml`）です。
  Java・ObjC・Swift の薄層と `build.rs` も同じ crate に置きます
- 名前は自由です。`cargo fandhe` は crate 名ではなく `[package.metadata.fandhe]` の有無で機能を見分けます
- `fandhe-cap-` 接頭辞は標準機能が使います。この接頭辞の crate には、宣言があることと、crate 名が `fandhe-cap-<id>` と
  一致することを `cargo fandhe check` が求めます。第三者は自分の接頭辞（例: `acme-cap-hello`）を使います
- `#![forbid(unsafe_code)]` を付けます。FFI で `unsafe` が要る OS だけ `cfg_attr` で `deny` へ緩め、各呼び出しに
  `// SAFETY:` を付けます（`.claude/rules/coding-rust.md`）

### 2.1 依存してよい crate

| crate | 第三者の機能 | 標準機能 | 用途 |
| --- | --- | --- | --- |
| `fandhe-runtime` | 可 | 可 | 完了通知 `CompletionSender`・要求の追跡 `request_slot`・再描画 |
| `fandhe-platform-<os>` | 可 | 可 | OS 層の定型（JNI・main thread・共通の provider 等）。Apple の `build.rs` の helper は `fandhe-platform-apple` の feature `build` を build 依存にして使う |
| 他の機能 crate | 可 | 可 | 他機能の OS 機能を実際に使うとき。依存先の宣言も一緒に生成へ入る（`consumer-app-structure.md` 8 節） |
| `fandhe-device` | 可（安定しない） | 可 | OS に触れない共有の型・検証・定数。標準機能が共有する置き場で、0.x の間は契約として安定させない |
| `fandhe-core` | 不要 | 主に `driver` | カタログの画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ用（`consumer-app-structure.md` 8.1 節）。例外は日付計算の `fandhe_core::utc_date`（background-task の Windows） |

- egui・`fandhe-render-egui`・入口 crate `fandhe` には依存しません。レンダラを差し替えても機能 crate を変えずに済ませるためです
  （`consumer-app-structure.md` 7 節）。標準機能では、`fandhe` が機能 crate に依存する側なので循環もします
- `fandhe-runtime`・`fandhe-platform-*` は、アプリの `fandhe` と同じ版に解決されるよう版の指定をそろえます。
  版がずれると runtime が 2 つ解決され、起床が届かず型も一致しません（0.x の間は全 crate 同版。`versioning-policy.md`）

## 3. 公開 API

crate ルートから出すのは、契約と、画面の状態型に依存しない入口だけです。画面の状態型を引数に取る effect は
crate ルートから出しません。利用者は自分の状態型で effect を書き、その中から入口を呼びます（5.2 節）。

### 3.1 同期の入口

- `pub fn platform_<stem>()` が trait の実装を返します。`<stem>` は id の `-` を `_` にした名前です
- 実機能に届かない OS では `Unsupported` を返す実装を返します。成功を偽装しません
- 標準機能では、この入口の公開を `node scripts/device/migrate-capability.mjs sync --check` が検査します。
  第三者の crate は検査の対象外ですが、同じ形にすると利用者が迷いません

### 3.2 begin / poll / discard の入口

OS の結果がコールバックで非同期に届き、同期の入口では実機能に届かない OS がある機能は、その OS 向けに
begin / poll / discard 型の入口も出します。同期の入口が OS の完了まで待つ機能も同じ入口を出し、待ちを打ち切れるようにします。
満たす条件は `consumer-app-structure.md` 8.2 節が正です。要点は次のとおりです。

- 入口の名前は `begin_<stem>` / `poll_<stem>` / `discard_<stem>` にそろえます（`PublicEntry` の doc と同じ）
- 結果は要求ごとに 1 回だけ届けます。届かないまま失われた要求は、失敗として 1 回だけ知らせます
- discard は Rust 側の記録を捨てます。遅れて届いた結果は id で照合して捨てます。ネイティブの操作は記録を捨てるだけで、
  ブラウザ側で取り消せる操作は取り消しも依頼します（`consumer-app-structure.md` 8.2 節）
- OS 側でまだ進行中なら、次の begin は busy で断ります
- 部品は `fandhe_runtime::request_slot` の `RequestSlot`（要求 1 件の追跡）・`SlotOwner`（画面と公開入口の排他）・
  `PublicEntry`（公開入口の poll・discard・同期の待ち）です。同じ仕組みを新しく書きません
- 例外は、要求どうしが OS の資源（ダイアログ・センサー）を取り合わない http-request です。上限つきで複数の要求を
  同時に持つ表を crate の中に持ち、上限を超えたときだけ busy で断ります（[http-request.md](http-request.md) §7）

### 3.3 起動・終了の口

起動前の登録・終了処理・再生成時の破棄が要る機能は、crate ルートから関数を出します。次の表の名前は、標準機能の足し忘れを
`crates/fandhe/tests/features.rs` が検査する名前です。

| 名前 | 呼ぶ時点 | 呼ぶ側 | 例 |
| --- | --- | --- | --- |
| `register` | イベントループの開始前（main thread） | 入口（feature で選んだとき）か利用者の `main`（5.3 節） | URL scheme の受信、背景転送の完了通知 |
| `shutdown`・`stop_shared_*` | アプリの終了（ウィンドウを閉じる経路） | 登録表（3.4 節） | 子プロセス・OS のセッションの停止 |
| `reset_*` | Android の Activity 再生成の前（Android では空の表を回すだけ。下記） | 登録表（3.4 節） | 保留中の要求と処理済み世代の破棄 |

- Android ではホストの破棄でプロセスを終わらせ（[android-process-lifecycle.md](android-process-lifecycle.md)）、
  `android_main` が 1 プロセスで 1 回しか呼ばれません。`reset_*` は新しいプロセスの空の表を回すだけで、
  前の Activity の要求はプロセスと一緒に消えます。片付けは `onHostDestroyed` の中で同期に済ませます
- `register` は引数を取ることがあります（`fandhe_cap_spotlight_index::register(URL_PREFIX)`）
- 表の外にも、入口が起動前に呼ぶ Windows の処理があります。タスク スケジューラによる再起動の判定と実行
  （`fandhe_cap_background_task::parse_scheduled_args`・`run_scheduled`）、ファイル起動の経路の登録
  （`fandhe_cap_file_association::windows::register_route`）、単一インスタンスの調停
  （`fandhe_cap_url_scheme::windows::win::startup`）です。`tests/features.rs` はこれらを検査しません
- 起動前の登録は、起動と同じターンで届く通知に間に合わせるため、初めて使われるより前に要ります。登録表へ遅らせられないので、
  標準機能の分は入口 crate `fandhe` が feature に応じて呼びます（`crates/fandhe/src/entry/lifecycle.rs`）

### 3.4 終了処理と再生成時の破棄の登録

終了処理・画面の破棄・Android の再生成時の破棄は、機能 crate が `fandhe_runtime::teardown` の登録表へ自分で登録します。
登録表と本節の API（`register`・`Teardown`・`Stage`）は #1453 で入りました。それより前は標準機能の分を入口 crate `fandhe` が
feature に応じて呼んでいました（`crates/fandhe/src/entry/lifecycle.rs`。今は起動前の登録だけが残ります）。
使っていない機能は OS 資源を持たないため片付けも要らず、初めて使われたときの登録で足ります。feature で選んだ標準機能、
直接依存で選んだ標準機能、第三者の機能が同じ口を通ります。表を回すのは描画層（アプリの終了と画面の破棄）と Android の入口
（再生成の前）で、機能 crate は回しません。

- 公開の入口（crate ルートから出す関数）・effect・公開型のメソッド（trait の実装を含む）の先頭で `register` を呼びます。
  利用者は型を直接作って trait のメソッドを呼ぶこともあるため（`NativeBluetoothLe::scan` など）、関数だけでは足りません。
  同じ id の登録は 1 件にまとめるため、毎回呼んでかまいません。呼ばない入口から使われると、その機能の片付けが走りません
- id は自 crate の宣言の `id` に限ります（4 節。`cargo fandhe check` が一意を求めます）。同じ id で処理が違う登録が来ると、
  後の登録は捨てられ、id ごとに 1 回だけ標準エラーへ警告が出ます
- 登録する処理は、使われていない状態でも 2 回呼ばれても安全にします（停止済みなら何もしない）
- 他の機能が上に載る共有の OS 資源は `Stage::Shared` にします。`Stage::Feature`（既定）をすべて止めてから止まるため、
  登録順に依らず media-playback → audio-session の順が保たれます。同じ段階の中の順は決めません
- 画面（`ProxyApp`）の破棄で解放する購読と、effect ドライバが画面のために持つ資源・追跡は `on_screen_drop` に登録します
  （memory-pressure。範囲は 3.5 節）
- 守る範囲と守らない範囲（実行中の登録・終了後の登録・並行の実行）は `fandhe_runtime::teardown` のモジュール doc が正です

```rust
use fandhe_runtime::teardown::{register, Teardown};

/// アプリの終了で止める。使われていなければ何もしない。
pub fn shutdown() { /* … */ }

fn register_teardown() {
    register(Teardown::new("acme-hello").on_exit(shutdown));
}

pub fn platform_hello() -> &'static dyn Greeter {
    register_teardown();
    // …
}
```

標準機能では、`crates/fandhe/tests/features.rs` の検査が、登録（`register_teardown` の本体の
`fandhe_runtime::teardown::register(…)`・`Teardown::new("<id>")`・各関数の `.on_exit(crate::…)`・`.on_android_recreate(crate::…)`）と、
入口の先頭の `register_teardown()` を見ます。入口は、crate ルートから出す関数、`driver.rs`・`lib.rs` の `pub fn`、
公開型（`driver.rs`・`lib.rs` の `pub struct` / `pub enum` と crate ルートが名前で出す型）の `impl` の `fn` です。
入口 crate から終了処理を直接呼ぶと二重になるため、それも落とします。

### 3.5 画面を離れたときの片付け

「画面を離れた」は `ProxyApp` の破棄を指し、合図は 3.4 節の `on_screen_drop` を使います（#371）。新しい合図は足しません。

| 離れ方 | 起きること | 合図 |
| --- | --- | --- |
| `fandhe::app::Menu` で一覧へ戻る（戻るボタン・処理されなかった戻る操作） | 子の `ProxyApp` を捨てる | `on_screen_drop` |
| 利用者の `ProxyAppDyn` が画面を差し替える | 前の `ProxyApp` を捨てる | `on_screen_drop` |
| 1 つの `ProxyApp` の中の遷移（`ScreenStack<S>` など状態駆動の画面） | 捨てない。effect は毎フレーム呼ばれ続ける | 無し。effect ドライバが状態から判断する |
| アプリの終了 | 3.4 節 | `on_exit` |
| Android の Activity 再生成 | 3.4 節 | `on_android_recreate` |
| Web の DOM 出力の画面のマウントの破棄 | マウントの資源を捨てる | `on_mount_release`（`fandhe-platform-web`） |

カタログ（`fandhe-gallery`）は 1 プロセスで 1 画面だけを出すため、離れるのは終了と同じです。

#### 片付けるもの

- effect ドライバが画面のために持つ OS の資源（ネイティブのレイヤー・タイマー・セッション）を止めて解放します。
  picture-in-picture の macOS なら、右下の `AVSampleBufferDisplayLayer` と 1 秒周期の main queue のタイマーです
- effect ドライバの追跡（処理済みの要求世代・自動の準備を送ったかの印・期限の起点）を初期値へ戻します。
  次に同じ画面を開くと状態は `Default` から始まり、要求世代も 0 から数え直すためです。追跡が残ると、自動の準備が送られず、
  利用者の要求も処理済みの世代と重なって捨てられます（picture-in-picture の `Session` の `handled`・`auto_prepared`）
- 中身は Android の再生成の `reset_*` と同じになることが多く、同じ関数を両方へ登録してかまいません。
  ただし `reset_*` が公開入口の分まで止める機能は、画面の分だけを止める関数を分けます（次の項）

#### 片付けないもの

- 公開の入口（`platform_<stem>()`・begin / poll / discard）が持つ資源。利用者のアプリが画面の外で使い続けるためです。
  画面と公開入口が同じ実体を使う機能は、画面の分だけを止めます。結果を 1 回受け取る要求は持ち主（`SlotOwner`）で、
  開始してから止めるまで続く資源は次の項の番号で見分けます
- プロセス全体で共有する資源（`Stage::Shared`。audio-session の音声セッションなど）。終了処理で止めます

#### 開始の番号で見分けて止める

次の両方に当てはまる機能の形です。1 回で終わる呼び出しや、`start` が返した値の破棄で自分の分だけが止まる機能には要りません。

- 開始してから止めるまで続く資源（購読など）が、プロセスに 1 つだけある
- 画面と公開入口が同じ実体を使い、後の `start` が前の資源を置き換える

```rust
fn start(&self, sink: Sink) -> Result<u64, Error>; // 受け付けた開始の番号を返す
fn stop_if(&self, number: u64);                    // その番号がまだ動いているときだけ止める
fn stop(&self);                                    // 誰が始めたかによらず、今動いているものを止める
```

番号:

- OS 実装が開始ごとに振ります。プロセス内で増え続け、使い回しません。呼び出し側が渡す値（画面の要求世代など）は使いません
- 番号が動いているのは、受け付けてから、置き換え・停止・失敗のどれかで終わるまでです（許可の待ちなど、開始の途中を含む）
- `start` が失敗したら、OS 実装は自分の番号の分だけを片付け、無条件の `stop` は呼びません。
  前の資源は、sink ごと残すか、番号ごと終えるかのどちらかにします

順序:

- 採番と資源の置き換え、照合と停止は、それぞれ OS 実装の 1 つの錠の中で一度に行います。
  OS の操作を別スレッドへ渡す実装は、錠の中で直列のキューへ積むところまでを一度に行います。
  後の番号が先の番号の資源を置き換え、逆は起きません
- 採番した後、Java・Objective-C 側へ渡し終えるまで、その錠を離しません。離すと 2 つの `start` の順が入れ替わります
- 実装の外側（effect ドライバなど）で照合してから `stop` を呼ぶ形や、持ち主の印を別に置く形にはしません。
  間に別の `start` が入ると、他人の資源を止めるか、自分の資源が残ります

通知:

- sink など実装の外の処理は、錠を持ったまま呼びません（Java・Objective-C 側の錠も同じ）。
  sink の中から `start`・`stop`・`stop_if` を呼んでも、デッドロックしないようにします
- 実行中の通知の終わりを待つ OS の停止は、錠の中でも通知の中でも呼びません。錠の中では番号を終えて資源を切り離すか、
  直列のキューへ積むところまでを行います
- 停止と行き違いになった通知は、`stop`・`stop_if` が戻った後に届くことがあります。受け手が捨てます
  （effect ドライバは要求世代で見分けます）。trait の doc にも「停止の後は呼ばない」とは書きません

停止の結果を返す機能（ble-peripheral）:

解放の失敗を利用者に見せる機能は、`stop_if` と `stop` が結果（`Result`）を返します。上の決まりに、次を加えます。

- 順序: 番号の照合・停止・解放は、直列のキューの 1 つの処理で行います。開始は番号の順に積まれているので、
  この形では停止を錠の外で積んでもかまいません
- 待ち: 結果は錠を持たずに待ちます。そのキューの上（通知の中など）から呼ばれたら、停止を積むだけで待たずに戻り、
  「依頼した」を返します。解放を確かめていないので「止めた」とは返しません
- 未解放: 解放に失敗した資源は、番号が終わった後も覚えておきます。次の `start`・`stop`・`stop_if`（番号は問いません）で
  回収し直します。回収できない間は、後の開始を動かさず、番号を返した後の通知で失敗にします
- 戻り値: 未解放の資源があれば、回収の結果（「止めた」か失敗）を返します。無ければ、止めたときは「止めた」、
  番号が違うときや終わっているときは「動いていなかった」を返します
- effect ドライバは、`stop_if` が「止めた」か「動いていなかった」を返すまで番号を覚えておきます。終了の通知や停止の失敗では
  忘れません。画面の破棄で停止に失敗したときも、番号だけは残します。画面は、停止に失敗した後も停止をやり直せるようにします
- 呼び出し側は、通知の中でも取る錠を持ったまま `stop`・`stop_if` を呼びません。通知の中で、別のスレッドの `stop`・`stop_if` が
  戻るのも待ちません。どちらもデッドロックします

状態の更新を兼ねる機能（now-playing-controls）:

再生・一時停止のたびに `start` に当たる `publish` を呼び直し、OS から来た操作を受け口（`SharedOsCommand`）で返す機能です。
上の決まりに、次を加えます。

```rust
fn publish(&self, info: NowPlayingInfo, commands: &SharedOsCommand) -> Result<u64, Error>; // start
fn clear_if(&self, number: u64);                                                           // stop_if
fn clear(&self);                                                                           // stop
```

- 更新: `publish` は更新でも新しい番号を返します。上の決まりの例外として、新しい番号が動き始め、前の番号が終わるのは、
  OS の呼び出しが成功した後です。OS への登録は使い回してかまいません
- 呼び出しの途中: 届いた操作と表示の喪失は、前の番号のものとして扱います。今回の表示まで失ったときは、`publish` を失敗にします
- 受け口: 利用者（画面・公開入口の呼び出し側）ごとに作り、`publish` に渡します。開け閉めは呼び出し側ではなく OS 実装が、
  番号を変えるのと一度に行います。番号が終わったら、閉じて保留中の操作を捨てます。同じ受け口での更新では、閉じずに残します
- 錠: `publish`・`clear_if`・`clear` を順に通す錠と、今の番号と受け口を守る錠を分けます。OS の通知（操作・表示の喪失）は
  後の錠だけを取ります。後の錠を持ったまま OS・Java の処理を呼びません
- 操作: 届いた時点で開いている受け口へ入れます。置き換えと行き違いになった操作は、新しい側に届くことがあります
- 表示の喪失: `publish` の成功後に OS が表示を失ったときだけ、番号を終えて受け口を閉じ、失った番号を受け口に残します。
  effect ドライバは、覚えている番号と同じときだけ失敗として扱います
- 更新の失敗: 前の番号は動いたまま残ります。前の表示を残せなかったときは、前の番号の「表示の喪失」として扱います。
  effect ドライバは、前の番号を `clear_if` で取り下げます。古い再生状態の表示を残さないためです
- Web: 番号が終わっても action handler を残します（外すと、ブラウザがページの音声を直接動かすため）。
  マウントの破棄では、別の利用者に置き換わっていなければ handler も外します

使い分け:

- effect ドライバは、成功した `start` の番号だけを覚え、停止の操作・期限切れ・画面の破棄（`on_screen_drop`、
  Web の DOM 出力では `on_mount_release`）のどれでも `stop_if` を使います
- effect ドライバは `start` の呼び出しと番号の記録を UI スレッドで続けて行います。`on_screen_drop` も UI スレッドで走るので、
  番号を記録する前に画面が破棄されることはありません
- `stop` は、終了処理・Android の再生成と、公開入口の利用者のために残します。画面の片付けには使いません
- 置き換えられた側や、`stop` で止められた側へ、終わったことは知らせません。画面と公開入口を同時に使ったときの
  画面の表示は守りません

OS ごとの扱い:

- Web は単一スレッドなので錠は要りませんが、番号は要ります
- 実装の都合で資源を作り直しても、番号は変えません（Web でページが復帰したときなど）
- 非対応の OS では `start` が必ず失敗して番号を返さず、`stop_if` は何もしません
- `stop_if` に既定の実装は置きません。何もしない既定は止め忘れに、`stop` を呼ぶ既定は他人の資源の停止になります

#### 守る範囲・守らない範囲

守る:

- `ProxyApp` を捨てるたびに 1 回呼ぶ（`Drop` から `run_screen_drop`）。再び開いた画面は、最初の準備からやり直せる
- 一覧の表示中に終了しても、終了処理は呼ぶ（`Menu::on_exit`）

守らない:

- 届く先は登録済みの全機能で、捨てた画面が使った機能に限らない。処理は、使っていない状態で呼ばれても、
  2 回呼ばれても安全にする（3.4 節と同じ）
- 2 つの `ProxyApp` を同時に動かす構成。片方を捨てると、もう片方の画面の追跡も消える
- 画面を離れた後も小窓や再生を続けること。続けたい用途は公開の入口を使う
- 1 つの `ProxyApp` の中の遷移の合図。effect ドライバが状態（表示中の画面）を見て自分で止める

## 4. 宣言（`[package.metadata.fandhe]`）

各 OS の設定（権限・Info.plist のキー・entitlement・framework・Android のコンポーネント・Gradle 依存など）の正本は、
機能 crate の `Cargo.toml` の `[package.metadata.fandhe]` です。欄と検証規則は `capability-declaration.md` の 2 節・3 節です。

- `id` は kebab-case で、`cargo metadata` で解決した全 crate の中で一意です。重複は `cargo fandhe check` が拒否します。
  第三者は、後から足される標準機能の id と衝突しないよう組織名などを前に付けます（例: `acme-hello`）
- 宣言が生成に入るのは、アプリから通常依存で到達するときだけです。dev 依存・build 依存は数えず、
  `[target.'cfg(…)'.dependencies]` はその OS の生成にだけ入ります（`capability-declaration.md` 5 節・7 節「入力」）
- 権限の説明文（`usage-descriptions`）はキーだけを宣言し、文言は利用者が `[package.metadata.fandhe-app.<os>.usage-descriptions]`
  に書きます。文言が無いと `cargo fandhe gen` が失敗します
- 依存 crate がアプリの同一性やバックアップ範囲を書き換えられないよう、一部の欄は許可リストです
  （`main-activity-attributes`・`web.manifest` など）。機能の `info-plist` が殻の確定値（bundle id・scene 構成・実行体名など）と
  同じキーを書くと、`cargo fandhe gen` がエラーにします。第三者の機能にも同じ制限がかかります
- Android の `java`・`res` に書いたディレクトリは、生成される `fandhe.gradle` の `srcDirs` に入ります。
  Activity のライフサイクルに参加する機能は、共通層 `fandhe-platform-android` の `FeatureLifecycleProvider` を継承した
  非公開 provider を `components` に宣言します（`consumer-app-structure.md` 4 節）

## 5. アプリへの組み込み

### 5.1 依存の追加

第三者の機能も標準機能も、アプリの `Cargo.toml` の `[dependencies]` に足すだけで選べます。標準機能は、入口 crate `fandhe` の
feature（対応表の id）で選ぶこともできます。

| 選び方 | 契約の呼び方 | 宣言 | 起動前の登録（3.3 節） | 終了処理・再生成時の破棄（3.4 節） |
| --- | --- | --- | --- | --- |
| `fandhe` の feature | `fandhe::<stem>::…` | 生成に入る | 入口が呼ぶ | 機能 crate が登録する |
| 標準機能の crate を直接依存 | `fandhe_cap_<stem>::…` | 生成に入る | 利用者が呼ぶ（5.3 節） | 機能 crate が登録する |
| 第三者の crate を依存 | その crate のパス | 生成に入る | 利用者が呼ぶ（5.3 節） | 機能 crate が登録する |

直接依存で選んだ標準機能も、終了処理と再生成時の破棄は feature と同じに走ります（#1453 以降）。差が出るのは起動前の登録だけです。
起動前の登録を持つかどうかは、crate ルートに `register` があるか、3.3 節の表の外の Windows の処理の対象（background-task・
file-association・url-scheme）かで分かります。持つ機能は、feature で選ぶか利用者が呼びます。

### 5.2 画面の effect

画面の状態と effect は利用者が書きます。effect は毎フレーム `effect(&state, &sender)` の形で呼ばれ、
状態は `CompletionSender::send`（時間をおくなら `after`）で積んだ完了クロージャでだけ変えます（`fandhe_runtime::EffectFn`）。
次は 8 節のアプリ（`hello-app`）の `src/lib.rs` から、確認用の撮影の部分を除いたものです。

```rust
// Android は生成される `android_main` が `no_mangle` を伴うため `deny` へ緩める（consumer-app-structure.md 3.3 節）。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use fandhe::Screen;
use fandhe::app::{CompletionSender, ProxyApp, ProxyAppDyn};
use fandhe::egui;
use fandhe_cap_network_status::{NetworkSnapshot, READ_INTERVAL};

/// 画面の状態。挨拶はボタンで 1 回、接続状態は読み直しのたびに更新する。
#[derive(Default)]
pub struct HelloState {
    requested: bool,
    greeting: String,
    network: String,
}

fn request(s: &mut HelloState) {
    s.requested = true;
}

fn screen(_: &HelloState) -> Screen<HelloState> {
    Screen::new("hello")
        .button(fandhe::WidgetId::from_raw(1), "挨拶する", request)
        .dynamic_text(|s| format!("挨拶: {}", s.greeting))
        .dynamic_text(|s| format!("接続: {}", s.network))
}

/// 画面の effect（毎フレーム呼ばれる）。状態型はこのアプリのもので、機能 crate の契約だけを呼ぶ。
/// 状態は `tx.send` の完了経由でだけ変える。
fn effect(s: &HelloState, tx: &CompletionSender<HelloState>) {
    if s.requested {
        let greeting = match acme_cap_hello::platform_hello().greet("fandhe") {
            Ok(g) => g,
            Err(e) => e.to_string(),
        };
        let _ = tx.send(Box::new(move |s: &mut HelloState| {
            s.requested = false;
            s.greeting = greeting;
        }));
    }
    // 接続状態は pull 型。値が変わったときだけ送り、変わらなくても次の読み直しを予約する。
    let network = match fandhe_cap_network_status::platform_network_status().read() {
        Ok(NetworkSnapshot::Online { kind, .. }) => format!("あり（{kind:?}）"),
        Ok(other) => format!("{other:?}"),
        Err(e) => e.to_string(),
    };
    if network != s.network {
        let _ = tx.send(Box::new(move |s: &mut HelloState| s.network = network));
    }
    tx.request_repaint_after(READ_INTERVAL);
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    let state = HelloState {
        requested: true,
        ..Default::default()
    };
    Box::new(ProxyApp::with_screen_fn(ctx, screen, state).with_effect(effect))
}
```

- 値が繰り返し変わる pull 型の機能は、送る値が変わらないフレームでも `tx.request_repaint_after(間隔)` で次の読み直しを予約します
- `fandhe::app::Menu` で複数画面を組むときも、画面ごとに同じ形で `ProxyApp` を作ります
- 確かめた実験のアプリは、これに加えて `FANDHE_PROXY_AUTOSHOT` があれば `ProxyAppDyn::set_autoshot` で撮影を仕掛けます
  （確認用。返す前に `Box<dyn ProxyAppDyn>` を `mut` で受けて呼ぶ）

### 5.3 起動前の登録・終了処理・再生成時の破棄

- 終了処理・画面の破棄・Android の再生成時の破棄: 機能 crate が初めて使われたときに登録表へ登録し（3.4 節）、
  描画層と Android の入口が回します（#1453 以降）。どの選び方でも利用者が呼ぶ必要はありません
- 起動前の登録（`register`）: 入口（`#[fandhe::main]`）は feature で選んだ標準機能の分だけ呼びます。第三者の機能と、
  直接依存で選んだ標準機能の分は、デスクトップと iOS では利用者の `src/main.rs` で入口より前に呼びます

  ```rust
  fn main() -> Result<(), fandhe::app::LaunchError> {
      acme_cap_hello::register();
      hello_app::main()
  }
  ```

- Android の `android_main` と Web の `start` は生成されるため、前に処理を挟めません。Android で起動時に要る処理は、
  宣言した provider（4 節）がプロセス開始時に行います。前のプロセスが残した OS の状態（固定 id の通知など）の片付けも、
  初めて使われるまで登録表に載らないため、provider で行います（#1453 で live-activity の `LiveActivityHelper.attach`・
  now-playing-controls の `NowPlayingHelper.attach` へ移した）

### 5.4 Swift 薄層・弱リンクを持つ機能（`links` の出し直し）

`cargo:rustc-link-arg` は出した package 自身の成果物にしか効きません。Swift の薄層（`compile_swift`）や弱リンク
（`weak_link_framework`）を使う機能 crate は、指定を Cargo の `links` メタデータで公開し、最終成果物を作るアプリが出し直します
（`consumer-app-structure.md` 9 節）。

- 機能 crate: `Cargo.toml` に `links = "<名前>"` を書き、`build.rs` の最後で
  `fandhe_platform_apple::build::export_link_args()` を呼びます
- アプリ: その機能 crate を直接依存に書き、`fandhe-platform-apple`（feature `build`）を build 依存にして、`build.rs` で
  `fandhe_platform_apple::build::import_link_args("<名前>")` を呼びます。`links` のメタデータ（`DEP_<名前>_*`）は
  直接の依存元の build script にしか渡らないため、`fandhe` の feature で選んだ標準機能でも直接依存が要ります

## 6. 標準機能と第三者の機能

| 項目 | 標準機能（`fandhe-cap-<id>`） | 第三者の機能 |
| --- | --- | --- |
| 宣言の収集・検証（`check`）・生成（`gen`）・到達判定 | 同じ | 同じ |
| `verify-scope` の到達した宣言 | 同じ | 同じ |
| 名前と id の一致・宣言の必須 | `check` が求める | 求めない |
| `fandhe` の feature と `fandhe::<stem>` の再公開 | ある | ない |
| 起動前の登録の呼び出し | feature で選べば入口が呼ぶ | 利用者が呼ぶ（5.3 節） |
| 終了処理・再生成時の破棄 | 同じ（機能 crate が登録表へ登録する。3.4 節） | 同じ |
| 公開入口の検査（`sync --check`）・対応表・カタログ（`fandhe-gallery`） | 対象 | 対象外 |
| 画面の状態型（`fandhe_core::screens`）と effect ドライバ（`driver`） | カタログ用に持つ | 持たない（利用者が書く） |

## 7. 守らない範囲

- 配布・発見・登録の仕組み。第三者の crate の品質・権限の妥当性は、利用者が依存を足すときに判断します
- 第三者の機能と、直接依存で選んだ標準機能の起動前の登録を入口が呼ぶこと（利用者が呼びます。5.3 節）
- 登録表の実行が終わった後に初めて使われた機能の片付け、同じ段階の中の停止順、並行の実行での重複
  （`fandhe_runtime::teardown` のモジュール doc）
- 依存の中で `fandhe-runtime` が互換しない 2 版に分かれると、機能 crate は別の表へ登録し、入口と描画層が回す表には載らず、
  片付けが走りません。同じ機能 crate の 2 版が同じ id で並ぶと、後から登録した版は捨てられます（警告だけ出ます）
- 版の互換。0.x の間は `fandhe-runtime`・`fandhe-platform-*`・`fandhe-device` の契約が変わりえます（`versioning-policy.md`）
- `verify-scope` は、カタログ（`--catalog` の workspace）に無い機能の混入を検出しません。
  第三者の機能が選ばれていない成果物を検査するときは、その crate を含む workspace をカタログに渡します
- 利用者アプリの macOS の素の `cargo run` の実行体には、`cargo fandhe gen` の Info.plist が届きません。
  届けるのは `cargo fandhe run|build` が作る `.app` です（#1454）
- `fandhe::__private`（`#[fandhe::main]` の生成コード用）は互換を保証しません

## 8. 最小例（確かめた手順）

リポジトリの外に、第三者の機能 crate と、それと標準機能 1 つを使うアプリを作り、path 依存でリポジトリの crate を使って確かめました。
標準機能は `fandhe` の feature を使わず `fandhe-cap-network-status` を直接依存に足しました。
toolchain は当時のリポジトリと同じ 1.99.1 です（`rust-toolchain.toml` を置く。2026-11-28 からリポジトリは stable に追従）。
どちらの crate も `[workspace]` を持つ独立の workspace です。

```text
ext/
├── rust-toolchain.toml  channel = "1.99.1"
├── acme-cap-hello/      第三者の機能（fandhe-cap- 接頭辞なし。依存は std だけ）
└── hello-app/           利用者のアプリ（#[fandhe::main]）
```

第三者の機能 crate の `Cargo.toml` です。

```toml
[package]
name = "acme-cap-hello"
version = "0.1.0"
edition = "2024"

[workspace]

[package.metadata.fandhe]
id = "acme-hello"

[package.metadata.fandhe.ios]
usage-descriptions = ["NSSpeechRecognitionUsageDescription"]
info-plist = { AcmeHelloGreeting = "hello" }

[package.metadata.fandhe.macos]
info-plist = { AcmeHelloGreeting = "hello" }

[package.metadata.fandhe.android]
permissions = [{ name = "android.permission.VIBRATE" }]
```

`src/lib.rs` は契約の trait `Greeter`・失敗の種類 `HelloError`・入口 `platform_hello()`・起動前の登録 `register()` を出します
（デスクトップは fake、他の OS は `HelloError::Unsupported`）。

アプリの `Cargo.toml` です（`src/lib.rs` は 5.2 節、`src/main.rs` は 5.3 節）。

```toml
[package]
name = "hello-app"
version = "0.1.0"
edition = "2024"

[lib]
name = "hello_app"
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "hello-app"
path = "src/main.rs"

[workspace]

[package.metadata.fandhe-app.ios]
bundle-id = "com.example.hello"

[package.metadata.fandhe-app.ios.usage-descriptions]
NSSpeechRecognitionUsageDescription = "挨拶の確認に使います"

[package.metadata.fandhe-app.macos]
bundle-id = "com.example.hello"

[dependencies]
fandhe = { path = "<repo>/crates/fandhe" }                                       # feature は選ばない
fandhe-cap-network-status = { path = "<repo>/crates/fandhe-cap-network-status" } # 標準機能を直接依存
acme-cap-hello = { path = "../acme-cap-hello" }                                  # 第三者の機能
```

アプリのディレクトリで実行した結果です。

| コマンド | 結果 |
| --- | --- |
| `cargo fandhe check` | 終了コード 0 |
| `cargo fandhe gen` | `gen/` に 6 ファイル。iOS の Info.plist に `AcmeHelloGreeting` と `NSSpeechRecognitionUsageDescription`（アプリの文言）、macOS の Info.plist に `AcmeHelloGreeting`、AndroidManifest に `ACCESS_NETWORK_STATE`（標準機能）と `VIBRATE`（第三者）。`fandhe.gradle` の `srcDirs` に `fandhe-cap-network-status/android/java` |
| `cargo fandhe verify-scope --catalog <repo>/Cargo.toml --os ios gen/ios/Info.plist` | 選ばなかった 142 機能の宣言 75 値が無いことを確認（macOS は 59 値） |
| 同上で、生成した Info.plist に `<key>NSCameraUsageDescription</key>` を足したテキストを渡す | iOS は ``選ばなかった機能 ar の説明文キー `NSCameraUsageDescription` が成果物に含まれています`` を含むエラー、macOS は同じ文言で機能が `camera-preview-stream`。どちらも終了コード 1 |
| アプリの説明文を消して `cargo fandhe gen` | `[acme-hello] が要求する NSSpeechRecognitionUsageDescription の文言がありません` を含むエラーで終了コード 1 |
| 第三者の id を `network-status` にして `cargo fandhe check` | ``id `network-status` が`` と ``と重複しています`` を含むエラーで終了コード 1 |
| `cargo fandhe build --os macos`・`cargo run` | 起動し、画面に第三者の機能の結果（起動前の登録が済んだ状態）と接続状態（Wi-Fi）が出る |
| `cargo check --target aarch64-apple-ios-sim`・`--target wasm32-unknown-unknown` | 成功 |

Android の `verify-scope` は未確認です。観測に aapt2 の出力（`aapt2 dump xmltree`）を取り、生成した Manifest をそのまま渡すと
MainActivity の構造照合だけで失敗するため、禁止値の検出を確かめられません。Gradle・Xcode のビルドと実機の確認はこの手順に含めていません。
第三者の機能が Java（`FeatureLifecycleProvider` の継承など）や ObjC を持つ場合も、この手順では確かめていません。

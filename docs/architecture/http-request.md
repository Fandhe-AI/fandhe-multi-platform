# HTTP の送信（http-request）の契約

- 対応: Issue #1483（不足を見つけた試行 #1237、Web の http-get の非同期の入口 #1466・#1514）、REQ-21
- 状態: 実装済み（§13 の 5 本すべて。`crates/fandhe-cap-http-request`。wasm32 は非同期の入口だけで、同期の入口は `Unsupported`）。
  iOS・Android・Windows の実機、macOS の目視、実ブラウザの確認は待ち（§13 の最後の項）。契約の正は crate の doc で、
  本書は決定の経緯と実装の本の分け方を残す。利用者向けの書き方は getting-started.md 5.2 節と `skills/fandhe-app/reference.md` 5 節
- 上位の決まり: [capability-crate-contract.md](capability-crate-contract.md)（機能 crate の契約）、
  [consumer-app-structure.md](consumer-app-structure.md) §8.2（状態型に依存しない入口）、
  [device-bridge-contracts.md](device-bridge-contracts.md)（push 前の自己点検）

## 1. 背景

試行 #1237 でタスク管理アプリ（一覧・追加・完了）を作り、小さな API 経由で DB を読み書きした。一覧は http-get で書けたが、
追加・完了の `POST` にはフレームワークの入口が無く、アプリが `ureq` を直接依存に足した。アプリ側の HTTP クライアントでは、
Web（wasm32）で同じクライアントが使えず、URL の検証・リダイレクト・応答の上限・期限もアプリ任せになる。

Web では http-get の同期の入口も `Unsupported` を返すため（#1456）、この形のアプリは Web で動かない。
http-get の非同期の入口は #1466 の束（剥A-6、#1514）に入っていたが、#1514 の docs PR（#1595）で後回しにした。

## 2. 決定: http-get を広げず、別の機能 `http-request` にする

| 項目 | 決定 |
| --- | --- |
| id | `http-request`（crate `fandhe-cap-http-request`、入口 crate `fandhe` の feature `http-request`） |
| メソッド | `GET`・`POST`・`PUT`・`PATCH`・`DELETE`。`GET` も含め、新しいアプリはこの機能だけで読み書きできる |
| http-get | 変えない。Web の http-get の非同期の入口は作らず、`begin_http_request` の `GET` で代える（§10） |

http-get を広げない理由:

- **契約の形が違う**: http-get は「固定 URL へ `GET` し、2xx 以外を失敗にして本文だけを返す」。送信では、
  2xx 以外の状態コードと本文（API のエラーの JSON）をアプリが読む必要があり、2xx 以外を失敗にする http-get の挙動と両立しない。
  http-get の挙動を変えると、今の利用者の分岐が黙って変わる
- **秘密を持つ**: 送信は認証のトークンをヘッダに載せる。秘密を持たない前提の http-get の契約（失敗の理由を
  自由な文字列で持つ等）を、秘密を持つ前提へ書き換えることになる
- **名前が嘘になる**: id・対応表の名前「HTTP 取得（GET 限定）」・feature 名 `http-get` が実態と合わなくなる
- **分けても損が無い**: 宣言は両方とも Android の `INTERNET` だけで、権限は増えない。URL の検証（`check_url`）と応答の上限
  （`MAX_BODY_BYTES`）は既に `fandhe-device` にあり、2 機能で共有できる（consumer-app-structure.md §8 の表）

採らなかった案:

- http-get の `Http` trait に送信のメソッドを足す案: 上の 3 点に加え、`Http` を実装した第三者の型が壊れる
- http-get を `http-request` へ改名して広げる案: 今の利用者の feature 名・`fandhe::http_get` が変わる。
  http-get を残しても、両者の違いは入口の形だけで権限・依存は同じため、改名で得るものが無い

## 3. 公開 API の形

crate ルートから出すのは次だけです（capability-crate-contract.md §3）。名前は実装の本で変えてよいが、形（同期の入口 1 つと
begin / poll / discard、`Request` を値で渡す、2xx 以外も `Ok`）は変えない。

```rust
/// メソッド。文字列で受けず、送れるものだけを型で表す。
pub enum Method { Get, Post, Put, Patch, Delete }

/// 送る要求。作るときは検証せず、送る（`send`・`begin_http_request`）ときに §4 の検証を通す。
pub struct Request { /* method・url・headers・body。Debug はヘッダの値と本文を伏せる（§6） */ }

impl Request {
    pub fn new(method: Method, url: impl Into<String>) -> Self;
    pub fn header(self, name: impl Into<String>, value: impl Into<String>) -> Self;
    pub fn body(self, bytes: Vec<u8>) -> Self;
}

/// 受けた応答。2xx 以外もここに入る。Debug は本文を長さだけにする（§6）。
pub struct Response {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// 同期の入口（§8）。wasm32 は `Unsupported` を返す実装。
pub trait HttpRequest: Send + Sync {
    fn send(&self, request: &Request) -> Result<Response, HttpRequestError>;
}
pub fn platform_http_request() -> Box<dyn HttpRequest>;

/// 非同期の入口（§7）。全 OS（wasm32 を含む）で使える。
pub fn begin_http_request(request: Request) -> Result<u64, HttpRequestError>;
pub fn poll_http_request(request_id: u64) -> Option<Result<Response, HttpRequestError>>;
pub fn discard_http_request(request_id: u64) -> bool;
```

- `begin` の戻り値・`poll` の `Option`・`discard` の `bool` は file-picker の `begin_file_pick` 等と同じ形にする
- 応答のヘッダは `Content-Type` だけを返す。Web では CORS が許したヘッダしか読めず、OS をまたいで同じ値を返せるのが
  `Content-Type`（CORS で常に読める応答ヘッダ）だけのため。他のヘッダ（`ETag`・`Location` 等）が要る用途が出たら、
  返す名前を決めて足す

## 4. 要求の検証（ネットワークへ出る前）

検証は全 OS で同じ関数を通し、外れたら通信せずに `InvalidRequest`（理由は固定の文字列）を返す。ブラウザが黙って
書き換える・捨てる入力は、ネイティブでも断って挙動をそろえる。

### 4.1 URL

- `fandhe_device::http::check_url` を通す（`https://` 全般と、ループバック・RFC 1918 私設 IPv4 宛ての `http://` だけ）
- `check_url` に「`\` を含む URL を断る」を足す。ブラウザの URL 解釈は特別スキームで `\` を `/` と同じに扱うため、
  `http://<公開ホスト>\@127.0.0.1/` は `check_url` ではループバック宛て、ブラウザでは公開ホスト宛ての平文になる。
  ネイティブ（`ureq` が使う URI の解釈）が `\` を断るのはホストの部分だけで、パス・クエリの `\` は通していた。
  `check_url` を共有する http-get のネイティブも、`https://…/a\b` を断るようになる
- `check_url` に「userinfo（`user:pass@`）を含む URL を断る」を足す。今の `check_url` は `@` の前を捨てて宛先を判定し、
  受け入れている。userinfo は秘密（§6）で、`Debug` で伏せるより入口で断るほうが漏れる経路が残らない。
  認証は `Authorization` ヘッダで渡す。`check_url` は http-get・背景ダウンロード・背景アップロードと共有するため、
  これらも userinfo つきの URL を検証の失敗で断るようになる（userinfo で認証していた利用者は http-request へ移る）。
  http-get の Web は `check_url` を通さず、当たらない（取得先はビルド時に決めた URL だけ）
- ポートは、付けるなら数字だけで 0〜65535。外れたポートをブラウザは失敗にし、`ureq` は無視して
  既定のポートへ送るため、`check_url` で断る（http-get のネイティブ・背景ダウンロード・背景アップロードも同じ）
- ASCII だけを受ける（国際化ドメイン名は punycode、パス・クエリは百分率符号化してから渡す）。長さは 8 KiB まで
- ブラウザが書き換える・捨てる URL を断る。百分率符号化する文字（`"<>^`・バッククォート・`{|}`・空白）、
  断片（`#`。送られない）、クエリの `'`（`%27` になる）、パスの `.`・`..` 区間（`%2e` を含む。解決されて別のパスになる）
- 相対 URL は受けない（Web も絶対 URL）。ネイティブに基準の URL が無く、OS をまたいで同じ要求にならないため
- 平文 `http://` の私設 IPv4 許可は、http-get と同じく開発・実機確認用（Issue #660）。宛先のホストを実行時の利用者の入力で
  決める作りはアプリの責務で、フレームワークは防がない（§11）

### 4.2 メソッドと本文

- `GET` は本文を持てない（ブラウザの `fetch` が例外にする）。`GET` に本文を付けたら断る
- `POST`・`PUT`・`PATCH`・`DELETE` は本文を持てる。本文の無い `POST` 等は長さ 0 で送る
- 本文の上限は `MAX_BODY_BYTES`（8 MiB、応答と同じ値）。大きなファイルの送信は対象外で、background-upload を使う
- 本文があるのに `Content-Type` ヘッダが無ければ断る。付けないときに OS 側の HTTP クライアントが補う値がそろわないため、
  アプリに明示させる

### 4.3 ヘッダ

- 名前は RFC 9110 の token（英数字と ``!#$%&'*+-.^_`|~``）で 1 文字以上。大文字・小文字は区別せず、同じ名前の重複は断る
  （ブラウザは `,` で連結し、ネイティブは別の行で送るため）
- 値は表示可能な ASCII・空白・タブだけ。CR・LF・NUL を含む値は断る（ヘッダの差し込み、security.md A03）。
  前後の空白・タブも断る（ブラウザは前後を落とすため）
- 件数は 32 まで、名前と値の合計は 8 KiB まで
- ブラウザがページから設定させない名前（Fetch 仕様の
  [forbidden request-header](https://fetch.spec.whatwg.org/#forbidden-request-header)。`Host`・`Content-Length`・
  `Transfer-Encoding`・`Connection`・`Cookie`・`Origin`・`Referer`・`Proxy-` 始まり・`Sec-` 始まり等）は全 OS で断る。
  一覧は実装の本で仕様から写し、写した日付をコメントに残す。`User-Agent` も断る（ブラウザによっては設定しても送らないため）
- `Authorization` は受ける（§6 の秘密として扱う）

## 5. 応答・期限・上限・リダイレクト・失敗の種類

- **状態コード**: 2xx 以外（4xx・5xx）も `Ok(Response)` で返す。成否の判断はアプリが状態コードで行う
- **リダイレクト**: 追わない。3xx は失敗（`Redirected`）にする。リダイレクト先は `check_url` を通らず、
  追うと `Authorization` が別のホストへ渡りうるため。Web は `redirect: "error"` で、ブラウザが 301・302・303・307・308 を
  通信失敗と区別しないため `Network` になる。ブラウザが応答として返す残りの 3xx（300・304 等）は、ネイティブとそろえて `Redirected`
- **応答の上限**: 本文は `MAX_BODY_BYTES`（8 MiB）まで。超えたら読み取りを打ち切って `TooLarge`。Web は http-get と同じく
  `ReadableStream` で読みながら数え、一括で確保しない
- **期限**: `TIMEOUT`（15 秒、http-get と同じ値）。起点は送信の開始（`send` の呼び出し・`begin_http_request` の呼び出し）で、
  接続・本文の送信・応答の本文の読み終わりまでを含む。ネイティブは `ureq` の `timeout_global`、Web は `AbortController` と
  タイマー。Web は begin の時点の `performance.now()` から測り、begin の後の同期の処理で遅れた分を引いた残りでタイマーを張る。
  期限を過ぎて届いた応答は成功にしない（device-bridge-contracts.md §3。Web は結果を届ける前にも確かめる）
- **プロキシ・クッキー**: ネイティブはプロキシを使わない（http-get と同じ `proxy(None)`）。クッキーは保存も送信もしない
  （ネイティブは `ureq` の cookie 機能を入れない、Web は `credentials: "omit"`）
- **HTTP のキャッシュ**: 使わない。ネイティブは持たず、Web は `cache: "no-store"`（認証つきの応答をブラウザのキャッシュに残さず、
  ネイティブと同じく毎回サーバーへ送る）
- **TLS**: ネイティブは `ureq` + rustls + 同梱のルート証明書（`webpki-roots`）、Web はブラウザ。自己署名の証明書は通さない

失敗の種類（`HttpRequestError`、`#[non_exhaustive]`。表示文言は固定）:

| 種類 | 起きるとき |
| --- | --- |
| `InvalidRequest(&'static str)` | §4 の検証で断った。通信していない |
| `Network` | 接続・名前解決・TLS の失敗、応答の途中切れ。Web は CORS の拒否とリダイレクトも（区別できないため） |
| `Timeout` | 期限を過ぎた |
| `Redirected` | 3xx を受けた（Web は 301・302・303・307・308 を除く） |
| `TooLarge` | 応答の本文が上限を超えた |
| `Busy` | 非同期の入口の同時の要求が上限（§7.2） |
| `Unsupported(&'static str)` | 同期の入口を wasm32 で呼んだ |
| `Internal(&'static str)` | 結果が届かないまま失われた（§7.3） |

- `Network`・`Timeout`・`Redirected`・`TooLarge` は、サーバーが要求を処理しなかったことを意味しない。
  `POST` を再試行すると重複しうる。冪等にするのはアプリとサーバーの責務（§11）

## 6. 秘密の扱い

認証のトークン（`Authorization` 等のヘッダの値）・URL の userinfo（`user:pass@`。§4.1 で断る）・URL のクエリ・要求と応答の本文を、秘密として扱う（security.md・
device-bridge-contracts.md §8）。

- ログ・標準エラー・ブラウザの `console` へ出さない。crate は URL・ヘッダ・本文を出力する経路を持たない
- エラー文に含めない。`HttpRequestError` は固定の文言だけを持ち、`ureq` のエラーの文字列（`BadUri` は URI を含む）や
  ブラウザの例外の文字列をそのまま入れない
- `Request` の `Debug` はメソッド・スキームとホスト・ヘッダの名前だけを出し、ヘッダの値・userinfo・パス・クエリ・本文は伏せる（userinfo は §4.1 で断るが、`Debug` も検証の前の値を出しうるため）。
  `Response` の `Debug` は状態コード・`Content-Type`・本文の長さだけを出す
- ヘッダの値を加工しない（trim しない。device-bridge-contracts.md §8）。前後の空白は §4.3 で断る
- 送り終えた要求（ヘッダ・本文）は表（§7）に残さない。結果だけを持つ
- 依存の `ureq` の Trace のログを、ビルドの時点で消す。`ureq` は Trace で URL のパス・クエリ（`DebugUri`）と送受信の
  バイト列（`ureq-proto` の `log_data`。認証ヘッダ・本文を含む）を出し、アプリが `log` の logger を Trace で入れるだけで
  秘密が出る。`fandhe-cap-http-request` と `fandhe-cap-http-get` の `Cargo.toml` で `log` に `max_level_debug` を付け
  （`ureq` と同じネイティブの依存。wasm32 は `ureq` を使わず、付けない）、`trace!` と `log_enabled!(Trace)` を常に偽にする
  - 代わりに、この 2 つの crate を使うアプリのネイティブのビルドでは Trace のログが全部消える（feature はビルド全体へ
    効く）。Debug 以下は残り、`ureq` は Debug ではパス・クエリと、決まった名前以外のヘッダの値を伏せる
  - アプリや別の依存が `log` の `max_level_off`・`max_level_info` など他の `max_level_*` を付けると、`log` の
    `compile_error!` でビルドが止まる。ログを絞りたいアプリは `release_max_level_*` か実行時の `log::set_max_level` を使う
  - 守らない: アプリが `release_max_level_trace` を付けた release のビルド。`log` は release で `release_max_level_*` を
    先に見るため Trace が戻る
  - `log` の文書はライブラリでこの feature を使わないよう勧める。fandhe はアプリの土台で、利用者の logger の設定で秘密が
    出ないほうを取った
  - `release_max_level_debug` にしないのは、開発のビルドでも秘密を出さないため。`ureq` の差し替え（workspace の
    `[patch]`）は外のアプリのビルドに効かないため取らない
- 守らない: メモリ上の消去（ゼロ埋め）、平文 `http://`（私設 IPv4）宛てに載せた秘密の盗聴、OS・ブラウザの開発者ツールでの観測。
  ブラウザは CORS の拒否などで要求の URL（クエリを含む）を自分で `console` へ出す。crate の出力ではなく、止められない

## 7. 非同期の入口（begin / poll / discard）

capability-crate-contract.md §3.2 の begin / poll / discard の形に従う。ただし、HTTP の要求は OS の資源（ダイアログ・
センサー）を取り合わないため、1 件の追跡（`RequestSlot`）ではなく、上限つきで複数の要求を同時に持つ表にする。
アプリが「一覧の読み直し」と「追加」を同時に出しても busy にならないようにするため。

### 7.1 状態遷移

要求 1 件は「進行中 → 結果あり → 取り出し済み」と進み、どの時点でも discard で表から消える。

- `begin_http_request`: §4 の検証を同期に行い、外れたら `Err(InvalidRequest)`（id を使わない）。上限（§7.2）なら `Err(Busy)`。
  通れば id（1 から数える `u64`、0 は使わない）を返し、送信を始める。ネイティブは要求ごとにスレッドを起こして
  共有の `ureq::Agent` で送る。Web は `spawn_local` で `fetch` する
- 結果が届いたら表に置き、`fandhe_runtime::request_repaint()` で次のフレームを起こす。アプリの effect は毎フレーム `poll` する
- `poll_http_request(id)`: 結果があれば 1 回だけ `Some` で返して表から消す。進行中、知らない id、取り出し済み、discard 済みは `None`
- `discard_http_request(id)`: 表にあれば消して `true`。Web は `AbortController` で `fetch` を取り消す。ネイティブは送信中の
  `ureq` を止められないため、スレッドは期限までに終わり、遅れて届いた結果は id で照合して捨てる。表に無ければ `false`
- discard は「取り消した」を意味しない。サーバーが既に受け取って処理していることがある（§5 の最後の項）

### 7.2 同時の要求の上限

- 上限は 4 件。数えるのは、表にある要求（進行中と、結果が届いて未取得のもの）と、discard した後もまだ終わっていない処理
  （送信のスレッド・`fetch`。`ureq` が名前解決に起こすスレッドは数えない。§7.5）
- 未取得の結果も数えるのは、`poll` しないアプリで結果（最大 8 MiB）が溜まり続けないようにするため。上限に達したら
  `Busy` を返し、アプリは `poll` か `discard` で空ける
- メモリの上限は、応答の本文 8 MiB × 4 件に、送信中の本文（最大 8 MiB × 4 件）を足した量
- 同期の入口（§8）は数えない。呼び出し側のスレッドで送るため

### 7.3 並行時の振る舞い

- ネイティブの begin・poll・discard はどのスレッドから呼んでもよい。表は 1 つのロックで守る。Web はメインスレッドだけ
- 同時に出した要求どうしの順序は守らない。結果は終わった順に届き、サーバーが受け取る順も決まらない。
  順序が要るアプリは、前の要求の結果を受けてから次を出す
- ネイティブのスレッドが結果を置かずに終わった（panic）ときは、`Internal("http_request lost")` を 1 回だけ届ける
  （スレッドが持つ guard の `Drop` で置く。capability-crate-contract.md §3.2 の「失われた要求は失敗として 1 回だけ」）。
  Web の `fetch` は同じ guard を完了の手に持ち、手が呼ばれずに落ちたときも同じく 1 回だけ届ける
- 表はプロセス（Web はタブ）ごと。複数タブ・複数プロセスの間で要求を共有しない

### 7.4 終了処理・画面を離れたとき

- `fandhe_runtime::teardown::register(Teardown::new("http-request").on_exit(shutdown))` を、公開の入口と公開型のメソッドの先頭で
  呼ぶ（capability-crate-contract.md §3.4）。`shutdown` は表を空にし、Web は進行中の `fetch` をすべて取り消す
- Android の Activity 再生成は、プロセスごと終わるため登録しない（capability-crate-contract.md §3.3）
- 画面を離れても（`on_screen_drop`）、公開の入口の要求は消さない（capability-crate-contract.md §3.5「片付けないもの」）。
  カタログの画面の effect ドライバは、自分の出した id だけを `on_screen_drop` で discard する

### 7.5 守る範囲・守らない範囲

守る:

- 結果は要求ごとに 1 回だけ届く。discard した id の結果は新しい要求へ結びつかない（id は使い回さない）
- 失敗を成功にしない。期限切れ・上限超え・途中切れ・リダイレクトは失敗で返す
- 同時の要求と未取得の結果で、メモリと送信のスレッドが §7.2 の上限を超えない

守らない:

- 取り消した要求をサーバーが処理しないこと
- 同時の要求の到着順
- 名前解決のスレッドの数。`ureq` はホスト名の解決に要求ごとに別のスレッドを起こし、期限で待ちを打ち切った後も、
  OS の名前解決が戻るまで残る
- Web のページの bfcache・`pagehide` の間の要求（取り消しも再送もしない）

## 8. 同期の入口

- `platform_http_request()` が返す実装の `send` は、§4〜§6 と同じ検証・上限・期限・失敗の種類で、呼び出し側のスレッドで送る
- ネイティブでは期限（15 秒）で必ず戻る。UI のスレッドから呼ぶとその間フレームが止まるため、画面からは非同期の入口を使う
- wasm32 は `Unsupported("http_request")` を返す実装を返す（ブラウザの `fetch` は非同期で同期の入口に載らない。成功を偽装しない）

## 9. OS ごとの実装と設定

| OS | 実装 | 設定 |
| --- | --- | --- |
| macOS・Windows・Linux | `ureq`（同期の入口と、非同期の入口のスレッド） | 無し |
| iOS | 同上 | 無し。`ureq` は OS のソケットを直接使い、ATS（URLSession が対象）を通らない。私設 IPv4 宛ての許可（ローカルネットワークの許可）は §12 |
| Android | 同上 | `INTERNET`（宣言で入る）。平文 `http://` の可否（network security config・`usesCleartextTraffic`）は `ureq` に効かないため書かない（http-get と同じ） |
| Web（wasm32） | ブラウザの `fetch` + `AbortController`（非同期の入口だけ） | 無し。宛先のサーバーが CORS で許す必要がある（`Authorization`・`Content-Type: application/json` は preflight を起こす） |

- 新しい依存は足さない。ネイティブは今の `ureq` 3（`rustls`）で、メソッド・ヘッダ・本文の送信（`DELETE` の本文は
  `force_send_body`）・状態コードを失敗にしない設定（`http_status_as_error(false)`）・リダイレクトを追わない設定
  （`max_redirects(0)`。http-get と同じ。Web の `redirect: "error"` と揃える。§5）・プロキシ無効・期限が足りる。
  Web は今の `web-sys` に feature（`Headers` の設定・本文の `Uint8Array`）を足すだけ
- Web の本文の上限つきの読み取りは、http-get の `web.rs` と同じ処理になる。2 機能で使う Web の定型として
  `fandhe-platform-web` へ移して共有する（consumer-app-structure.md §8 の表の「OS 層の定型」）

## 10. http-get との関係

- http-get は変えない。固定 URL から一覧を読むだけの用途は、引き続き http-get で書ける
- Web の http-get の非同期の入口（#1466 の束で後回しにしたもの）は作らない。Web で読み取りたいアプリは
  `begin_http_request(Request::new(Method::Get, url))` を使う。http-get の Web の同期の入口は `Unsupported` のまま
- http-get の対応表の `note` の「状態型に依存しない非同期の入口は後続」は、§13 の 4 本目（対応表）で、http-request を指す文へ直す
- http-get を http-request の上に載せ直すか、廃止するかは、http-request が全 OS で入った後に決める（§12）

## 11. 守らない範囲

- 宛先のサーバーの正しさ・冪等性。`POST` の再試行による重複
- 宛先のホストを利用者の入力で決めるアプリの SSRF。フレームワークが防ぐのはスキームと平文の宛先（§4.1）まで
- Web の CORS の設定。サーバーが許さない要求は `Network` で失敗する
- 大きな送受信（8 MiB 超）・長い通信（15 秒超）・ストリーミング・WebSocket。background-download・background-upload を使う
- 応答の `Content-Type` 以外のヘッダ・クッキー・HTTP のキャッシュの制御

## 12. 未決事項

- iOS で私設 IPv4 宛てに送るときのローカルネットワークの許可（`NSLocalNetworkUsageDescription`）の要否と、宣言に入れるか。
  http-get も同じ条件で宣言していない。iOS の実機確認でアプリの挙動を見て決める
- http-get を http-request の上に載せ直すか、廃止するか（§10）
- 同時の要求の上限（4 件）が足りない用途が出たときの上げ方

## 13. 実装の本の分け方

ネイティブの 5 OS は同じ `ureq` のコードで、OS ごとの分岐を持たない。そのため「OS ごと」はネイティブと Web の 2 つに分け、
その前に OS に触れない部分、後に画面と文書を置く。行数は追加行の目安（`Cargo.lock` を除く）。

| 本 | 中身 | 担当 | 目安 |
| --- | --- | --- | --- |
| 1. 契約と検証 | crate `fandhe-cap-http-request` を新設。`Method`・`Request`・`Response`・`HttpRequestError`・§4 の検証・§6 の `Debug`・宣言（`INTERNET`）・`fandhe` の feature。`check_url` の `\`・userinfo を断る変更と試験。OS に触れない | platform-builder | 400 行 |
| 2. ネイティブ（macOS・Windows・Linux・iOS・Android） | 同期の入口（`ureq`）と、非同期の入口の表（§7。スレッド・上限・再描画・失われた要求・終了処理）。試験はローカルのサーバー（http-get の試験と同じ手法）で、状態コード・リダイレクト・上限・期限・discard・上限の `Busy` を固める | platform-builder | 450 行 |
| 3. Web | `web.rs`（`fetch`・`AbortController`・期限・discard の取り消し）と wasm32 の表、同期の入口の `Unsupported`。本文の上限つきの読み取りを `fandhe-platform-web` へ移し、http-get の `web.rs` もそれを使う | web-builder | 450 行 |
| 4. カタログの画面と対応表 | 画面（`fandhe-core/src/screens/`）・effect ドライバ・確認用の送信先（Node の標準モジュールだけで書く、本文をそのまま返すローカルのサーバー）・対応表 `http-request.json`・http-get の `note`（§10） | core-builder・platform-builder | 400 行 |
| 5. 利用者の文書 | getting-started の「別スレッドの処理の結果を状態へ戻す」節（#1484）を非同期の入口で書き直し、#1237 のタスク管理アプリの追加・完了の例を `skills/fandhe-app` の reference（doctest でコンパイル）に足す | docs-writer | 200 行 |

- 1 が入るまで 2・3 は始めない。2 と 3 は並行できる。4 は 2 の後、5 は 2・3 の後
- 実機確認（iOS・Android・Web で、#1237 のタスク管理アプリの追加・完了がアプリ側の HTTP クライアントなしで通るか）は、
  最後にまとめて人手確認へ積む

# 端末機能を機能 crate へ移す手順

端末機能を `fandhe-egui-proxy` / `fandhe-device` から `crates/fandhe-cap-<id>` へ移す作業の手順書です（Issue #1183、
TASK-21.4）。構成の根拠は `docs/architecture/consumer-app-structure.md`（§8 が共有コードの扱い）、
宣言の書き方は `docs/architecture/capability-declaration.md` です。

native 側の移行と旧構造の撤去は済みました（§28）。移す元が無くなったため、`scaffold` は新しい機能には使えません。
Web の本体が `fandhe-web-dom` に残る機能があり、機能 crate へ移すときは §7 の手順に従います。
新しい機能を足す手順は `.claude/skills/expand-capability/SKILL.md` の「機能 crate の足し方」節と
`docs/architecture/capability-crate-contract.md` が正です。本書のうち §29〜§34（`driver`・入口 crate・`#[fandhe::main]`・
非同期の入口・登録表）は新しい機能にもそのまま効きます。

先行 5 機能（camera-capture・document-scan・nfc-card-emulation・share-receive・home-widget）と、
手順の試行に使った `device-identifier` が実例です。迷ったら `fandhe-cap-nfc-card-emulation`（Android の JNI）と
`fandhe-cap-camera-capture`（iOS の FFI・ObjC）を見ます。

## 1. 移す対象の仕分け

| 対象 | 扱い |
|------|------|
| 端末機能でない行（`ui-widget-catalog`・`checkbox-list`・`dark-mode`・`gpu-backend` など） | crate を作らない |
| Windows・Web の実装がある機能 | `fandhe-platform-windows`（`open_url`・`SE_ERR_NOASSOC` を含む）/ `-web`（#1184・#1185）は済み。Windows は `src/windows.rs`（scaffold が移す）、Web は `fandhe-web-dom/src/<stem>.rs` を `src/web.rs` へ `git mv` して手で移す（下の「Web の移し方」）。`inventory` の注意は読み流してよい |
| driver が egui 固有の読み書き口（`fandhe_render_egui::EguiSenderExt`）を使う機能 | 機能 crate は egui 非依存のため、そのままは移せない。拡大率・フォーカス・ファイルのドラッグ・ポインタ押下は `sender.host_view()`（`fandhe_runtime::HostView`、§13）で読み書きできる。画面の読み戻し・ウィンドウ操作・入力欄のヒントも `HostView` にある（§17）。全画面の切り替え・画素密度・キャンバス入力も `HostView` にあり、`EguiSenderExt` は撤去した（§24） |
| 実装が共有ファイル（`device/android.rs`・`device/ios.rs`・`MainActivity.java`）に埋まった古い型（tts・file-picker・mic-record など） | `scaffold` では動かせない。`inventory` の参照行を見て手で切り出す |
| 対応表の id と stem が違う機能（`http-get` → `http`、`dynamic-type` → `text_scale` など） | `--module <stem>` で渡す |
| stem が複数ある機能 | stem ごとに手で移す。`scaffold` は 1 stem だけ扱う |

## 2. 定型レイアウト

```text
crates/fandhe-cap-<id>/
├── Cargo.toml          # 依存と [package.metadata.fandhe]
├── build.rs            # ObjC があるときだけ
├── src/lib.rs          # crate doc・unsafe の属性・mod・再公開
├── src/contract.rs     # ← fandhe-device/src/<stem>.rs
├── src/error.rs        # <Pascal>Error
├── src/driver.rs       # ← fandhe-egui-proxy/src/device/<stem>.rs
├── src/<os>.rs         # ← device/<os>_<stem>.rs（android・apple・ios・macos・windows）
├── ios/ macos/ apple/  # ← fandhe-egui-proxy の同名ディレクトリの .m・.h・.swift
└── android/java/com/fandhe/platform/   # ← <Pascal>Helper.java
```

- `unsafe` を持たなければ `#![forbid(unsafe_code)]`。持つなら、該当 OS だけ `deny` へ緩める `cfg_attr` の組にする
  （`fandhe-cap-camera-capture` と同じ形）。`scripts/audit/unsafe-audit.sh` は `fandhe-cap-*` のクレートルートに
  `forbid(unsafe_code)` が無ければ違反にする
- 宣言の `frameworks` には基盤（Foundation・UIKit・AppKit・CoreGraphics・QuartzCore）を書かなくてよい。`verify-scope` が基盤の framework
  （`crates/cargo-fandhe/src/scope.rs` の `BASE_FRAMEWORKS`）を禁止の対象にしないため、書いても判定は変わらない
- 画面の状態型（`fandhe_core::screens`）を参照してよいのは `driver.rs` だけ。契約と OS 実装は依存させない

## 3. 手順

```bash
node scripts/device/migrate-capability.mjs inventory <id> [--module <stem>]
node scripts/device/migrate-capability.mjs scaffold <id> [--module <stem>] [--dry-run]
```

1. `inventory`: 対応表の `impl` の実在、移動先、`DeviceError` のバリアント、機能間の共有、共有ファイル内の参照行を読む
2. 共有コードを `consumer-app-structure.md` §8 の表で仕分ける。他機能の OS 機能を実際に使うなら機能 crate 同士の依存、
   型・検証だけなら `fandhe-device` に残す
3. `scaffold`: `git mv`、`Cargo.toml`・`error.rs`・`lib.rs`・`build.rs` の生成、参照の機械的な置換を行う。
   最後に `sync` を呼び、残件（手作業）を表示する
4. 手作業（次の表）
5. 検証（4 章）

### 手作業の項目

| 項目 | 内容 |
|------|------|
| 共通部品への置換の確認 | `crate::app::CompletionSender` → `fandhe_runtime::CompletionSender`、`super::request_slot` → `fandhe_runtime::request_slot`、`crate::{android,ios}::request_repaint()` → `fandhe_runtime::request_repaint()`、`crate::android::android_app()` → `fandhe_platform_android::android_app()`、`JniCallFailed` → `fandhe_platform_android::JniCallFailed`（`scaffold` が置換する） |
| エラー型 | `<Pascal>Error` の文言を固定するテストを足す。写せないバリアント（`Io` など）は `error.rs` に手で足す |
| `driver.rs` | import を直し、入口を `pub fn platform_<stem>()`（stem は crate 名から作る。`--module` で違っても揃える）にして役割を doc に書く。`sync --check` が crate ルートからの公開を検査する。テストの `egui_sender` は `CompletionSender::new(tx, Arc::new(NoopWaker))` に直す（`fandhe-cap-camera-capture` のテストと同じ形） |
| JNI | `MainActivity` のインスタンスメソッド呼び出しをやめ、Helper の static メソッドを `fandhe_platform_android::with_activity_class` で呼ぶ。Helper は渡された Context から `getApplicationContext()` を取る。JNI の署名は Java と Rust の 2 か所で照合する。手本は `fandhe-cap-nfc-card-emulation/src/android.rs` |
| ObjC | `build.rs` の `compile_objc` に framework を渡す。`.m` 冒頭コメントのパスを直す |
| ライフサイクル | Activity のライフサイクルに参加する機能は `FeatureLifecycleProvider`（`fandhe-platform-android`）を使い、宣言の `components` に provider を書く |
| 宣言 | 権限・usage description・framework・`<queries>`・コンポーネントを `[package.metadata.fandhe]` に書き、`cargo run -p cargo-fandhe -- check` で現行の設定と突き合わせる |
| 共有ファイル | `fandhe-egui-proxy/src/device.rs` の `mod` 宣言、`fandhe-egui-proxy/build.rs` の `compile_ios_*`、`fandhe-device/src/lib.rs` の `pub mod`、`MainActivity.java` の受け口、`fandhe-gallery/src/screens/registry.rs` の effect の参照先を直す。他機能の SAFETY コメントが移した関数を根拠に指している場合は元の根拠へ直す |
| 対応表 | `docs/device/capabilities/<id>.json` の `impl` を新しいパスにする |
| 終了処理・再生成時の破棄 | crate ルートから `shutdown`・`stop_shared_*`・`reset_*` を出したら、`driver.rs` の `register_teardown()` で登録表へ登録し、公開の入口と `driver` の `pub fn` の先頭で呼ぶ（§34）。入口 crate の `lifecycle.rs` には足さない |
| crate doc | 役割・呼び出し元・守る範囲と守らない範囲を `lib.rs` に書く（`code-comment-style.md`）。`docs/architecture/device-bridge-contracts.md` の自己点検を移行 PR でも行う |

### PR の切り方

1 PR = 互いに参照する組 1 つ。組が違えば PR を分けます（1 機能ずつ移せる機能は 1 機能 1 PR）。
大きさの目安は [pr-size.md](pr-size.md) です（目安で規則ではない）。

避ける例: 第 11 束（#1331）は、互いの OS 実装を参照する 5 組・13 機能を 1 本の PR #1343
（+7,690 / −4,355 行・216 ファイル）で移しました。自動レビューの P1 が 17 件・10 巡出て、開いてからマージまで約 42 時間かかりました。

## 4. 検証

| 確認 | コマンド |
|------|---------|
| 整形・lint | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| テスト | `cargo test --workspace --all-features` |
| テストの移動漏れ | 移行前に `cargo test -p fandhe-device -p fandhe-egui-proxy -- --list` の `<stem>` を含む件数を控え、移行後の `cargo test -p fandhe-cap-<id> -- --list` の件数と照合する（減っていないこと） |
| 宣言 | `cargo run -p cargo-fandhe -- check`、`cargo test -p cargo-fandhe` |
| 対応表 | `node scripts/device/build-capabilities.mjs --check` |
| unsafe | `bash scripts/audit/unsafe-audit.sh` |
| iOS | `scripts/ios/check-lib.sh`（iOS の cfg を触るため必須。CI では検査されない） |
| Android | `bash scripts/android/build-android.sh`。NDK が無ければ CI の android-env（`android NDK/Gradle 導入`。debug の 3 ABI クロスビルドを行う）で確認し、PR 本文に未検証と書く |
| wasm・Windows | `cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown --all-features -- -D warnings`、`cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings` |
| ツール | `node --test scripts/device/migrate-capability.test.mjs`、`node scripts/device/migrate-capability.mjs sync --check`（全機能 crate の公開入口と一覧のずれ） |
| 実挙動 | デスクトップで `FANDHE_PROXY_APP=<screen> cargo run -p fandhe-gallery` を起動し、従来どおりの表示になること |

iOS・Android の実機での確認は人間担当です。移行 PR では行わず、PR 本文に明記します。

## 5. 一覧の同期

機能 crate を足しても、次の一覧は手で編集しません。

| 一覧 | 仕組み |
|------|--------|
| `Cargo.toml` の `members` | glob（`crates/fandhe-cap-*`） |
| `scripts/android/build-android.sh` の `-p` | `crates/fandhe-cap-*/` から導出 |
| `scripts/ios/check-lib.sh` の `-p` | 同上 |
| `scripts/audit/unsafe-audit.sh` | `fandhe-cap-*` の接頭辞の規則 |
| `fandhe-gallery/Cargo.toml` の feature `device` と依存、`platforms/android/app/build.gradle.kts` の `srcDirs` | `BEGIN fandhe-cap` / `END fandhe-cap` の間を `node scripts/device/migrate-capability.mjs sync` が書き直す（冪等） |

`sync --check` は書き込まず、目印ブロックのずれと、公開入口 `pub fn platform_<stem>()` の欠けを検査します（ずれ・欠けがあれば終了コード 1）。
`sync` は目印が無いと失敗します。`tests/gen.rs`（cargo-fandhe）が `build.gradle.kts` の行を文字列で照合するため、glob にはしていません。

## 6. 並列で作業するときの注意

- 一覧の衝突は片側を取って `sync` をやり直す。`Cargo.lock` は取り直す（`cargo metadata` で再生成）
- 共有ファイル（`device.rs`・`fandhe-egui-proxy/build.rs`・`MainActivity.java`・`registry.rs`）は同じ箇所を触りやすい。
  該当行の削除だけに留め、整形や並べ替えを混ぜない
- 連番つきのファイルは作らない

## 7. 共有コードの過渡期の規則と Web の移し方（第 1 束 #1186）

- 未移行のモジュールが使い続ける記号（例: `fandhe_device::http::{check_url, MAX_BODY_BYTES}`）は `fandhe-device` に残し、
  機能 crate が `fandhe-device` に依存して参照する。`fandhe-device` から機能 crate へは依存させない
- 機能 crate の終了時の片付け・Android の画面ゲート・再生成時の破棄は、最終成果物（`fandhe-gallery`）が呼ぶ。
  `fandhe-egui-proxy` から機能 crate へは依存しない（`fandhe-egui-proxy::device::shutdown` は未移行の機能の停止だけを持つ）
- Web: `fandhe-web-dom/src/<stem>.rs` を `crates/fandhe-cap-<id>/src/web.rs` へ `git mv` し、
  `crate::mount::Applier` を `fandhe_platform_web::Applier` に直す。ブラウザ API の依存は wasm32 の target 依存に書く。
  内側の `mod web` は親と同名で clippy に怒られるため `mod browser` などにする。ブラウザ側の解放が要る機能は
  effect の入口で `fandhe_platform_web::on_mount_release` を呼び、`fandhe-web-dom` の `release_features` から行を消す。
  `fandhe-web-dom` は機能 crate に依存して `demo.rs` から effect を呼ぶ
- Web の移行の完了条件: `platform_<stem>()` の wasm32 分岐（`#[cfg(target_arch = "wasm32")]` で `web.rs` の実装を返し、
  fallback 行の `not(any(...))` にも `target_arch = "wasm32"` を足す）、または wasm32 の begin / poll があり、
  `#[fandhe::main]`（egui の canvas）の Web から呼べること。`Applier` 版の effect だけを移すと DOM 出力の画面にしか届かず、
  利用者のアプリでは `Unsupported` のまま残る（#1456）。前例は `fandhe-cap-network-status`（同期の入口と `setInterval` の画面 effect が
  同じ読み取り関数を使う）と `fandhe-cap-eye-dropper`（begin / poll と画面 effect が同じ slot を使う）。
  wasm32 では `std::time::Instant::now()` が panic するので、wasm32 の道で時刻が要るときは `web_time` を使う
- Promise を 1 回待つだけの機能（#1509 の clipboard・share-sheet・notification・app-badge・device-info・audio-devices・
  local-fonts）は、wasm32 の入口を `begin_<stem>` / `poll_<stem>` / `discard_<stem>`（契約 3.2 節）にそろえる。
  同期の `platform_<stem>()` は Promise を待てないため wasm32 でも `Unsupported` のまま残す。共通の部品は足さず、
  各 driver の `bridge`（`RequestSlot`・画面の `SlotOwner`・`PublicEntry`）を wasm32 にも置いて画面 effect と同じ slot を使う
  - begin はブラウザ API を同期で呼んでから戻る（transient activation が要る API の前に `await` を挟まない）。
    API が無い・同期例外は `Err` で、結果は届かない
  - Promise の確定を `spawn_local` で待ち、id で照合して結果を置いてから `fandhe_runtime::request_repaint()`。
    discard 済み・古い id の結果は捨てる
  - 期限は張らない（Promise は取り消せない）。確定するまで次の begin は画面・公開入口とも busy で断る
  - 画面 effect はマウントごとの発送記録で同じ要求を二重に始めない。確定したら slot を片付けてから画面へ書き戻し、
    破棄済みのマウントへは書かない
- 認証・決済の 4 機能（#1510 の biometric-auth・passkey-signin・digital-credentials・payment-request）も上の形にそろえる。
  違いはブラウザ側で取り消せること（WebAuthn・Digital Credentials は `AbortSignal`、Payment Request は `abort()`）で、次を足す
  - discard は記録を捨てたうえで、進行中の要求を取り消す（取り消せる操作を取り消さないと、利用者が OS の画面を閉じるまで
    次の begin が busy のまま残るため。`consumer-app-structure.md` 8.2 節）。Promise が確定するまで busy は解かず、確定した結果は
    id で照合して捨てる。取り消しが間に合わず OS 側で済んだ操作（パスキーの登録など）は未確定として扱う
  - 取り消し用の手（`AbortController`・`PaymentRequest`）は slot の進行中の要求 1 件に結びつけて持つ。画面のマウント破棄で
    取り消すのは画面の要求だけ。biometric-auth は移す前と同じくマウント破棄・`pagehide` では取り消さない（reject の表に
    `AbortError` の行が無く、取り消すと公開側に `Failed` が届くため）。`pagehide` で取り消す機能（passkey-signin・digital-credentials・payment-request）は公開入口の
    要求も取り消し、公開側の poll は取り消しの結果（`NotAllowed`・`Cancelled`）を返す
  - 入口は既存の公開入口があればその wasm32 分岐にする（passkey-signin は `begin_passkey_signin` 系、payment-request は
    `start_payment_check` / `start_payment` / `poll_payment` に `discard_payment` を足す）。無ければ `begin_<stem>` 系を足す
    （biometric-auth・digital-credentials）。digital-credentials の driver は slot を持たないため wasm32 に `bridge` を足す
  - 各 crate の `contract.rs` の「Web（wasm32）」節が、入口・開始の失敗・結果の写像・取り消しの扱いの正
- 機器の選択の 4 機能（#1511 の bluetooth-le・usb-device・serial-port・contacts）も上の形にそろえる。違いと足すことは次のとおり
  - 選択ダイアログ（`requestDevice`・`requestPort`・`contacts.select`）はページから閉じられない（`AbortSignal` を受けない）。
    #1509 と同じく discard は記録を捨てるだけで、Promise の確定まで次の begin は busy。画面のマウント破棄・`pagehide` でもダイアログは閉じない（移す前と同じ）
  - 4 機能とも既存の公開入口が同期だけのため、wasm32 の `begin_<stem>` 系を新しく足す（`begin_bluetooth_le`・`begin_usb_device(api)`・
    `begin_serial_port`・`begin_contacts`）。usb-device は WebUSB / WebHID を選ぶ新しい列挙と、Web 専用の `UsbDeviceError::Cancelled` を足す
  - ダイアログを閉じた操作はキャンセルで返し、0 件の成功・失敗に畳まない。許可や失敗も成功に見せない
  - serial-port は選択の確定後の往復（open〜close）を取り消せる。discard は画面のマウント破棄と同じく保留中の読み書きを解いて
    後片付けを通し、済むまで次の begin を busy にする。`Instant::now()` に届く専用ワーカーと `drive_with` は wasm32 から外し、
    期限は `performance.now()` で測る
  - bluetooth-le の `stop_shared_scan` は wasm32 では Web の要求に触れない（ダイアログが残ったまま次の begin を通さないため）
  - 各 crate の `contract.rs` の「Web（wasm32）」節が正。DOM 出力の画面の挙動は移す前と変えない
- 画面の制御の 5 機能（#1512 の screen-wake-lock・screen-orientation・fullscreen-immersive・flashlight・multi-display）も上の形にそろえる。
  違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - screen-orientation・fullscreen-immersive は trait が依頼と読み戻しに分かれているため、begin / poll を足さず、同期の
    `platform_<stem>()` に wasm32 分岐を足して `web.rs` の実装を返す。DOM 出力の画面の effect も同じ実装を使う
  - screen-orientation は公開入口と画面のマウントの依頼を `web.rs` の調停役 1 つへ通す（`contract.rs` の「調停役」）。
    入口ごとに世代・保留・巻き戻し・全画面の印を持たない。DOM 出力の画面の保留は調停役の受付番号の待ち手にする
  - screen-wake-lock・flashlight・multi-display は `begin_<stem>` 系を新しく足す。状態を読む同期の入口（`screen_wake_lock_held`・
    `flashlight_is_on`）と、multi-display の Web 専用の `MultiDisplayError::PermissionDenied` も足す
  - 3 機能の公開入口は自分だけの `RequestSlot` と資源を持ち、画面と共有しない（上の「確定まで画面・公開入口とも busy」の例外）
  - ネイティブ版の effect が `Instant::now()` に届く機能（screen-orientation・fullscreen-immersive・flashlight・multi-display）は、
    その effect を `cfg(not(target_arch = "wasm32"))` で外し、同名の wasm32 版を置く。期限は `performance.now()` で測る
  - DOM の effect はマイクロタスクへ遅らせて走るため、連打で同じ世代を観測し直す。発送記録（発送済み・途中）で二重に始めない
- 長く続く処理の 5 機能（#1513 の on-device-llm・translation・speech-recognition・mic-record・screen-capture）も上の形にそろえる。
  違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - on-device-llm・translation は `begin_<stem>` 系を新しく足し、公開入口は自分だけの `RequestSlot` を持つ（#1512 の 3 機能と同じ例外）。
    要求ごとの `AbortController` で、discard・期限・`pagehide` のどれでも中止し、作ったセッション・翻訳器はすべての経路で `destroy()` する
  - speech-recognition・mic-record・screen-capture は既存の公開入口の wasm32 分岐にし、画面と slot を共有する（ネイティブと同じ）。
    認識セッション・ストリーム・録画器は slot の要求 1 件に結びつけ、作る・止める・捨てるのは slot の持ち主の経路だけにする。
    screen-capture は `platform_screen_capture()` に wasm32 分岐を足して Web のエンジンを返す
  - 5 機能ともネイティブ版の effect が `Instant::now()` に届くため、`cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。
    期限・長さは `performance.now()` で測る
  - 画面のマウントの破棄は `fandhe_platform_web::on_mount_release` で、そのマウントの要求だけを止める。今の `fandhe-web-dom` は
    mic-record・speech-recognition のマウント破棄で止めず、長さを `Date.now()` で測るため、移す前に別のコミットで直す
- 変換・監視の 3 機能（#1514 の media-transcode・video-transcode・file-watch）も上の形にそろえる。違いと足すことは次のとおり
  （`consumer-app-structure.md` 8.2 節）
  - media-transcode・video-transcode は `begin_<stem>` 系を新しく足し、公開入口は自分だけの `RequestSlot` を持つ。出力はネイティブと
    同じ m4a / MP4 で、`fandhe-device` の書き出し（移す前に別 PR で足し、自分で書いたものを `check_m4a` / `parse_mp4_video` に通す往復の
    試験を置く）で包む。公開入口の形式は AAC-LC・H.264 に限り、他しか使えないブラウザは `Unsupported` と対応表の `note` に書く
  - file-watch は `platform_file_watch()` に wasm32 分岐を足して Web のエンジンを返し、走査に `begin_file_watch_scan` 系を足す
  - 3 機能ともネイティブ版の effect（変換は `Instant::now()`、監視は `std::fs`）を `cfg(not(target_arch = "wasm32"))` で外して
    同名の wasm32 版を置く。マウントの破棄は `on_mount_release` で、そのマウントの分だけを止める
  - 移す前に直す既存の不具合は無い（3 機能とも `release_features` に入っていて、`performance.now()` で測っている）
- 隠した input 要素の 6 機能（#1515 の file-picker・tsv-parse・photo-picker・barcode-scan・video-capture・color-picker）も上の形に
  そろえる。違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - 先に `fandhe-platform-web` に隠した input の土台（`hidden_input`）を足す PR を出し、各機能の PR はそれを使う。今の
    `fandhe-web-dom` の `file_picker.rs` の `drive`・`ACTIVE`・`release`・`read` と `color_picker.rs` の `ACTIVE` を土台へ寄せ、
    機能ごとに `<input>` の生成・購読・解放を書かない。マウントの分の解放は土台が `on_mount_release` に登録する
  - 機能 crate の `on_mount_release` は、土台の外で持つ資源（photo-picker の blob URL、video-capture の読み取り中の `<video>`）だけを解く
  - file-picker（tsv-parse を含む）・photo-picker・barcode-scan は既存の `begin_<stem>` 系に wasm32 分岐を足す。color-picker は
    begin / poll に足し、`discard_color_pick` を新しく足す。video-capture は `raw_platform` に wasm32 の腕を足す。公開入口は自分だけの
    `RequestSlot` を持つ（video-capture はネイティブと同じ bridge）。barcode-scan は wasm32 で写真選択の crate に依存しない
  - 5 crate ともネイティブ版の effect（OS の選択画面への橋渡し）を `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く
  - 機能ごとの PR では確定・discard・画面の破棄の後に、表・記録・`Closure`・バイト列・object URL・`ImageBitmap` が残らないことを
    試験か手順で確かめる（#1599 の取り残しを繰り返さない）
  - 移す前に直す既存の不具合は無い（6 機能の資源は `release_features` の `file_picker`・`color_picker`・`video_capture` の 3 行で
    解かれていて、`fandhe-device` の `file_picker` の `SystemTime::now()` は試験の中だけ）
- カメラの映像を受ける 2 機能（#1516 の camera-capture・camera-preview-stream）も上の形にそろえる。違いと足すことは次のとおり
  （`consumer-app-structure.md` 8.2 節）
  - 先に `fandhe-platform-web` にカメラの土台（`camera`）を足す PR を出し、各機能の PR はそれを使う。今の `fandhe-web-dom` の
    `camera_capture.rs`・`camera_preview_stream.rs` が別々に持つ `getUserMedia` の前提の確かめ・例外の `name` の分類・`<video>` と
    `<canvas>` の生成・トラックの停止を土台へ寄せる。同じ PR で `png_data_url` を幅・高さ・RGBA を受け取る純関数にして土台へ移す
    （camera-preview-stream の画面がフレームを `apply_in_place` で書き換えるのに要り、機能 crate は `fandhe-web-dom` に依存できないため）
  - camera-capture は `begin_camera_capture` 系を新しく足し、公開入口は自分だけの `RequestSlot` を持つ。camera-preview-stream は
    `platform_camera_preview_stream()` に wasm32 分岐を足して Web の実装を返す。後者は `shutdown` を持つので、wasm32 版の effect の
    1 文目でも `register_teardown()` を呼ぶ
  - 2 crate ともネイティブ版の effect（camera-capture は `std::thread::spawn`、camera-preview-stream は `CompletionSender` と受信口）を
    `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。マウントの破棄は `on_mount_release` で、そのマウントの分だけを止める
  - 機能ごとの PR では確定・discard・画面の破棄・`pagehide` の後に、表・`Closure`・トラック・`<video>` の `srcObject` が残らないことを
    試験か手順で確かめる（#1599 の取り残しを繰り返さない）
  - 移す前に直す既存の不具合: `fandhe-web-dom` の `camera_capture.rs` は `release_features` に行が無く、マウントの破棄で撮影を止めず
    （確定か期限で止まるまでカメラが点く）、世代の表 `NEXT_GENERATION` にマウントの分が残り続ける。土台の PR の中の別のコミットで、
    `release_mount` を足して直す
- メディア要素を使う 4 機能（#1517 の media-playback・now-playing-controls・media-cast・picture-in-picture）も上の形にそろえる。
  違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - 先に `fandhe-platform-web` に WAV を鳴らす `<audio>` の土台（`audio`）を足す PR を出し、media-playback と media-cast の PR は
    それを使う。今の `fandhe-web-dom` の `media_playback.rs`・`media_cast.rs` が別々に持つ Blob と blob URL の生成・`<audio>` の生成・
    `play()` の例外の `name` の分類・`src` を外して revoke する後片付けを土台へ寄せる。now-playing-controls と picture-in-picture は
    土台を使わない
  - 4 crate とも `platform_<stem>()` に wasm32 分岐を足して Web の実装を返す。どれも `shutdown`（media-cast は `release`）を持つので、
    wasm32 版の effect の 1 文目で `register_teardown()` を呼ぶ
  - 4 crate ともネイティブ版の effect（now-playing-controls 以外は期限を `Instant` で測り、now-playing-controls の `sync_audio_play` は
    `CompletionSender` と共有の受信口 `commands()` を使う）を `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。
    マウントの破棄は `on_mount_release` で、そのマウントの分だけを解放する（`fandhe-web-dom` の `mount.rs` の `release_features` から
    4 行を消す）
  - 今は `fandhe-web-dom` の `media_playback::audio_play_effect` の末尾で `now_playing::sync` を呼んでいる。移した後は gallery の
    `screens/registry.rs` と同じく呼ぶ側（`fandhe-web-dom` の demo）で 2 つの effect を合成し、2 crate を互いに依存させない。
    そのため now-playing-controls の PR は media-playback の PR の後に出す
  - 移す前の `pagehide`・`visibilitychange` の購読は消さない（#1611 の指摘を繰り返さない）。どの機能がどちらで何をするかは各 crate の
    `contract.rs` の「Web（wasm32）」節
  - 機能ごとの PR では停止・画面の破棄・`pagehide`・持ち主の交代の後に、表・`Closure`・`<audio>` / `<video>`・blob URL・トラック・
    タイマー・`mediaSession` の handler が残らないことを試験か手順で確かめる（#1599 の取り残しを繰り返さない）
  - 移す前に直す既存の不具合は無い（4 機能とも `release_features` に行があり、時刻は `performance.now()` で測り、`Instant`・
    `SystemTime` を使わない）
- Service Worker を使う 2 機能（#1518 の background-task・background-download）も上の形にそろえる。違いと足すことは次のとおり
  （`consumer-app-structure.md` 8.2 節）
  - 先に `cargo-fandhe` に機能の宣言 `web.files`（機能 crate の中のファイルを Web の成果物の直下へ写す。アプリの `web/` と同名なら
    エラー）を足す PR と、`fandhe-platform-web` に Service Worker の土台（`service_worker`）を足す PR を出す。土台の PR で、今の
    `fandhe-web-dom` の `background_download.rs` が借りている `background_task.rs` の `wait_until_active`・`to_device_error` と、
    2 画面が別々に持つ登録・例外の `name` の分類を土台へ寄せる
  - 2 crate とも trait が依頼と読み戻しに分かれているので、`platform_<stem>()` に wasm32 分岐を足して Web の実装を返す
    （screen-orientation と同じ）。`shutdown` を持たないので `register_teardown()` は呼ばない
  - 2 crate ともネイティブ版の effect（`std::thread::spawn`）を `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。
    background-download はマウントの破棄を `on_mount_release` で解き、`release_features` の行を消す。background-task は 1 回限りの
    タイマーだけで、解放の登録は要らない
  - Service Worker のスクリプト（`fandhe-web-dom/web/background-*-sw.js`）は機能 crate の `web/` へ `git mv` し、
    `scripts/web/build-wasm-dom.sh` の写し元を直す
  - 機能ごとの PR では依頼の確定（成功・失敗）・画面の破棄の後に、表・進行中の印・`Closure`・タイマーが残らないことを試験か手順で
    確かめる（#1599 の取り残しを繰り返さない）
  - 移す前に直す既存の不具合は無い（background-download は `release_features` に行があり、background-task のタイマーは 1 回限り。
    どちらも `Instant`・`SystemTime` を使わない）
- 起動時の入力・manifest の 4 機能（#1519 の url-scheme・app-shortcuts・share-receive・file-association）も上の形にそろえる。
  違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - `fandhe-platform-web` に土台は足さない（共有するのは `query_param_bytes` だけ。理由は同 crate の doc）
  - 4 crate とも trait が同期で結果を返せるので、`platform_<stem>()`（app-shortcuts は検査の wrapper の内側）に wasm32 分岐を足す。
    どれも `shutdown` を持たないので `register_teardown()` は呼ばない
  - 4 crate ともネイティブ版の effect を `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。受け口と 1 回限りの読み込みは
    公開入口と画面で共有する。file-association はマウントの通知先を `on_mount_release` で外し、`release_features` の行を消す
  - `fandhe-web-dom` の `url_scheme.rs` は url-scheme と app-shortcuts の 2 機能を持つので、先に url-scheme を移し、ショートカットの
    部分は app-shortcuts の PR で移す。2 つの effect の合成は `fandhe-web-dom` の demo に置き、2 crate を互いに依存させない
  - manifest の `shortcuts`・`file_handlers` は #1519 の時点では `fandhe-web-dom` の基礎 manifest に残した。#1627 で機能の宣言へ移した
    （`share_target` と同じ形。値・基礎 manifest との衝突は `capability-declaration.md` 2〜4・7 節、利用者の移し方は
    `consumer-app-structure.md` 8.2 節）。移す PR は次をそろえる
    - cargo-fandhe: `WEB_MANIFEST_MEMBERS` に 2 つを足し、メンバーごとの値の形を検査する。基礎 manifest との衝突は、到達した機能が
      書くメンバーだけをエラーにする（`share_target` も同じ規則へそろえる）
    - 2 crate の `Cargo.toml` に宣言を書く。app-shortcuts の `driver.rs` の照合テストは、基礎 manifest ではなく宣言を読む
      （iOS の `info-plist` の照合と同じ）
    - `fandhe-web-dom`: 基礎 manifest から 2 つを消し、`index.html` がクエリ `url`・`file_launch` で画面を選ぶ。
      cargo-fandhe の `web_dom_demo_manifest_keeps_share_target` の期待値を新しい着地 URL に直す
    - 2 crate の `contract.rs` の「`web.manifest` へは移さない」と、対応表（`docs/device/capabilities/`）の Web の `api`・`impl` を直す
  - 移す前に直す既存の不具合は無い（file-association は `release_features` に行があり、4 つとも受信時刻に `Date.now()` を使い、
    `Instant`・`SystemTime` を使わない）
- WebXR の 2 機能（#1520 の ar・ar-camera-view）も上の形にそろえる。違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - 2 機能は同じ crate（`fandhe-cap-ar`）で Web の実装も 1 つなので、`fandhe-platform-web` に土台は足さない（理由は同 crate の doc）。
    `ar.rs` を `web.rs` へ移す 1 本の PR で、2 機能の対応表の行を一緒に更新する
  - compass-heading（#1506）と同じく、`platform_ar()` に wasm32 分岐を足して Web の実装を返し、ネイティブ版の `ar_show_effect`
    （`Instant::now()` に届く）を `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。期限は `performance.now()` で測る
  - セッションはページに 1 本で、公開入口と DOM 出力の画面が同じものを読む。`dom-overlay` の root は公開入口が `document.body`、
    画面がマウント先。マウントの解放は `on_mount_release` で登録し、`release_features` の行を消す。`shutdown` を持たないので
    `register_teardown()` は呼ばない
  - `fandhe-web-dom` の `is_current` は ar だけが使うので、移すときに消す
  - 移す前に直す既存の不具合は無い（`Instant::now()` に届くのはネイティブ版の effect だけで、`fandhe-web-dom` の `ar` は
    `performance.now()` で測っている）
- DOM 要素に依存する 5 機能（#1521 の autofill-otp・drag-drop・pen-stylus・print・print-screen）も上の形にそろえる。
  違いと足すことは次のとおり（`consumer-app-structure.md` 8.2 節）
  - `fandhe-platform-web` に土台は足さない（使う crate が 1 つずつ。理由は同 crate の doc）。1 crate 1 PR で、print と
    print-screen は同じ crate なので 1 本の PR で 2 機能の対応表の行を一緒に更新する
  - print・pen-stylus・drag-drop は `platform_<stem>()` に wasm32 分岐を足して Web の実装を返す。autofill-otp は分岐を足さず
    （描画層へ委譲して `Unsupported`）、対応表の「DOM 出力のみ」を残して `note` に理由を書く
  - 4 crate ともネイティブ版の画面 effect を `cfg(not(target_arch = "wasm32"))` で外して同名の wasm32 版を置く。print は取り込み段
    （`CAPTURE` と `Instant::now()`）も、drag-drop はデスクトップの経路（`std::thread::spawn`）も外す。autofill-otp の DOM 出力の
    effect は `otp_input_effect` から `autofill_otp_effect` へ名前をそろえる
  - マウントの解放は `on_mount_release` で登録し、`release_features` の行を消す。どれも `shutdown` を持たないので、wasm32 で
    `register_teardown()` が登録するものは無い
  - 移す前に直す既存の不具合: `fandhe-web-dom` の `drag_drop.rs` は `release_features` に行が無く、マウントの破棄で `document` の
    リスナー・監視のタイマーと rAF・`ENTRIES` の行が残る。drag-drop の PR の中の別のコミットで直す。`fandhe-device` の drag_drop・
    file_picker の `SystemTime::now()` は試験の中だけで、wasm32 の本実装からは届かない（直すものは無い）
- 移した機能の対応表の web セルは、`impl` を機能 crate へ書き直し、`detail` の「DOM 出力のみ」と `note` 先頭の
  「`#[fandhe::main]`（egui の canvas）の Web では Unsupported」を外す
- wasm32 で解決できない依存（`ureq` など）は native の target 依存にし、driver も `cfg(not(target_arch = "wasm32"))` で外す
- 純関数のテストが private 関数に触れる場合は、元のモジュールに残る関数のテストを元の場所へ戻す

## 8. 第 2 束（#1187）で出た型

第 2 束（pedometer・ml-inference・power-state・screen-wake-lock・ar・call-ui・live-activity・haptics・nlp・calendar）で
はじめて出た型と、その扱いです。

| 型 | 扱い |
|----|------|
| edition 2024 への移行で壊れる書き方 | `scaffold` が `gen` を `r#gen`（読みやすい名前へ変えてよい）、`extern "C" {}` を `unsafe extern "C" {}`、`#[no_mangle]` を `#[unsafe(no_mangle)]` へ直す。入れ子の `if` / `if let` は let チェーンへ（`cargo clippy --fix` が直す）。`scaffold` の後に `cargo clippy -p fandhe-cap-<id> --all-targets` を通すと拾える |
| `DeviceError` の写し | `scaffold` は機能名か `_` だけを渡すバリアントを引数なしにし、`Internal("calendar save")`・`Internal(MODEL_NOT_READY)`・`Internal(stage)` のように機能名以外を渡すバリアントは `&'static str` つきで出して引数を残す。`Disabled` などの未写像バリアントは手で足す。バリアントが 0 件の機能（pedometer・ar・call-ui）は `error.rs` を作らない |
| MainActivity に埋まった Android 実装（haptics・nlp・calendar） | 機能 crate に `android.rs` と `<Pascal>Helper.java` を新設する。状態を持たない同期呼び出しは Helper の static メソッドだけにし、provider は作らない。保留中の要求・ランチャーを持つ機能は `FeatureLifecycleProvider` の派生と `HELPERS`（`WeakHashMap`）で Activity ごとに引く。Helper が無いときは失敗で確定する（結果が来ないまま待たせない）。`MainActivity` のクラスを Java から直接参照しない（起動 Intent は `getLaunchIntentForPackage`） |
| 文字列資源（call-ui・live-activity） | 機能 crate の `android/res/values/` に移し、宣言の `res` に書く。アプリの `strings.xml` からは消す |
| Swift の薄層（live-activity） | `Cargo.toml` に `links = "fandhe_cap_<id>"` を置き、`build.rs` の最後で `export_link_args()` を呼ぶ。最終成果物（gallery）の `build.rs` が `import_link_args("fandhe_cap_<id>")` を feature `device` が有効なときだけ呼ぶ。ウィジェット拡張が共有する Swift ファイルは機能 crate へ移し、`platforms/apple/project.yml` のパスを直す |
| Activity 再生成時の破棄・終了処理 | `reset_pending_tracking` は機能 crate が `pub` で公開し、gallery の `android_main` が呼ぶ。`fandhe-egui-proxy` の `android.rs` からは消す |
| macOS の usage description（calendar） | 機能の宣言（`[package.metadata.fandhe.macos]`）にキーを書き、文言は gallery の `[package.metadata.fandhe-app.macos.usage-descriptions]` に置く |
| 同じ機能の Web 実装が使う純関数・定数 | 機能 crate の `contract.rs` へ置き、`fandhe-web-dom` が機能 crate に依存する（`share-receive` と同じ形。power-state・ar・nlp）。機能 crate は wasm32 でも通るよう、OS 別の依存は `target` で外す。Web 実装の本体は `fandhe-web-dom` に残す |
| 他機能も使う純粋なコード（ar） | §7 の規則どおり `fandhe-device` に残して機能 crate が依存する（`camera_preview_stream`・`compass`）。OS に触れない縮小や待ちの追跡は §8 の「型・検証」の扱い |
| 他機能の OS 実装を参照している機能の後回し | 未移行の機能がこの機能の OS 実装を使っている間は移さない。`fandhe-egui-proxy` から機能 crate への依存は作らない。参照が解消してから移す（第 2 束では photo-picker・image-recognition・url-scheme） |
| 他の束の機能 crate に依存する機能の後回し | 機能 crate から機能 crate への依存は、依存先が `main` に入ってから足す（第 2 束では geofence→location、background-task→local-storage-kv、map-view→network-status） |
| 共有の SAFETY コメント | 移した関数を根拠に指しているコメントは、unsafe の根拠が共通層（`fandhe_platform_android::with_activity`）へ移った場合に、そこを指す形へ直す |
| 複数の stem・id と stem が違う機能 | `scaffold` が使えない。`git mv` で手で移し、対応表の `impl` を新しいパスへ書き換える |

## 9. 第 3 束（#1188）で出た型

第 3 束（accessibility-prefs・multi-display・audio-devices・local-fonts・file-watch・on-device-llm・media-transcode・app-badge・midi・passkey-signin・screen-capture）で
はじめて出た型と、その扱いです。

| 型 | 扱い |
|----|------|
| `build.rs` の framework・弱リンク | `scaffold` が出す `compile_objc` の framework は仮の値。元の `fandhe-egui-proxy/build.rs` の呼び出しと照合して直す（audio-devices は CoreAudio・AVFoundation）。弱リンク（`weak_link_framework`）や OS ごとの分岐を元の関数が持っていたら移す。弱リンクと Swift の薄層は `links` + `export_link_args()` で最終成果物へ届け、`fandhe-gallery` の `build.rs` が `import_link_args` を足す。ホストの `cargo test` で同じ機能 crate を直接の依存にする別 crate（`fandhe-web-dom`）にも `build.rs` で `import_link_args` が要る |
| 共有の MP4・base64url など OS に触れない部品 | 他機能も使う純関数は `fandhe-device` の同名モジュールに最小限だけ残し、機能 crate が参照する（media-transcode の box 走査と `DURATION_TOLERANCE`、passkey-signin の base64url）。失敗は理由を持たない型にして、呼び出し側が自機能のエラーへ写す |
| 前面の復帰・離脱に参加する機能 | `FeatureLifecycleProvider` の `onHostResumed` / `onHostPaused`（screen-capture が使う）。どちらも `Activity.onResume()` / `onPause()` の中、つまり `super.onResume()` / `super.onPause()` の中で呼ばれる。従来の `MainActivity` は `super` の後で helper を呼んでいたため、`super` に対する前後だけが違う |
| Activity に紐づく helper（app-badge・midi・passkey-signin・screen-capture） | Helper を `HELPERS`（`WeakHashMap`）で Activity ごとに引く。コンストラクタは private にし、Rust から呼ぶ入口は第 1 引数が `Activity` の static メソッドにする。helper が無いときは結果が来ないまま待たせず、失敗で確定する。`onDestroy` を持つ helper は provider の `onHostDestroyed` から `detach` 経由で呼ぶ |
| 1 つの Helper が Context を取る同期呼び出し | `read(Context)` を `read(Context activity)` にして、先頭で `activity.getApplicationContext()` を取る。`MainActivity` の 1 行ラッパーは消す |
| 前面サービス（screen-capture） | サービス本体を機能 crate の `android/java` へ移し、宣言の `components`（`kind = "service"`、`attributes = { foregroundServiceType = ... }`）と `permissions` に書く。Manifest の要素は宣言と完全に一致させる |
| Credential Manager など Gradle の依存（passkey-signin） | 宣言の `gradle` に書く。版は `scripts/android/versions.env` と一致させる（cargo-fandhe の突き合わせテストが確かめる） |
| 文字列資源（app-badge） | 機能 crate の `android/res/values/strings.xml` へ移し、宣言の `res` に書く。アプリの `strings.xml` からは消す |
| 共通層へ上げる小さな部品 | 複数の未移行機能が使う JNI 文字列の読み取り（`read_ble_string`）は `fandhe-platform-android::read_bounded_string` へ上げ、`fandhe-egui-proxy` の同名関数は委譲にする。フレームごとの経過時間の実測（`measure_dt_ms`）は `fandhe-runtime::tick` へ上げた |
| 経路が終了処理を持つ機能（midi） | 終了時の停止は `fandhe-gallery` の終了フックが呼ぶ（§7） |

### 後回しにした機能と理由

| 機能 | 理由 | 解消の見込み |
|------|------|--------------|
| network-status | 未移行の `fandhe_apple_lan_discovery.m` が `fandhe_apple_network_status_read` を呼ぶ | lan-discovery と一緒に移す （第 12 束 #1332 で移した、§22） |
| device-info | 未移行の `apple_quick_settings_tile.rs` が `macos_device_info::implementation()` を呼ぶ | quick-settings-tile の後 （第 11 束 #1331 で移した、§20） |
| now-playing-controls | `media_playback`（egui-proxy・web-dom の両方）が `now_playing::sync*` を呼ぶ | media-playback と同じ PR で移す （第 11 束 #1331 で移した、§20） |
| pen-stylus | Android が `MainActivity.dispatchTouchEvent` の上書きを要する。provider では置き換えられない | 口は #1327 で入った（§18）。`HostInput.addTouchObserver` で移せる （第 14 束 #1334 で移した、§24） |
| picture-in-picture | Android が `onPictureInPictureModeChanged` の上書きと `<activity supportsPictureInPicture>` 属性を要する | PiP の切り替わりの口は #1327 で入った（§18、`ComponentActivity` のリスナー）。`<activity supportsPictureInPicture>` の宣言の拡張（#1328）が先 （第 15 束 #1335 で移した、§25） |
| fullscreen-immersive | `FullscreenHelper.onInsets` が、`MainActivity` の唯一の decorView insets リスナー（safe-area と共用）から呼ばれる | insets を配る口は #1327 で入った（§18、`HostInsets.addListener`）。移せる （第 14 束 #1334 で移した、§24） |
| compose-mail-sms | 未移行の `windows_web_auth_session.rs` が `windows_compose_mail_sms::{open_url, SE_ERR_NOASSOC}` を呼ぶ | `open_url` は #1192 で `fandhe-platform-windows` へ上げた（`windows_compose_mail_sms` は再公開だけを持つ）。web-auth-session と同時に移すか、その再公開を共通層への参照に付け替えて移す （第 8 束 #1193 で移した） |
| print・print-screen | `print_screen_page_effect` が egui 固有の読み書き口（`EguiSenderExt` の `request_screenshot`・`tagged_screenshot`）を使う | `fandhe-runtime` に egui 非依存の口を足す設計が先（口は #1326 で入った。§17） （第 14 束 #1334 で移した、§24） |
| in-app-purchase | 全 OS が未実装（`possible`）で `impl` が無い | 実装後 |

## 10. 第 4 束（#1189）で出た型と後回しの機能

第 4 束（20 機能）のうち、system-accent-color・focus-mode-status・usb-device・pdf-viewer・media-cast の 5 機能を移した。
残りは下の表の理由で止まっている。理由が解消してから移す。

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| `scaffold` が拾わない Android の Helper | Helper の名前が `<Pascal>Helper` でない機能（pdf-viewer の `PdfPageHelper`）は `git mv` されない。手で `android/java/` へ移し、対応表の `impl` も直す |
| `scaffold` が書く `build.rs` の framework | 元の `compile_*` の framework と必ず照合する（scaffold の既定は誤ることがある。usb-device は `Foundation` + `IOKit`、pdf-viewer は `CoreGraphics`、media-cast は iOS と macOS で別） |
| `Internal` が識別子を持つ機能（pdf-viewer） | `scaffold` が `error.rs` を `Internal(&'static str)` で出し、呼び出しの引数も残す。表示文言には出さない |
| `Internal` の文字列を捨てる機能（media-cast の Windows） | 画面もログも固定文言に畳むなら単位バリアントのまま、段の識別子の引数は `_` 始まりにして残す |
| 同じ機能の Web 実装が参照する記号 | `fandhe-web-dom` が `fandhe_device::<stem>` を使っていたら、機能 crate への依存（wasm32 でも通る）に付け替える（usb-device・media-cast・system-accent-color）。コンパイルしないと気づけないため、移行のたびに `cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown --all-features` も通す |
| `fandhe-device` に残す共有の純関数・型 | 他機能が使う `device_info::clean_text`・`media_playback::demo_wav`・`Image` は `fandhe-device` に残し、機能 crate が依存する（§7） |
| 終了時の片付け（media-cast の `shutdown`） | §7 の規則。`fandhe-gallery` の終了フックが `fandhe_cap_media_cast::shutdown()` を呼ぶ |
| Android 全体の型検査 | NDK が手元にあれば `ANDROID_NDK_HOME` と `CC_aarch64_linux_android`（NDK の clang）を設定して `cargo clippy -p <crate> --target aarch64-linux-android --all-features` で通る（`--all-targets` は既存のテストが通らない） |

### 後回しにした機能

| 機能 | 理由 | 解消の見込み |
|------|------|--------------|
| background-download | 未移行の iOS AppDelegate（`ios/fandhe_ios_url_scheme.m`）が `fandhe_apple_bgdl_handle_events` を呼ぶ | iOS の AppDelegate イベントを配る口の設計が先、または url-scheme・background-upload と同時に移す。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| app-shortcuts | macOS の `.m` が egui-proxy の `fandhe_rust_url_scheme_received` を呼ぶ。Windows は `windows_url_scheme` と `windows_notification::lpwstr_variant` を使う。iOS は `fandhe_ios_scene.m` に埋まっている | url-scheme と同時に移す。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| file-association | `windows_url_scheme` の内部（`win::`・`map_registry_error`）を使う。iOS・macOS は url_scheme の `.m` が受け口 | url-scheme と同時に移す。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| spotlight-index | driver が `url_scheme::platform_url_scheme()` を使い、apple の `.m` が `fandhe_rust_url_scheme_received` を呼ぶ | url-scheme と同時に移す。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| barcode-scan | `photo_pick::implementation`・`ios::present_photo_picker`・`image_recognition::precheck` を使う。photo-picker 側も barcode_scan の参照で止まっていて循環している | photo-picker・image-recognition と同じ PR で移す（第 17 束 #1355 で移した、§27） |
| lan-discovery | apple の `.m` が `fandhe_apple_network_status_read` を、Windows が `windows_network_status` を使う。network-status も `map_view.rs` が OS 実装を使うため移せない | network-status・map-view と同時に移す （第 12 束 #1332 で移した、§22） |
| wifi-info | 未移行の wifi-connect の Windows 実装（`windows_wifi_connect.rs`）が `windows_wifi_info::radio_off` を使う | wifi-connect と同時に移す（第 9 束 #1329 で移した） |
| local-peer-connect | `NEARBY_WIFI_DEVICES` の `usesPermissionFlags="neverForLocation"` を宣言の `Permission`（name・max-sdk のみ）で表せず、`cargo-fandhe` の `tests/gen.rs` が通らない | 宣言に権限フラグを足してから （第 15 束 #1335 で移した、§25） |
| web-auth-session | Android は `MainActivity.onNewIntent` が `WebAuthSessionHelper.onNewIntent` を先に呼び、url-scheme の受信箱へ流さない分岐を持つ（provider に onNewIntent の口が無い）。Windows は `windows_compose_mail_sms::{open_url, SE_ERR_NOASSOC}` を使う | Activity の Intent を配る口の設計が先。`open_url` は #1192 で `fandhe-platform-windows` へ上げた。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| payment-request | Google Pay の `<application>` 直下の `meta-data`（`com.google.android.gms.wallet.api.enabled`）を宣言で表せない（`meta-data` はコンポーネント単位だけ） | 宣言に application の meta-data を足してから （第 15 束 #1335 で移した、§25） |
| music-library | Android が許可ランチャーと `onDestroy` を持つ（provider と JNI エクスポートが要る）。Windows の `windows_photo_library::known_folder` を `fandhe-platform-windows` へ上げる共通層の変更も要る | 共通層の先行変更とあわせて別の周で （第 12 束 #1332 で移した、§22） |
| translation | Android がランチャーと `onDestroy`・`reset_pending_tracking` を持ち、Apple は Swift の薄層（`links` と `import_link_args`）が要る | 別の周で |
| flashlight | Android の Helper が `onStart` / `onStop` / `onDestroy` に参加する。`FeatureLifecycleProvider` の Started / Stopped の口は #1192 で足した | 口が `main` に入った後に移せる（app-lifecycle と同じ形）（第 9 束 #1329 で移した） |
| safe-area-insets | insets の static と JNI エクスポートは #1327 で `fandhe-platform-android` へ上がった（§18） | 移せる（`fandhe_platform_android::window_insets_px()` を読む） |
| compass-heading | 第 3 束 #1301 の `FeatureLifecycleProvider.onHostResumed` / `onHostPaused` に依存する。`WaitTracker`・`NO_READING_TIMEOUT_MS` を ar と未移行の `environment_sensors` が使うため、`fandhe-device::compass` へ最小限を残す設計も要る | #1301 のマージ後 （第 11 束 #1331 で移した、§20） |

## 11. 第 5 束（#1190）で出た型と後回しの機能

第 5 束（20 機能）のうち、in-app-review・uwb-ranging・user-idle・serial-port・app-attest・
per-app-language・screen-brightness・spell-check・geocoding-search の 9 機能を移した。
残りは下の表の理由で止まっている。理由が解消してから移す。

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| `scaffold` が書く `build.rs` の framework | 元の `compile_*` の framework と必ず照合する（scaffold の既定は誤る。in-app-review は `StoreKit`（iOS は `UIKit` も）、user-idle は `CoreGraphics`、serial-port は `IOKit`、geocoding-search は `CoreLocation` + `MapKit`、per-app-language は `Foundation` のみ）。宣言の `frameworks` は基盤（`BASE_FRAMEWORKS`）を除いたものを書けば足りる |
| `scaffold` が拾わない Android の Helper | Helper の名前が `<Pascal>Helper` でない機能（geocoding-search の `GeocodingHelper`）は `git mv` されない。手で `android/java/` へ移し、対応表の `impl` も直す |
| Activity のインスタンスを持つ Helper（screen-brightness・spell-check・geocoding-search） | Helper を private コンストラクタ + static の入口（`set(Activity, …)` など）にし、Activity ごとの helper は `HELPERS`（`Collections.synchronizedMap(new WeakHashMap<>())`）に持つ。`FeatureLifecycleProvider` の派生（`<Name>Lifecycle`）が `onHostCreated` で `attach`、`onHostDestroyed` で `detach` する。Helper が無い（生成前・破棄後）要求は FAILED で確定し、結果が来ないまま待たせない。provider は宣言の `components` と `AndroidManifest.xml` に同じ名前・authorities で書く。Helper が Activity を持たない設計（geocoding-search）は、static の入口が `getApplicationContext()` を取り出して渡す |
| Helper の native コールバック（spell-check・geocoding-search） | Helper クラスの `native` と Rust の JNI エクスポート名（`Java_com_fandhe_platform_<Helper>_native…`）は移動で変わらない。Rust 側の呼び出しだけ `with_activity_class` + `call_static_method` に変え、JNI の署名は Java と Rust の 2 か所で照合する |
| Android の `unsafe` が `with_activity_class` へ移って残らない機能（app-attest・screen-brightness・per-app-language） | `lib.rs` の `cfg_attr` から Android を外す（app-attest は iOS の FFI〔`src/ios.rs`〕だけ `deny(unsafe_code)` で、ほかの OS は `forbid(unsafe_code)`）。JNI エクスポート（`#[unsafe(no_mangle)]`）を持つ spell-check・geocoding-search は `deny` のまま |
| `Internal` / `Disabled` が識別子を持つ機能（spell-check・app-attest・geocoding-search） | `scaffold` が `error.rs` を `&'static str` つきで出す。テストが `Internal(_)` や識別子で照合するため、全 OS の呼び出しを元のソースと突き合わせる。`Disabled`（`scaffold` が写さない）は手で足す |
| `<application>` の属性（per-app-language の `android:localeConfig`） | 宣言の `components` は子要素だけを表し、`<application>` の属性は表せない。アプリが対応する言語の一覧でもあるため、`AndroidManifest.xml` と `res/xml/locale_config.xml` に残す |
| iOS の Info.plist のキー（uwb-ranging） | `usage-descriptions` にキーを、`NSBonjourServices` は `info-plist` の配列で宣言する。説明文は gallery の `[package.metadata.fandhe-app.ios.usage-descriptions]` に置く。複数機能が共有するキー（`NSLocalNetworkUsageDescription`）は、最初に移した機能が宣言する |
| `fandhe-device` に残す純関数の公開（spell-check の `translation::valid_lang_tag`） | `pub(crate)` だった関数は `pub` にして機能 crate が依存する（§7）。複製して手で合わせない |
| 終了時の片付け（serial-port の `shutdown`） | §7 の規則。`fandhe-gallery` の終了フックが `fandhe_cap_serial_port::shutdown()` を呼ぶ |
| Windows の `windows` クレートの feature | 移した実装が使う feature を機能 crate の target 依存へ書く（serial-port の `CreateFileW` は `Win32_Security` も要る）。`fandhe-egui-proxy` 側の feature は他機能が使うため消さない。`cargo clippy -p <crate> --target x86_64-pc-windows-gnu --all-targets` で拾える |
| Web 実装が参照する記号 | `fandhe-web-dom` の serial-port が `fandhe_device::serial_port` を使っていたため、機能 crate への依存に付け替えた（user-idle は参照が無く不要）。`cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown` で拾える |
| Android 全体の型検査 | `ANDROID_NDK_HOME` を設定して `cargo ndk -t arm64-v8a clippy -p <crate> --all-features -- -D warnings` が通る。Android 限定の unused import（app-attest の `JObject`）はホストでは拾えない |

### 後回しにした機能

| 機能 | 理由 | 解消の見込み |
|------|------|--------------|
| in-app-browser | Android の Helper が `onResume` / `onPause` / `onDestroy` に参加する。`FeatureLifecycleProvider` に Resumed / Paused の口が無い（#1301 で足す） | #1301 のマージ後（第 9 束 #1329 で移した） |
| environment-sensors | Android が `onResume` / `onPause` / `onDestroy` に参加する（同上）。egui-proxy の `android.rs` にある feature 無効時の no-op スタブも消す必要がある | #1301 のマージ後 （第 11 束 #1331 で移した、§20） |
| capture-protection | Android の Helper が `onStart` / `onStop` に参加する。`FeatureLifecycleProvider` の Started / Stopped の口は #1192 で足した | 口が `main` に入った後に移せる（第 9 束 #1329 で移した） |
| activity-recognition | Android が `onStart` / `onStop` に参加し、`ActivityRecognitionReceiver` も持つ（口は #1192 で足した） | 口が `main` に入った後に移せる（第 9 束 #1329 で移した） |
| bluetooth-classic | Android が `onResume` / `onPause` と許可ランチャーを持つ。共有ファイル `device/android.rs` の `read_ble_string` を使う | `read_ble_string` を共通層へ上げてから（bluetooth-le と同時が自然） （第 11 束 #1331 で移した、§20） |
| window-management | driver と OS 実装が `egui::Context`・`ViewportCommand` を直接使う（§1 の egui 固有の口） | `fandhe-runtime` にウィンドウ操作の egui 非依存の口を設計してから（口は #1326 で入った。§17） |
| screen-orientation | driver が `EguiSenderExt::viewport_size` を使う | 同上（口は #1326 で入った。§17） |
| launch-at-login | Windows 実装が未移行の `windows_compose_mail_sms::open_url` を使う（`open_url` は #1192 で `fandhe-platform-windows` へ上げた） | 再公開を共通層への参照に付け替えて移せる （第 8 束 #1193 で障害が解消。次の周で移せる）（第 9 束 #1329 で移した） |
| autofill-otp | iOS の受け口 `fandhe_ios_text_input_set_one_time_code_hint` が、描画層の IME 橋渡し（`fandhe-egui-proxy/ios/fandhe_ios_text_input.m`）の入力欄 static に埋まっていて切り離せない | 入力欄のヒントを渡す口を描画層に設計してから（口は #1326 で入った。§17） |
| game-center | 全 OS が `possible` で実装も `impl` も無く、移すものが無い | 実装時に最初から crate で作る |
| app-intents | macOS の実装が url-scheme の受け口（`device/url_scheme.rs`・`FandheWidgetHost`）そのもので、独自のモジュールが無い | url-scheme と同時に扱う。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |

## 12. ゲームパッド（#1303）で出た型

Android のゲームパッド入力は利用者の `MainActivity` の `dispatchKeyEvent` / `dispatchGenericMotionEvent` の上書きで受けていた。
`FeatureLifecycleProvider` では受けられないため、扱いを決めたうえで移した。

| 型 | 扱い |
|----|------|
| Activity の入力の観測 | provider（`GamepadLifecycle`）が `onHostCreated` で共通層 `HostInput`（#1327 で `ObservingCallback` をここへ引き上げた）へ観測者を登録する。`HostInput` が `Window.Callback` を包み、通知してから元の戻り値をそのまま返す（消費しない）。`Window.Callback` の全メソッドを明示的に委譲し、API 24 以降の default メソッドも飛ばさない。`getDecorView()` は呼ばない。`gen` で `MainActivity` へ挿入する案と手順書で案内する案は採らない（`consumer-app-structure.md` §4） |
| 守らない範囲 | 起動後に `getWindow().setCallback()` で callback を差し替えると入力が届かなくなる。接続状態の監視（`InputManager`）は影響を受けない。`crate` doc と対応表の `note` に書く |
| `MainActivity` 由来の JNI エクスポート名 | `Java_com_fandhe_platform_MainActivity_native…` を `Java_com_fandhe_platform_GamepadHelper_native…` に付け替え、Java の native 宣言（`GamepadHelper`）と署名を 2 か所で照合する。Rust から Java は呼ばないため `with_activity_class` は要らない |
| feature 無効時の no-op スタブ | 旧 JNI 名のスタブを egui-proxy から消し、`fandhe-gallery` に新しい名前で置く（share-receive と同じ。provider は feature を知らず native を呼ぶため、実体が無いと `UnsatisfiedLinkError` になる） |
| 画面ゲート | `ACTIVE_SCREEN_USES_GAMEPAD` を機能 crate の static へ移し、`set_screen_active(bool)` で公開する。`fandhe-gallery` の `android_main` が呼ぶ |
| Web | 実装本体は `fandhe-web-dom` に残し、契約と `GamepadError`（識別子つき）だけ機能 crate から使う。永続的な非対応と非標準配置の区別は識別子で保つ |

## 13. 描画層の口 `HostView`（#1302）で出た型

dynamic-type・share-sheet・drag-drop の 3 機能を移した。3 機能とも driver が egui 固有の読み書き口を使っていたため、
先に `fandhe-runtime` へ描画層の口を足した。

### 口の設計

| 項目 | 内容 |
|------|------|
| 型 | `fandhe_runtime::HostView`。メソッドはすべて既定の実装を持つ（`focused` / `file_drag` / `pointer_primary_down` / `set_zoom_factor` / `applied_zoom_factor`） |
| 既定値 | 描画層が観測できない場合は「観測していない」側へ倒す（`focused` は `true`、`file_drag` は空、`set_zoom_factor` は何もしない）。既定値だけで成功の表示や権限の行使を起こさない |
| 届け方 | `RepaintWaker::host_view`（既定実装つき）を `CompletionSender::host_view` で effect へ渡す。`EffectFn` の型も、既存の `NoopWaker` も変えない |
| `Renderer` との関係 | `Renderer` には載せない。`Renderer::render` は UI スレッドで画面を描く契約で、effect からは見えないため。`RepaintWaker` と同じく、レンダラ実装が提供する別の契約として扱う |
| 呼んでよい時点 | `EffectFn` と同じ、描画ループのフレーム末尾（UI スレッド）だけ |
| egui 実装 | `fandhe-render-egui` の `EguiWaker`。適用済みの拡大率は `egui::Context` 単位に持つ（プロセス全体の static にしない） |

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| driver のテスト | `egui_sender` の代わりに、`HostView` を実装した起床口（`Mutex<Option<f32>>` で拡大率を記録する等）で `CompletionSender::new` する。描画コンテキスト単位の分離（PR #920）は `fandhe-render-egui` のテストで固定する |
| 契約を `fandhe-device` に残す機能（drag-drop） | `file-association` が `fandhe_device::drag_drop` を使うため、契約は動かさず機能 crate が `fandhe-device` に依存する（§7）。`scaffold` は契約も `git mv` するので使わず、手で移す |
| 複数 stem の機能（drag-drop） | `drag_drop`・`drop_session`・`ios_drag_drop` を手で移す。集約器 `drop_session` は Android の JNI 受け口と iOS が共有する |
| Android の画面の表示状態と再生成時の破棄（drag-drop） | `fandhe-gallery` の `android_main` が `fandhe-egui-proxy` の `android::requested_app_name` で画面名を決める。機能 crate が `set_screen_active` / `reset_sessions` を `pub` で公開し、`fandhe-gallery` が呼ぶ（§7）。JNI の `nativeDragDropIsActive` は機能 crate の Helper 側へ移した |
| DecorView への取り付け（drag-drop） | `onHostCreated` で `getDecorView()` を呼ぶと、後続の `requestWindowFeature` が使えなくなるおそれがある。`onHostResumed` で取り付ける（同じリスナーの再設定は無害） |
| Activity を跨いで生きる受信器（share-sheet） | Application Context へ登録する static の受信器と要求 id は、`MainActivity` のときと同じく static に置く。ランチャーだけ Activity ごとの Helper に持つ |
| 複製していた検証規則（drag-drop） | SAF の表示名の検証 `sanitize_picked_name` はファイル選択と drag-drop が使うため、`fandhe-device::file_picker` へ上げて共有する |
| `scaffold` が書く `build.rs` | 元の framework と照合する（dynamic-type は iOS だけ `UIKit`、share-sheet は `ui_framework()` だけ、drag-drop は iOS だけ `UIKit` + `UniformTypeIdentifiers`） |
| 旧受け口の取りこぼし | `device/android.rs` のような共有ファイルに残った JNI 受け口は、`cargo ndk clippy -p fandhe-egui-proxy` で拾える（ホストの検査では拾えない） |

## 14. 第 7 束（#1192）で出た型と後回しの機能

第 7 束（20 機能）のうち、app-progress-attention・human-presence・system-sound・managed-app-config・display-refresh-hdr・
removable-storage・memory-pressure・audio-session・external-app-launch・open-system-settings・color-picker・digital-credentials・
wallpaper-set・file-preview・app-lifecycle の 15 機能と、WinRT 完了の積み込みを共通層へ上げた後の video-capture を移した。
device-identifier は第 1 束で移行済みで、本束では確かめただけ（`crates/fandhe-cap-device-identifier`、対応表の `impl` も新しいパス）。
残りの 3 機能は下の表の理由で止まっている。

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| 共通層への引き上げ（`open_url`） | 複数の未移行機能が使う Windows の `ShellExecuteW`（`open_url`・`SE_ERR_NOASSOC`）を `fandhe-platform-windows` へ上げた。渡すのは各機能が組み立てた固定 scheme の URL だけで、任意の scheme・引数を受ける口ではない。`windows_compose_mail_sms` は再公開だけを持ち、未移行の web-auth-session・launch-at-login の参照は変えない。`SE_ERR_NOASSOC` はホストのテストでも写像を検証するため、Windows 以外では同じ値（公式の表）を置く |
| `FeatureLifecycleProvider` の `onHostStarted` / `onHostStopped` | app-lifecycle が使う。どちらも `Activity.onStart()` / `onStop()` の中、つまり `super.onStart()` / `super.onStop()` の中で呼ばれる。従来の `MainActivity.onStart` は `super` の後で、`onStop` は `super` の前に helper を呼んでいた。`super` に対する前後だけが違い、`isChangingConfigurations()` の判定は同じコールバックの内側で行うので変わらない。到着順の扱い（契約表 1）は購読の id 照合と、通知時の実際の状態の読み直しで保つ |
| WinRT 完了の積み込み（video-capture） | `IAsyncOperation` / `IAsyncAction` の完了を命令へ包んでワーカーのキューへ積む `spawn` / `spawn_action` を、camera-preview-stream の Windows 実装から `fandhe_platform_windows::winrt_async` へ上げた（先行コミット）。待たずに `SetCompleted` から積む形（契約表 11）は変えない。camera-preview-stream の参照も共通層へ付け替えた |
| 機能専用の FileProvider（file-preview・video-capture） | 共有の `${applicationId}.compose`（メール添付・動画の撮影と共用）から外し、`FilePreviewFileProvider`（`FileProvider` の空の派生）と `res/xml/file_preview_file_paths.xml`（`cache/file_preview/` だけ）を機能 crate が持つ。宣言の `components`（`exported = false`・`grantUriPermissions = "true"`・`meta-data`）と `AndroidManifest.xml` に同じ内容を書く。公開するパスが狭まる（最小公開）。新しい権限は足さない。共有 provider の公開パスの一覧からは `file_preview` を消す。video-capture も同じ形（`VideoCaptureFileProvider`・`cache/video_capture/`・authority `${applicationId}.fandhe.video-capture.files`）で、共有 compose provider の公開パスから `video_capture` を消した（メール添付だけが残る） |
| Context を取る static の入口（managed-app-config・wallpaper-set） | `read(Context)` / `set(Context, …)` を、第 1 引数が `Activity` の static にして先頭で `getApplicationContext()` を取る（§9 の「1 つの Helper が Context を取る同期呼び出し」と同じ）。`MainActivity` の 1 行ラッパーは消す |
| 起動を依頼する Helper（external-app-launch・open-system-settings） | Activity ごとの helper を `HELPERS` に持ち、static の入口 `launch(Activity, …)` / `open(Activity, …)` が `boolean` を返す。表に無ければ `false` を返し、Rust が失敗として確定する。起動直前に RESUMED・`isFinishing` を見直す（契約表 2）処理は変えない |
| `onDestroy` を持つ Helper（system-sound・removable-storage・memory-pressure・audio-session） | §8 の型（private コンストラクタ・`HELPERS`・`<Name>Lifecycle`）。インスタンスメソッドは `private` にして、static の入口が表から引いて委譲する。helper が無い要求は失敗で確定する（stop は購読が無いので `0`）。provider は宣言の `components` と `AndroidManifest.xml` に同じ name・authorities（`${applicationId}.fandhe.<id>`）で書く |
| 見本画像の扱い（wallpaper-set） | 未移行の photo-save の `pub(crate)` の `sample_png()` は機能 crate から見えないため、driver に同じ生成を持ち（`image` の `png` だけ）、`// ponytail:` で「photo-save を移すときに共有を見直す」と書く。`PngImage`・`FsStorage` は他機能も使うため `fandhe-device` に残して参照する（§7） |
| Web の参照の付け替え（display-refresh-hdr・memory-pressure・external-app-launch・color-picker・digital-credentials・app-lifecycle） | 本体は `fandhe-web-dom` に残し、`fandhe_device::<stem>` の参照を機能 crate への依存に付け替える。契約の関数が機能固有のエラー型を返すようになるため、Web 側のエラー型の写像も付け替える（color-picker・digital-credentials）。`cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown --all-features` で拾える |
| 受け口を持つ driver（removable-storage・memory-pressure・app-lifecycle） | `.m` が呼ぶ `#[unsafe(no_mangle)] extern "C"` の受け口は driver に残る。`scaffold` は driver の `unsafe` を OS 実装のファイルへ写せず止まるため、受け口の属性を一時的に外して実行し、後で戻す。`lib.rs` の cfg（`any(target_os, test)`）は元の `device.rs` の宣言から写す（共有ファイルを先に直すと読めなくなる） |
| 公開入口のない機能（digital-credentials） | ネイティブ OS は全て `Unsupported` で OS 実装が無い。`platform_digital_credentials()` が同期で `Unsupported` を返し、effect はそれを呼ぶ |
| 終了時の片付け（memory-pressure・audio-session） | §7 の規則。`fandhe-gallery` の終了フック（と `ProxyApp` の破棄）が `shutdown()` を呼ぶ |
| `reset_pending_tracking` | audio-session・external-app-launch・open-system-settings・wallpaper-set・file-preview は機能 crate が `pub` で公開し、`fandhe-gallery` の `android_main` が呼ぶ。`fandhe-egui-proxy` の `android.rs` からは消す |
| `windows` の feature | 移した実装が使う feature を機能 crate の target 依存へ書く（file-preview は `std`、memory-pressure は `Win32_Security`、external-app-launch は `Win32_System_Registry` も要る）。`cargo clippy -p <crate> --target x86_64-pc-windows-gnu --all-targets` で拾える |

### 後回しにした機能

| 機能 | 理由 | 解消の見込み |
|------|------|--------------|
| age-range | 全 OS が `possible` で実装も `impl` も無く、移すものが無い（game-center と同じ扱い） | 実装するときに最初から crate で作る |
| background-upload | 未移行の iOS AppDelegate（`ios/fandhe_ios_url_scheme.m` の `handleEventsForBackgroundURLSession`）が転送先として `fandhe_apple_background_upload.m` に結びついている（background-download と同じ止まり方） | AppDelegate のイベントを配る口を設計した後、または url-scheme・background-download と同時に移す。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| motion-raw-sensors | (1) Windows 実装が未移行の `windows_environment_sensors::ensure_minimize_watcher` を使い、ウォッチャー側も `windows_motion_raw_sensors::note_minimized` / `note_restored` を呼び返していて、双方向に結びついている。(2) iOS の `ios/fandhe_ios_motion_raw_sensors.m` が、未移行の tilt-motion の `ios/fandhe_ios_motion.m` が定義する共有の `CMMotionManager`（`fandhe_ios_shared_motion_manager` など）を extern で使う | (1) environment-sensors と同じ PR で移す。または最小化の通知を配る口を `fandhe-platform-windows` に置いてから。(2) tilt-motion・environment-sensors と同じ PR で移す。manager を `fandhe-platform-apple` へ上げると CoreMotion が全アプリにリンクされ、未選択機能の混入検査（#1178）の趣旨に反するため上げない （第 11 束 #1331 で移した、§20） |
## 14. 第 6 束（#1191）で出た型と後回しの機能

第 6 束（20 機能）のうち、sound-classification・companion-device・smart-home・eye-dropper・global-hotkey・
wifi-connect・volume-control・sleep-lock-events の 8 機能を移した。残りは下の表の理由で止まっている。
理由が解消してから移す。

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| 他機能と共有する純関数の引き上げ（wifi-connect） | Windows の電源判定 `radio_off` と定数は wifi-info の Windows 実装も使う。複製せず `fandhe-device::wifi_info` へ `pub` で上げ、テストも一緒に移した（先行コミット）。wifi-info の移行を妨げない |
| 契約を `fandhe-device` に残す機能（eye-dropper） | color-picker（未移行）と Web 実装（`fandhe-web-dom`）が `PickedColor` などを使うため、契約は動かさない。`scaffold` は契約も `git mv` するので使わず、driver・macOS 実装・`.m` だけ手で移す（§13 の drag-drop と同じ）。macOS の `NSColorSampler` は非同期で trait を通らないため、`platform_eye_dropper()` は常に `UnsupportedEyeDropper` を返し、doc に書いた。#1359 で画面の状態型に依存しない非同期の入口（`begin_eye_dropper` / `poll_eye_dropper` / `discard_eye_dropper`）を足し、Web 実装を `fandhe-web-dom` から機能 crate へ移した |
| driver が持つ `extern "C"` の受け口（sleep-lock-events） | `scaffold` は driver に `unsafe` があると止まる。受け口を OS 実装（macOS）のファイルへ移し、driver は `pub(crate)` の `fire` を呼ぶだけにしてから移す |
| 状態を持たない Helper は Context を取る static に（volume-control） | 状態もライフサイクルも持たない同期呼び出しは provider を作らず、`read(Context)` / `adjust(Context, int)` にして `MainActivity` の 1 行ラッパーを消す（§9）。Android の `unsafe` が `with_activity_class` へ移って残らないため、`lib.rs` の Android を `forbid` へ戻した |
| 購読・保留要求を持つ Helper（sleep-lock-events・wifi-connect） | `HELPERS`（`WeakHashMap`）と `<Name>Lifecycle` の組にする。Helper が無いとき、`start` は失敗コード、`connect` は `nativeOn…Result` へ FAILED を返して確定する。状態を読むだけの `read` は Helper を要さないので `Context` を取る static にする |
| 結果ランチャーを持つ Helper（companion-device） | ランチャーは `onHostCreated`（STARTED より前）で登録する。`pick` は `boolean` を返し、Helper が無ければ false を返して Rust が `Internal` で確定する（結果の native を呼ばない）。`reset_pending_tracking` は機能 crate が `pub` で公開し、`fandhe-gallery` の `android_main` が呼ぶ |
| 共有ファイルの JNI 補助（companion-device） | 機器名の読み取り `read_ble_string` は `fandhe_platform_android::read_bounded_string` に置き換える（§9） |
| Windows の `windows` クレートの feature | 移した実装が使う feature を機能 crate の target 依存へ書く。ホストの検査では拾えないため、`cargo clippy -p <crate> --all-targets --target x86_64-pc-windows-gnu` で確かめる（global-hotkey は `Win32_System_Threading`、sleep-lock-events は `Win32_Graphics_Gdi`、wifi-connect は `Win32_NetworkManagement_Ndis` が要った） |
| `Disabled` が識別子を持つ機能（wifi-connect） | `error.rs` に `Disabled(&'static str)` を手で足した。`Io` は driver のテストでしか使っていなかったため、`Internal("other")` のテストに置き換えた |
| iOS・macOS の usage description | 説明文は `fandhe-gallery` の `[package.metadata.fandhe-app.*.usage-descriptions]` に置く。iOS は `cargo-fandhe` の `tests/gen.rs` が現在の `Info.plist` と一致を確かめるため、既存の文言と同じにする（マイクは「マイク録音」「音声認識」「動画の撮影」） |
| Manifest の既存の権限行 | 機能 crate の `permissions`・`features` に宣言を足しても、`AndroidManifest.xml` の既存の `uses-permission` は消さない（他機能と共有する行があるため。app-badge の `POST_NOTIFICATIONS` と同じ） |
| SAFETY コメントの指し先 | 移した関数（`android_sleep_lock_events.rs::call_activity`）を根拠にしていた他モジュールのコメントは、元の根拠 `fandhe_platform_android::with_activity` を指す形へ直した |

### 後回しにした機能

| 機能 | 理由 | 解消の見込み |
|------|------|--------------|
| wallet-pass・cloud-kv-sync・cloud-db-sync | 全 OS が `possible` で実装も `impl` も無く、移すものが無い | 実装時に最初から crate で作る |
| quick-settings-tile | macOS 実装が未移行の `macos_device_info::implementation()` で OS の版を読む。device-info は §9 で「quick-settings-tile の後」とされており、互いに待っている | device-info と同じ PR で 2 機能を移す（または OS の版の読み取りを `fandhe-platform-apple` へ上げる） （第 11 束 #1331 で移した、§20） |
| alarm | Windows 実装が未移行の `windows_notification::{ensure_app_aumid, setting_result_for, APP_AUMID}` を使う | notification と同時に移すか、AUMID の登録を `fandhe-platform-windows` へ上げてから （第 11 束 #1331 で移した、§20） |
| foldable-posture | Android の Helper が `onStart` / `onStop` に参加する。`FeatureLifecycleProvider` に Started / Stopped の口が無い | flashlight・capture-protection と同じ共通層の変更の後（第 9 束 #1329 で移した） |
| ble-peripheral | Android の Helper が `onStop` に参加する（同上）。`reset_pending_tracking` と `device::shutdown` もある | Started / Stopped の口の後 （第 11 束 #1331 で移した、§20） |
| health-data | `HealthPermissionsRationaleActivity` を指す `<activity-alias>` を、宣言の `ComponentKind`（activity / service / receiver / provider）で表せない | 宣言に activity-alias を足してから （第 15 束 #1335 で移した、§25） |
| car-display | `<application>` 直下の `meta-data` 2 件を宣言で表せない（payment-request と同じ） | 宣言に application の meta-data を足してから （第 15 束 #1335 で移した、§25） |
| deep-link | Android の振り分けが `MainActivity.deliverUrlIntent`（url-scheme の受け口）に埋まっている。`url_scheme::UrlInbox` も使う | url-scheme と同時に移す（Intent を配る口の設計が先）。口は #1325 で入った（§16）（第 13 束 #1333 で移した、§23） |
| camera-preview-stream | 未移行の video-capture の Windows 実装が `windows_camera_preview_stream::{spawn, spawn_action}` を使う | 第 7 束（#1192）で `spawn` が共通層（`fandhe_platform_windows::winrt_async`）へ上がり、障害が解消した。次の周で移せる（第 9 束 #1329 で移した） |
| open-in-shell | 未移行の recent-documents が driver の `open_in_shell::prepare_sample_file_in` と、Windows の `windows_open_in_shell::to_win32_path` を使う | recent-documents と同じ PR で移す （第 8 束 #1193 で recent-documents と同時に移した） |

wifi-info（§10 の後回し）は、wifi-connect の移行で `radio_off` が `fandhe-device::wifi_info` へ上がったため、
参照の障害が解消した。次の周で移せる。

## 15. 第 8 束（#1193）で出た型と後回しの機能

第 8 束（19 機能）のうち、radio-control・image-generation・file-provider・video-transcode・nfc・scanner-devices・
open-in-shell・recent-documents・compose-mail-sms（compose-mail-attachment を含む）・clipboard の 10 crate（11 機能）を移した。
ar-camera-view は iOS の実装が `fandhe-cap-ar` にあるため新しい crate を作らず、対応表の `impl` を `fandhe-cap-ar` のパスへ直した。
残りは下の表の理由で移していない。

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| 2 つの id を 1 つの crate にまとめる（compose-mail-sms・compose-mail-attachment） | 2 つの id が同じモジュール（`compose_mail_sms` と、macOS・Windows の `compose_attachment_file`）を共有するため、crate は 1 つにして宣言の `id` は compose-mail-sms にする。`scaffold` は片方の stem しか移さないので、もう一方（`compose_attachment_file.rs`・`ComposeHelper.java`）は `git mv` で手で移す。2 つの対応表の `impl` は同じ crate のパスを指す。`scaffold` が機械的に `super::` で書く OS 実装から driver への参照は、`crate::driver::` へ手で直す |
| 再公開が無くなる（compose-mail-sms の `open_url`） | `windows_compose_mail_sms` が持っていた `open_url`・`SE_ERR_NOASSOC` の再公開は、web-auth-session・launch-at-login の参照を `fandhe_platform_windows` へ付け替える先行コミットで先に消した（Windows 以外のテストが `SE_ERR_NOASSOC` を要るときは、同じ値を cfg で置く）。§9 の compose-mail-sms の障害はこれで解消した |
| 機能専用の FileProvider（compose-mail-sms） | file-preview と同じ形で `ComposeMailFileProvider`（`FileProvider` の空の派生）と `res/xml/compose_mail_file_paths.xml`（`cache/compose/` だけ）を機能 crate に持つ。lifecycle provider の authority（`${applicationId}.fandhe.compose-mail-sms`）と区別するため、FileProvider は `.files` を付ける。共有の `${applicationId}.compose` の provider と `compose_file_paths.xml` は、動画の撮影も機能専用へ移ったため撤去した |
| 契約を他の crate が使う機能の同時移行（open-in-shell・recent-documents） | recent-documents が open-in-shell の `ShellPath`・`prepare_sample_file_in`・Windows の `to_win32_path` を使い、契約の `fandhe-device` 側も互いに参照していたため、1 コミットで移した。recent-documents の crate が open-in-shell の crate に依存する。`prepare_sample_file_in`・`to_win32_path` は `pub` にして crate ルートから出す（検査は変えない）。`to_win32_path` は OS に触れない純関数のため、`windows` モジュールは全 OS で載せる。エラーは `From<OpenInShellError> for RecentDocumentsError` で識別子ごと 1:1 に写す。§14 の open-in-shell の障害はこれで解消した |
| Windows の他機能が使う記号 | external-app-launch の Windows 実装のコメントが指していた `windows_open_in_shell.rs` の `ComGuard` は、新しいパス（`fandhe-cap-open-in-shell`）へ直した |
| 他機能と共有する画像の復号の複製（scanner-devices） | 表示用の復号（`MAX_SIDE`・`MAX_ALLOC`・`DISPLAY_SIDE`・`image::Limits`）は未移行の photo-picker の `decode_for_display` が持っていた。scanner-devices は document-scan の前例に合わせて driver に同じ処理を持ち、`// ponytail:` で「photo-picker を移すときに共有の置き場を決める」と書いた。契約側の `PickedPhoto`・`validate_photo`・`MAX_PHOTO_BYTES` は `fandhe-device` に残して参照する（§7） |
| Swift の薄層（image-generation） | `build.rs` を `fandhe-cap-on-device-llm` と同じ形（`compile_swift` + `export_link_args()`）で書き、`Cargo.toml` に `links` を置く。最終成果物（gallery）の `build.rs` が `import_link_args("fandhe_cap_image_generation")` を足す。`scaffold` は Swift の `build.rs` を作らない |
| Android の static の入口と JNI の呼び先の変更（radio-control・nfc・scanner-devices・compose-mail-sms・video-transcode・file-provider） | §8・§9 の型（`HELPERS` + `<Name>Lifecycle`・Context を取る static）に合わせた。helper が無いとき、保留中の要求を持つ機能（radio-control の `set`・nfc の `start`・scanner-devices の `start`・compose の `compose`）は結果を失敗で確定する。nfc は `onHostPaused`（`Activity.onPause()` の `super.onPause()` の中で届く）で reader mode を解除する。`MainActivity` では `super` の後に呼んでいたため前後だけが違い、起動時の RESUMED の見直しと要求 id の照合で順序の入れ替わりは吸収される |
| DocumentsProvider（file-provider） | `FileProviderDocumentsProvider` を機能 crate の `android/java` へ移し、宣言の `components`（`exported = true`・`permission = MANAGE_DOCUMENTS`・`DOCUMENTS_PROVIDER` の intent-filter）を `AndroidManifest.xml` と完全に一致させる。変更の通知は `MainActivity` を経由せず、static の `notifyChanged(Context)` を `with_activity_class` で呼ぶ。`unsafe` が残らないため全 OS で `forbid(unsafe_code)` にした |
| 共有ファイルに埋まった古い型（clipboard） | `device/ios.rs` の `IosClipboard`・`device/android.rs` の `AndroidClipboard`・`MainActivity` の `clipboardRequest` / `nativeOnClipboardResult` を機能 crate へ切り出した。Android は `ClipboardHelper` の static の `request(Context, long, int, String)` にし、JNI のエクスポート名を `Java_com_fandhe_platform_MainActivity_nativeOnClipboardResult` から `Java_com_fandhe_platform_ClipboardHelper_nativeOnClipboardResult` へ変えた（Java の native 宣言・Rust の受け口・呼び出しの署名の 3 か所を照合）。待ちは `Mailbox` から `RequestSlot` へ置き換え、`egui-proxy` の `Mailbox` から使われなくなった `begin`・`next_id` を消した（TTS は `begin_at*` を使う）。`arboard` は `fandhe-device` から機能 crate のデスクトップ向け依存へ移した。他機能の SAFETY コメントが指していた `AndroidClipboard::request` は `fandhe-cap-camera-capture` の `AndroidCamera::capture` へ直した |
| Web の参照の付け替え（video-transcode・nfc・compose-mail-sms） | 本体は `fandhe-web-dom` に残し、`fandhe_device::<stem>` の参照を機能 crate への依存に付け替えた。機能 crate のエラー型（`VideoTranscodeError`・`ComposeMailSmsError`）で写像するため、Web 側のエラー型の参照も付け替える。`cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown --all-features` で拾える |
| `uses-feature` の宣言と突き合わせテスト（nfc） | `android.hardware.nfc` を nfc の宣言へ書いたため、`cargo-fandhe` の `tests/gen.rs` が「nfc の feature は宣言に無い」と仮定していた比較を、宣言側と現行 Manifest の完全一致へ直した |
| `reset_pending_tracking` | nfc・scanner-devices・video-transcode・compose-mail-sms・clipboard・radio-control は機能 crate が `pub` で公開し、`fandhe-gallery` の `android_main` が呼ぶ。nfc と scanner-devices は driver 側と Android の橋渡し側の 2 つの追跡を 1 つの入口から捨てる。`fandhe-egui-proxy` の `android.rs` からは消した |
| `windows` の feature | 移した実装が使う feature を機能 crate の target 依存へ書く（video-transcode は `Media_Core` ほか、scanner-devices は `Devices_Scanners`・`Devices_Enumeration`、open-in-shell は `Win32_System_Registry` も要る）。`cargo clippy -p <crate> --all-targets --target x86_64-pc-windows-gnu` で拾える |

### 移さなかった機能

| 機能 | 理由 | 解消の見込み |
|------|------|--------------|
| ar-camera-view | iOS の実装は `fandhe-cap-ar`（同じ `ARSession`）にあり、Web は `fandhe-web-dom/src/ar.rs` が `fandhe-cap-ar` の契約を使う。新しい crate は作らない | 対応表 iOS 欄の `impl` を `fandhe-cap-ar` のパスへ書いた（コードは変えていない） |
| print-screen | driver が `EguiSenderExt` の `request_screenshot` / `tagged_screenshot`（egui 固有の口）を使い、`HostView` には画面の読み戻しの口が無い（§1・§9 の print と同じ止まり方） | print と一緒に、`HostView` へ画面の読み戻しの口を設計してから移す（口は #1326 で入った。§17） |
| dark-mode・gpu-backend・keyboard-mouse・soft-keyboard-ime・tv-focus・ui-core-nodes | 端末機能ではない（group が「既存機能の棚卸し」）。§1 の表のとおり crate を作らない | 作らない |
| music-recognition・watch-connectivity | 全 OS が `possible` / `n-a` / `no` で実装も `impl` も無く、移すものが無い（game-center・age-range と同じ扱い） | 実装するときに最初から crate で作る |

compose-mail-sms（§9）・launch-at-login（§11）・open-in-shell（§14）は、この束で移した、または障害が解消した。
launch-at-login は `windows_compose_mail_sms::open_url` の参照が `fandhe_platform_windows` へ付け替わったため、次の周で移せる。

## 16. URL・Intent・背景転送の完了を配る口（#1325）

アプリ単位の出来事（URL で開かれた・Intent が届いた・背景転送が終わった）の受け口を共通層へ足した。
機能の移設は後続の束で行う。この PR では url-scheme・deep-link の動きを変えていない。

### 口の設計

| 項目 | 内容 |
|------|------|
| iOS の URL・ファイル・ショートカット | 既存の通知 `FandheSceneOpenURLNotification`（object = `NSURL`）を契約にした。名前と署名の正本は `fandhe-platform-apple` の `include/fandhe_ios_app_events.h`。受け手の `.m` は文字列リテラルを複製せずヘッダを `#import` する。ショートカットは type を URL として同じ通知へ流す |
| iOS の user activity | 通知 `FandheSceneContinueUserActivityNotification`（object = `NSUserActivity`） |
| iOS の旧経路 | scene 形態でない場合の `application:openURL:options:` は、共通層の application delegate（`ios/fandhe_ios_app_delegate.m`）が同じ URL 通知へ合流させる。差し込みは `fandhe_ios_app_delegate_install()`（冪等・`UIApplicationMain` より前・`delegate == nil` のときだけ） |
| iOS の背景転送 | `fandhe_ios_register_background_session(identifier, receiver)`。共通層が identifier の完全一致で受け手へ渡し、登録が無ければ completion を即呼ぶ。受け手が completion を 1 回だけ呼ぶ。登録順に依存せず、「取った・取らない」の戻り値も持たない |
| Android | `FeatureLifecycleProvider.deliverIntents(activity, savedInstanceState, sink)`。`onHostCreated` から呼ぶ。起動時（再生成・履歴起動では配らない）と起動中の `onNewIntent` を `sink` へ配る。リスナーは Activity に付くため再生成で重複しない |
| 採らなかった案 | iOS の Rust 登録 API（受け手が `NSURL`・block を ObjC で扱うため）、Android の `onHostIntent` hook（全 provider が Activity ごとにリスナーを積む）、「消費」の口と優先順位（provider の生成順は不定。拾う条件を互いに素にすれば足りる） |
| 守る範囲 | 1 プロセス内の順序、completion を 1 回だけ返すこと、未登録の identifier を成功に見せないこと。URL・Intent・identifier はログへ出さない |
| 守らない範囲 | 受け手での検査（共通層は検査せずそのまま渡す。他アプリが送れる入力のため、scheme・host・長さの検査は受け手と Rust 側で行う）、`application:continueUserActivity:`・`performActionForShortcutItem:`（scene 形態で UIKit が呼ばない）、既存 delegate がある場合の差し込み |

### 移すときの使い方

| 対象 | 扱い |
|------|------|
| iOS の URL・ファイル・ショートカット・activity | 機能の `.m` が `fandhe_ios_app_events.h` の通知名で購読し、`register()` を最終成果物の `main` が `UIApplicationMain` より前に呼ぶ。旧経路の URL も要る機能は `fandhe_ios_app_delegate_install()` も呼ぶ |
| iOS の背景転送 | `fandhe_ios_register_background_session(<機能ごとに別の固定 identifier>, …)`。background-upload・background-download は `fandhe_apple_bgul_register_events`・`fandhe_apple_bgdl_register_events` を Rust の `register()` から呼ぶ形で済ませた |
| Android の url-scheme | `UrlSchemeLifecycle.onHostCreated` から `deliverIntents(…, UrlSchemeHelper::deliver)`。`deliver` は `ACTION_VIEW` のうち https と `fandhe://web-auth` を除いて渡す |
| Android の deep-link | 同じ形で `ACTION_VIEW` かつ https だけ |
| Android の web-auth-session | 起動中のコールバックだけ要るため `activity.addOnNewIntentListener` を直接使う。3 機能が移ったら `MainActivity` の `deliverUrlIntent`・`onNewIntent`（`setIntent` を含む）を消す |
| spotlight-index・app-shortcuts | url-scheme の受信箱へ渡す箇所は、口ではなく機能 crate 同士の依存で扱う（`consumer-app-structure.md` §8） |
| share-receive | 実例。`ShareReceiveLifecycle` が `deliverIntents` を使う（旧実装は同じ規則を手書きしていた） |

## 17. 画面の読み戻し・ウィンドウ操作・入力欄のヒントの口（#1326）

print・print-screen・window-management・screen-orientation・autofill-otp の 5 機能が使う egui 固有の口を、
`HostView`（§13）へ足した。機能の crate への移設は後続の束で行う。

### 口の設計

| 項目 | 内容 |
|------|------|
| 画面の読み戻し | `request_screenshot(tag)`・`tagged_screenshot(tag) -> Option<Screenshot>`。`Screenshot` は RGBA8・行優先の所有値（`width`・`height`・`rgba`）。`Debug` は寸法だけ出す |
| ウィンドウ | `window_state() -> WindowState`（外側・内側の矩形、全画面、最小化、拡大率、画素密度。読めない項目は `None`）・`request_window(WindowCommand)`（位置・内側の大きさ・最前面）・`viewport_size() -> Option<(f32, f32)>` |
| 入力欄のヒント | `set_text_input_hint(TextInputHint) -> Result<(), TextInputHintError>`。`TextInputHint` は `Default` / `OneTimeCode`、エラーは `Unsupported` / `Failed` の固定の種別だけ |
| 既定値 | 読み戻しは届かず（期限で失敗）、`window_state` は全項目 `None`（全画面が読めず依頼を出さずに失敗）、ヒントは `Unsupported`。いずれも嘘の成功にならない |
| 呼んでよい時点 | §13 と同じ（フレーム末尾の UI スレッド） |
| egui 実装 | `fandhe-render-egui` の `EguiWaker`。読み戻しは `ViewportCommand::Screenshot`、ウィンドウは `ViewportCommand` と `ViewportInfo` |
| ヒントの橋渡し | `fandhe-render-egui` は `forbid(unsafe_code)` で OS の入力欄を触れないため、`app::set_text_input_hint_hook` で橋渡しを持つ層が登録する（プロセスで 1 つ。2 回目以降は無視）。入口 crate `fandhe` の `src/entry/ios_text_input.rs`（#1200 で `fandhe-egui-proxy` から移した） |
| 採らなかった案 | `RgbaPixels` の流用（辺の上限 2048 で、Retina の読み戻しが通らなくなる）、`HostView: Send + Sync`（他の実装の fake を壊す）、`fandhe-render-egui` から C ABI を直接呼ぶ（`unsafe` の禁止に反する） |
| 範囲外 | `egui_context`（fullscreen-immersive・safe-area-insets）と `canvas_*`（pen-stylus）は口を足さない（第 14 束 #1334 で足した。§24） |

### 移すときの使い方

| 型 | 扱い |
|----|------|
| 画面の読み戻し | 世代をタグにして `request_screenshot` し、届いたフレームの `tagged_screenshot` でだけ受け取る。期限は driver が単調時計で持つ。寸法・長さの検査は `PrintImage::new` |
| ウィンドウ操作 | 値（有限・正）を検査してから `request_window` する。成功は依頼の戻りではなく `window_state` の読み戻しで判定する。最小化中の位置・大きさは読めない扱いにする |
| `Send + Sync` を要求する trait（`WindowManager`・`AutofillOtp`） | `&dyn HostView` ではなく `&CompletionSender<S>` を持ち、使うたびに `host_view()` を呼ぶ |
| driver のテスト | `HostView` を実装した fake の起床口で `CompletionSender::new` する |
| 入力欄のヒント | 機能 crate に C ABI を持ち込まず、`set_text_input_hint` だけを呼ぶ。エラーは `Unsupported` → `DeviceError::Unsupported`、`Failed` → `DeviceError::Internal` へ写す |

## 18. insets・タッチ入力・PiP の口（#1327）

`MainActivity` の唯一のリスナー・メソッド上書きに結びついていた 4 機能（fullscreen-immersive・safe-area-insets・pen-stylus・
picture-in-picture）を、`FeatureLifecycleProvider` だけで移せるようにする口を `fandhe-platform-android` に足した。
この周では口と旧構造の付け替えまで行い、4 機能の crate 移設は後続の束で行う。宣言（`[package.metadata.fandhe]`）は変えない。
共通層に足したのは manifest 要素を持たない Java クラスと Rust の関数だけで、`verify-scope` の禁止集合（権限・コンポーネント・Gradle 依存）に影響しない。
機能側の受け口（provider）は各機能 crate の `components` にあり、選ばなければ登録自体が起きない。

### 口の設計

| 対象 | 口 | 要点 |
|------|----|------|
| insets | `HostInsets.addListener(ComponentActivity, Consumer<WindowInsetsCompat>)` | decorView の `OnApplyWindowInsetsListener` は View につき 1 つのため、共通層が 1 つだけ付ける。`systemBars | displayCutout` の px を Rust の static へ送ってから登録済みの配り先へ `WindowInsetsCompat` を配り、insets は消費しない。static・JNI 入口（`Java_com_fandhe_platform_HostInsets_nativeOnWindowInsetsChanged`）・`window_insets_px()` は `fandhe-egui-proxy` から `fandhe-platform-android` へ移した |
| タッチ・キー・汎用モーション | `HostInput.addTouchObserver` / `addKeyObserver` / `addGenericMotionObserver` | `Window.Callback` を 1 段だけ包み、観測者へ通知してから元の戻り値をそのまま返す。**消費の口は作らない**。観測リストは包みのインスタンスが持ち、Window と一緒に消える |
| PiP の切り替わり | 新しい口は作らない。`ComponentActivity.addOnPictureInPictureModeChangedListener`（androidx.activity 1.8.0）を provider が直接使う | §4 の「Activity 内の他の経路は `ComponentActivity` のリスナーで足りる」と同じ判断 |

### 守る範囲と守らない範囲

- 守る: 登録の重複排除（同じインスタンスは 1 回だけ）、`ON_DESTROY` での insets の配り先の解除（Activity を static に残さない）、`HostInsets` の UI スレッド以外・破棄済み Activity からの登録の拒否、入力の非消費
- 守らない: 破棄中の Window から届く insets の報告の抑止（受け手が自分の破棄フラグで捨てる）、Activity の再生成直後に前の値が 1 回残ること、起動後に `getWindow().setCallback()` で差し替えられた場合に入力が届かなくなること
- 観測した入力はログへ出さず保存しない（キー入力には物理キーボードの打鍵が含まれる）
- 機能を 1 つも登録しない利用者アプリでも `HostInsets` を取り付けるよう、共通層の `HostInsetsLifecycle`（`fandhe-platform-android` の宣言の provider）が何もしない配り先を登録する（#1200）

### 採らなかった案

- insets・入力・PiP の hook を `FeatureLifecycleProvider` に足す案: 呼ぶ機能が 1 つでも全機能の provider が口を持つ。登録型なら使う機能だけが登録する
- `gamepad` の `ObservingCallback` を残して pen-stylus 用に複製する案: `Window.Callback` の全委譲 130 行を 2 つ持つことになる

### 移すときの使い方

| 機能 | 使い方 |
|------|--------|
| fullscreen-immersive | provider の `onHostStarted` で `HostInsets.addListener(activity, <helper が持つ同一インスタンス>)`、`onHostDestroyed` で helper の破棄処理。`getDecorView()` を呼ぶため `onHostCreated` では呼ばない（§13） |
| safe-area-insets | Rust は `fandhe_platform_android::window_insets_px()` を読む。取り付けは最初の `addListener` で起きるため、値だけ要る機能も provider から登録する |
| pen-stylus | `onHostCreated` で `HostInput.addTouchObserver(activity, <helper が持つ同一インスタンス>)`、`onHostPaused`・`onHostDestroyed` で接触なしへ戻す |
| picture-in-picture | `onHostCreated` で `activity.addOnPictureInPictureModeChangedListener(info -> helper.onPictureInPictureModeChanged(info.isInPictureInPictureMode()))`。`<activity supportsPictureInPicture>` の宣言は #1328 |

観測者・配り先は `static final` などの同一インスタンスで渡す（メソッド参照を毎回書くと別インスタンスになり、再登録の重複排除が効かない）。

launch-at-login は `windows_compose_mail_sms::open_url` の参照が `fandhe_platform_windows` へ付け替わったため、第 9 束（#1329、§19）で移した。

## 19. 第 9 束（#1329）で出た型

第 9 束（flashlight・capture-protection・activity-recognition・foldable-posture・in-app-browser・wifi-info・
launch-at-login・camera-preview-stream）で、後回しにしていた障害が解消した 8 機能を移した。はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| Started / Stopped / Resumed / Paused に参加する Android の Helper | Helper を private コンストラクタ + `HELPERS`（`WeakHashMap`）+ static の入口（第 1 引数は `Activity`）にし、`<Name>Lifecycle`（`FeatureLifecycleProvider` 派生）が `onHostCreated` で `attach`、`onHostStarted` などで Helper の static を呼び、`onHostDestroyed` で `detach` する。`super.onXxx()` の中で届くため、従来の `MainActivity` との前後の違いを Lifecycle クラスのコメントに書く。Helper が無い（生成前・破棄後）要求は、成功にも待ちにもせず失敗・「読めない」で確定する |
| `onCreate` の直後に状態を掛け直す Helper（capture-protection） | `attach` の中で Helper を作った直後に掛け直す（`onHostCreated` は `Activity.onCreate` の中で届き、最初のフレームより前）。要求値は static のまま持ち越す |
| 保留要求・許可ランチャーを持つ Helper（wifi-info・activity-recognition・camera-preview-stream） | ランチャーの登録は `attach`（STARTED より前）で、キーは明示する（従来の文字列のまま）。JNI は `with_activity_class` + `call_static_method` にして、Rust 側の `unsafe` を無くす（JNI のエクスポート名は変わらない） |
| 機能 crate が GMS を使う Helper（activity-recognition） | GMS の判定を Helper の private メソッドに持つ（`DocumentScanHelper` と同じ）。最後の利用者が移った `GmsAvailability` は廃止済み。`ActivityRecognitionReceiver` は `scaffold` が動かさないため `git mv` し、宣言の `components` に `kind = "receiver"`（`exported = false`・intent-filter なし）で書く |
| driver の `unsafe`（flashlight の `IsIconic`） | `scaffold` が止まる前に、Windows 実装のファイルへ安全な `pub(crate)` 関数（`main_window_minimized`）として移し、driver はそれを呼ぶ |
| 契約の一部だけを 2 機能が使う（wifi-info の `radio_off`、camera-preview-stream の縮小） | OS に触れない部品だけを `fandhe-device` の同名モジュールに最小限残し（wifi-info は `RADIO_ON`・`RADIO_STATE_OFF`・`radio_off`、camera-preview-stream は `preview_size`・`ScaledFrame`・`PackedLayout`・`downscale_packed`・`downscale_yuv420`）、機能 crate の `contract.rs` から `pub use` で再公開する。`scaffold` は契約を丸ごと `git mv` するため、実行後に手で分ける。他機能（`fandhe-cap-wifi-connect`・`fandhe-cap-ar`）の参照は変えない |
| 終了・再生成で後片付けが要る機能（in-app-browser・camera-preview-stream） | `reset_pending_tracking`（と `shutdown`）を `pub` にし、`fandhe-gallery` の `android_main` と `shutdown()` が呼ぶ。`fandhe-egui-proxy` の `android.rs`・`device.rs` からは消す |
| iOS と macOS が同じ `.m` を共有する機能（camera-preview-stream） | `scaffold` の出力（`src/ios.rs`・`ios/*.m`）の名前のまま、mod の cfg は元の `any(target_os = "ios", target_os = "macos", test)`。`build.rs` は iOS と macOS で framework の組を分け、crate ルートの `deny(unsafe_code)` に macOS を足す。宣言は `ios` と `macos` の両方に書く |
| `DeviceError` を使わない機能（in-app-browser・activity-recognition・camera-preview-stream） | `scaffold` が出した `error.rs` を消し、`lib.rs` の `mod error` と `pub use` も消す。使うバリアントが `Disabled` などだけ未写像になる機能（wifi-info）は、`error.rs` へ手で足して文言を固定するテストにも足す |
| `scaffold` が出す edition 2024 の let チェーン警告 | `cargo clippy --fix --allow-dirty -p fandhe-cap-<id> --all-targets` が直す（Windows 実装は `--target x86_64-pc-windows-gnu` でも 1 度通す） |

## 20. 第 10 束（#1330）で出た型と未了の機能

第 10 束（tts・file-picker・tsv-parse・biometric-auth・secure-credential・mic-record・speech-recognition・screen-reader・contacts・translation）の
うち、secure-credential・biometric-auth・contacts・translation を移し、screen-reader の根拠の置き場を直した。
tts・file-picker・tsv-parse・mic-record・speech-recognition は、`MainActivity`・`device/android.rs`・`device/ios.rs` に埋まった実装の切り出しが大きいため未了（下の表）。

| 型 | 扱い |
|----|------|
| 宣言で表せない Manifest 要素（`<queries>`） | 宣言の `android.queries`（`actions` だけ。`<package>`・`categories`・`data` は書けない）を足した（tts・speech-recognition が使う。`capability-declaration.md` §2.1）。`verify-scope` の範囲外（統合後の Manifest には他 library 由来の同じ action が正当に現れうる） |
| `MainActivity` に埋まった Android 実装（secure-credential・biometric-auth・contacts） | 機能 crate に `android.rs` と `<Name>Helper.java` を新設する。状態を持たない同期呼び出し（secure-credential）は static の入口だけにし、provider は作らない（Context を渡して先頭で `getApplicationContext()` を取る）。要求 id・ランチャーを持つ機能は `<Name>Lifecycle`（`FeatureLifecycleProvider` 派生）+ `HELPERS`（`WeakHashMap`）で Activity ごとに引き、Helper が無い要求は失敗で確定する。JNI の受け口の名前は `Java_com_fandhe_platform_<Helper>_nativeOn…` に変わる。Java の native 宣言・Rust の受け口・呼び出しの署名の 3 か所を 1 件ずつ照合する |
| `MainActivity.onCreate` にあった static の要求 id の破棄・再生成時の中断 | 機能ごとに設計を分ける。結果が再生成後の新 Activity へ届く機能（biometric-auth の `BiometricPrompt`、contacts の `ActivityResultRegistry`）は、再生成では何も取り消さず要求 id を static の tracker に残して新しい Helper が引き継ぎ、id 照合付き（`RequestTracker.complete` / `take`）で届ける。結果が二度と届かない破棄（biometric-auth は `isChangingConfigurations()` が偽で ViewModel ごと消えるとき、contacts は registry が保存されない終了 `isFinishing()` のとき）は `detach`（`onHostDestroyed`）が中断として `Internal` を 1 度だけ届け、開閉状態（contacts の `contactPickerOpen`）も下ろす。引き継いだ要求が終わるまで後続は断る。ランチャーのキーは従来の文字列（`fandhe:MainActivity:6`）のまま明示する |
| `activityResumed` を見る要求（biometric-auth） | Helper の `resumed` フィールドへ写す（`onHostResumed` で true、`onHostPaused` で false）。`onHostResumed` は `Activity.onResume()` の中（`super` の内側）で届くため、従来の `super` の後の更新との前後だけが違う。提示は UI キュー上で `resumed` を見るので、state-save 後の提示を通さない判定は変わらない |
| 契約が他の未移行機能と共有する検査（secure-credential の `storage::validate_key`） | `fandhe-device` 側を `pub` にして機能 crate が依存する（二重実装しない）。エラーは機能 crate の `error.rs` へ写す |
| 契約の一部を他の機能 crate が使う（translation の `valid_lang_tag`・`MAX_LANG_TAG_BYTES`） | `fandhe-device::translation` に最小限だけ残し、機能 crate の `contract.rs` が `pub use` で再公開する（`fandhe-cap-spell-check` は `fandhe-device` を参照したまま） |
| `DeviceError` の `Cancelled`・`PermissionDenied` を使う機能（contacts） | `scaffold` が写さないので `error.rs` へ手で足し、文言を固定するテストにも足す |
| macOS だけが usage description を持つ機能（contacts） | 宣言の `macos.usage-descriptions` にキーを書き、文言は `fandhe-gallery` の `[package.metadata.fandhe-app.macos.usage-descriptions]` に置く（`crates/fandhe-egui-proxy/macos/Info.plist` と同じ文言） |
| 機能ではない行（screen-reader） | crate を作らない。iOS 欄の根拠（`accesskit` を有効にしない理由）は `fandhe-render-egui/Cargo.toml` の iOS 分岐へ移し、対応表の `impl` をそこへ向けた |
| `<application android:dataExtractionRules>`（secure-credential） | 宣言の `android.backup-exclusions` へ移した（#1356）。ギャラリーの手書き Manifest と XML は #1194 まで残し、一致は `tests/gen.rs` が保証する |

### 未了の機能

tts・file-picker・tsv-parse・mic-record・speech-recognition は、第 16 束（#1354、§26）で移した。

## 21. 第 11 束（#1331）で出た型

第 11 束（tilt-motion・motion-raw-sensors・environment-sensors・compass-heading・bluetooth-le・bluetooth-classic・ble-peripheral・
notification・alarm・device-info・quick-settings-tile・media-playback・now-playing-controls）で、互いの OS 実装を参照していて 1 機能ずつでは
移せなかった 5 組・13 機能を移した。組ごとに結びつきを解いた。はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| 双方向の結びつき（Windows の最小化ウォッチャー） | `fandhe-platform-windows::minimize` に「最小化の切り替わりを配る口」を新設した（`watch_minimize(listener)`）。ウォッチャーはプロセスに 1 本、受け口は登録順に呼び、一覧はロックの外へ写してから呼ぶ。登録した時点で最小化中なら `Minimized` を 1 回届ける。復元では受け口の後に `InvalidateRect` で 1 フレーム起こす。environment-sensors と motion-raw-sensors がそれぞれ自分の受け口を登録する（機能 crate 同士は依存しない） |
| `.m` 同士の記号参照（tilt-motion → motion-raw-sensors、media-playback → now-playing-controls） | 参照される側の `.m` を持つ crate を、参照する側が iOS・macOS の target 依存で使う（他 OS へ宣言は入らない）。参照する側の Rust で依存先の公開関数を `const _: fn() = …` で実際に参照し、リンク対象から外れないようにする。`.m` の extern 宣言のコメントには依存先の crate 名を書く |
| 他機能の OS 機能を使う Windows・macOS の依存（alarm → notification、quick-settings-tile → device-info） | `[target.'cfg(target_os = "windows")'.dependencies]` のように、使う OS だけに機能 crate 同士の依存を置く。依存先の crate が公開する入口（`ensure_app_aumid`・`platform_device_info()`）を使い、失敗は `From<…Error>` で種別ごと 1:1 に写す（表示文言と識別子は変えない）。`cargo fandhe` の到達判定は OS ごとに辺を採るため、他 OS へ依存先の宣言は入らない |
| 2 つの機能 crate を組み合わせる effect（audio_play） | 2 crate は driver で依存させない。最終成果物（`fandhe-gallery` の `screens/registry.rs`）が `media_playback` → `now_playing` の順に呼ぶ関数を置く。media-playback だけを選ぶアプリに通知・MediaSession を持ち込まない |
| 契約の一部だけが他機能の共有部品（compass・device-info・media-playback） | OS に触れない部品だけを `fandhe-device` の同名モジュールに最小限残し（compass は `WaitTracker`・`NO_READING_TIMEOUT_MS`、device-info は `clean_text`、media-playback は `demo_wav`・`demo_pcm`・`wav_bytes`・`SAMPLE_RATE`・`CLIP_SECONDS`）、機能 crate の `contract` から `pub use` で再公開する。残した部品のテストも一緒に残す |
| 共有ファイルに埋まった Android 実装（bluetooth-le・notification・tilt-motion） | `MainActivity` のフィールド・リスナー・ランチャー・ラッパーと `device/android.rs` の JNI を、Helper（private コンストラクタ・`HELPERS`・static の入口）と `src/android.rs` へ切り出す。許可ランチャーの登録キーは従来の文字列のまま。非前景の判定は Lifecycle の `onHostResumed` / `onHostPaused` で持つ `foreground` で行う。JNI のエクスポート名は Helper のクラス名へ変わる |
| `FeatureLifecycleProvider` の Resumed / Paused / Stopped と `super` の前後 | どれも `Activity.onXxx()` の中、つまり `super.onXxx()` の中で届く。従来の `MainActivity` は `super` に対する前後の別の位置で helper を呼んでいたため、前後だけが違う。Lifecycle クラスのコメントに書き、helper の状態が同じ経路（UI スレッド・`lock`）で冪等に決まることを確かめる |
| feature `device` 無効ビルド向けの JNI no-op スタブ | `nativeOnMotionChanged`・`nativeOnForegroundChanged` のスタブを `fandhe-egui-proxy` の `android.rs` から `fandhe-gallery` の `lib.rs` へ移し、シンボル名を Helper のクラス名へ変える（cfg は `device` 無効のときだけ） |
| 画面ゲート（tilt-motion の `ACTIVE_SCREEN_USES_TILT`） | `set_screen_active(bool)` として機能 crate が持ち、`fandhe-gallery` の `android_main` が起動画面の決定直後に設定する |
| Swift の薄層と usage description（alarm・bluetooth 系） | alarm は `links = "fandhe_cap_alarm"` と `export_link_args()`、最終成果物の `build.rs` に `import_link_args("fandhe_cap_alarm")`。`NSAlarmKitUsageDescription`・`NSBluetoothAlwaysUsageDescription` は機能の宣言にキーだけを書き、文言は `fandhe-gallery` の `fandhe-app.<os>.usage-descriptions` に現行の Info.plist と同じ文を置く |
| `ACCESS_FINE_LOCATION`（bluetooth-le・bluetooth-classic） | 現行 Manifest は属性なしの 1 行（ジオフェンス・Wi-Fi 情報が全 API レベルで使う）。`tests/gen.rs` が現行 Manifest との一致を求めるため、location の機能 crate が `main` に入るまでは属性なしで宣言する。実態は API 30 以下だけなので、`max-sdk = 30` への狭めは location の crate が入った後 |
| `DeviceError` の写像（Disabled） | scaffold が拾わない `Disabled(&'static str)` を、使う機能 crate の失敗型へ手で足す（bluetooth-le・bluetooth-classic・notification・alarm）。表示文言は「端末側で機能が無効化されています: …」で固定し、テストにも足す |
| `OsascriptNotifier`（notification） | 契約の trait と検証から OS 実装を分け、`src/macos.rs` へ移す。ホストの `cargo test` で純関数・子プロセスの挙動を検証できるよう、cfg は `any(target_os = "macos", test)` のまま |
| `AlarmHelper` の起動 Intent | `MainActivity.class` を直接参照せず、`getLaunchIntentForPackage` を使う。取れなければ予約を作らず失敗にする |
| 後回しの解消 | §9・§10・§11・§14 の後回し表のうち、device-info・now-playing-controls・compass-heading・environment-sensors・bluetooth-classic・motion-raw-sensors・quick-settings-tile・alarm・ble-peripheral を本束で移した。残りの notification・bluetooth-le・media-playback・tilt-motion は後回し表に載っていなかった機能 |

## 22. 第 12 束（#1332）で出た型と未了の機能

第 12 束（local-storage-kv・location・network-status・geofence・background-task・map-view・lan-discovery・photo-picker・
image-recognition・barcode-scan・photo-library・music-library）のうち、互いの OS 実装を参照していた組を解いて 9 機能を移した。
photo-picker・image-recognition・barcode-scan の 3 機能は第 17 束（#1355）で移した（§27）。はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| 保存先の解決を他機能が使う（local-storage-kv → background-task） | `fandhe-cap-local-storage-kv` が `data_dir()`（Android は `getFilesDir()` 相当、iOS は `Documents/`、デスクトップは `$HOME/.fandhe`）を公開し、`Storage`・`FsStorage`・`DataDir` は `fandhe-device` に残して契約から再公開する。保存先を使う機能 crate は全 OS で依存する。Web は #1490 で機能 crate の `web.rs` へ移し、`platform_local_storage_kv()` が `Box<dyn Storage>` を返す |
| 機能 crate の失敗型が保存層の `DeviceError` を受ける（background-task・photo-library） | 契約の補助関数は `fandhe-device` の `Storage`・`PngImage` を呼ぶため、機能 crate の失敗型へ `From<DeviceError>` を足す。固定識別子を持つ種別は同じ種別へ、それ以外は文言を転送する `Storage(String)` か内部エラーへ畳む。この型は `Copy` にできない（background-task） |
| 測位を共用する（location → geofence） | location が `shared_location_precise`・`restart_location`・`start_apple_location_once`・`to_failure_kind`・`POLL_INTERVAL` を `pub` で公開し、geofence が依存する。geofence の判定器は location の `LocationError` をそのまま受ける。`ACCESS_FINE_LOCATION` は geofence が、`ACCESS_COARSE_LOCATION` は location が宣言する |
| 継続配信型の 1 回取得（location、#1458） | `begin_location`・`poll_location`・`discard_location` を全 OS で出す。`RequestSlot` は使わず、受け口 1 件（要求 id と開始時刻）と `SharedLocation` の「begin 後の最初の `Fix`」の見張りで結果を決める。期限は `LOCATION_TIMEOUT`（30 秒。Windows の測位スクリプトの期限もこの値で置き換える）。Linux・wasm32 と、Windows で測位プロセス（powershell.exe）を起動できないときは `Unsupported` |
| 継続 push 型で権限ランチャーと static の要求状態を持つ Android 実装（location） | `LocationHelper`（`HELPERS` + static 入口 `requestLocationUpdates(Activity, boolean)`）と `LocationLifecycle`（`onHostCreated` / `onHostResumed` / `onHostPaused` / `onHostDestroyed`）。「測位を続けたい」意思・権限ダイアログの結果待ち・失敗通知済みの印は Activity 再生成を跨ぐため static のまま持つ。resumed の写し（`activityResumed`）は Helper のインスタンスが持つ。`MainActivity` の同名フィールドは他機能（マイク録音など）が使うため残す |
| `.m` が他機能の `.m` の記号を呼ぶ（lan-discovery → network-status） | lan-discovery が network-status へ iOS・macOS・Windows の target 依存を張り、`lib.rs` で依存先の公開関数を `const _` で実際に参照して、依存先の rlib と `.m` がリンク対象から外れないようにする |
| 同期 trait の実装を持たないコールバック型の機能の入口（lan-discovery・photo-library） | `platform_<stem>()` は結果が非同期に届く OS では `Unsupported` 固定の同期実装を返し（成功を偽装しない）、画面は effect の経路を使う。doc と `ponytail:` コメントに「同期 trait の実装は要求が出たら足す」と書いた |
| 2 機能が共有していた Windows の Known Folder（photo-library・music-library） | `fandhe-platform-windows::known_folder` として共通層へ上げた（`unsafe` を SAFETY つきで移し、共通層の `unsafe` の件数を更新した） |
| 保存先・識別子が OS 側の設定に固定されている iOS の宣言 | `BGTaskSchedulerPermittedIdentifiers`・`UIBackgroundModes`（`fetch` だけ。PiP 用の `audio` は別機能）は機能の宣言の `info-plist` に書き、識別子は `.m` の定数と一致させる。`NSBonjourServices`（`_http._tcp`）も同様。usage description の文言は `fandhe-gallery` の `fandhe-app.<os>.usage-descriptions` に現行の Info.plist と同じ文を置く |
| WorkManager（background-task） | 宣言の `gradle` に `androidx.work:work-runtime:<WORK_RUNTIME_VERSION>` を書く。アプリの `build.gradle.kts` の直書きは背景アップロードも使うため残す。`MainActivity.awaitOperation` も背景アップロードが使うため残し、`BackgroundTaskHelper` に同じ待ちの複製を置いた（`ponytail:`。背景アップロードを移すときに寄せる） |
| 終了・再生成・起動時の入口（location・geofence・lan-discovery・photo-library・background-task） | `shutdown` 系（`stop_shared_location`・`stop_shared_discovery`）、`reset_*_tracking` 系（`reset_retry_tracking`・`reset_register_tracking`・`reset_pending_tracking`）、Windows の `parse_scheduled_args` / `run_scheduled`、iOS の `register` は機能 crate が `pub` で公開し、`fandhe-gallery` の `android_main`・終了フック・`main` が呼ぶ |
| Web と共有する契約の失敗型（background-task） | `fandhe-web-dom` の `background_task.rs` が契約の型へ付け替わるため、`DeviceError` で返す別機能（背景ダウンロード）への橋渡し `to_device_error` を置いた |

### 未了の機能

| 機能 | 残っている作業 |
|------|----------------|
| photo-picker・image-recognition・barcode-scan | 済み（第 17 束 #1355 で移した、§27）。残っていた作業は、iOS の受け口を photo-picker の crate が持ち要求ごとに受け取りを登録する形へ直す、寸法検査を `fandhe-device::photo_picker` へ上げる、表示用の復号の 3 か所の複製を `fandhe-device` の任意 feature へ 1 つにまとめる、Android の写真選択を `MainActivity` から切り出す、の 4 つ |
| bluetooth-le・bluetooth-classic の `ACCESS_FINE_LOCATION` | location の crate が `main` に入ったので、`max-sdk = 30` へ狭められる（§21 の申し送り。geofence が FINE を宣言するため、現行 Manifest の属性なしの 1 行は geofence の宣言と一致させる必要があり、狭める PR で Manifest と宣言を合わせて直す） |

## 23. 第 13 束（#1333）で出た型

第 13 束（url-scheme・deep-link・app-intents・app-shortcuts・file-association・spotlight-index・background-download・background-upload・
web-auth-session）で、URL・Intent・背景転送の完了を受ける 9 機能を移した（app-intents は独自のモジュールが無く、`impl` を url-scheme の
`driver.rs` と `FandheWidgetHost` へ付け替えただけ。crate は作らない。§15 の ar-camera-view と同じ扱い）。
受け口は #1325（§16）の `deliverIntents`・`fandhe_ios_app_events.h`・`fandhe_ios_register_background_session`・`fandhe_ios_app_delegate_install` を使った。
はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| 受信箱の部品を複数機能が共有する（url-scheme） | OS に触れない部品（`UrlInbox`・`InboxSnapshot`・`ReceivedUrl`・`SCHEME`・`WEB_SCHEME`・`MAX_URL_BYTES`・`validate_url`）だけを `fandhe-device::url_scheme` に残し、`fandhe-cap-url-scheme` の `contract` が `pub use` で再公開する。`UrlScheme` trait と `UnsupportedUrlScheme` は機能 crate へ移した。deep-link・web-auth-session・in-app-browser・Web 実装は `fandhe-device` を直接使い、url-scheme の crate へ依存しない（`fandhe` scheme の宣言が混ざらない） |
| 受信箱を読む・受け口を呼ぶ機能（spotlight-index・app-shortcuts） | url-scheme の crate へ依存する（機能 crate 同士の依存、§8）。spotlight-index は driver が `platform_url_scheme()` を読み、`.m` が `fandhe_rust_url_scheme_received` を呼ぶ。app-shortcuts は macOS の `.m` が同じ関数を呼ぶ（macOS だけの依存）。`.m` が参照する記号は、依存先の公開関数（`register`）を `const _: fn() = …` で実際に参照して、リンクから落ちないようにする。url-scheme の driver からは app-shortcuts を呼ばない |
| 2 つの機能 crate を組み合わせる effect（`url_scheme_show`） | `fandhe-gallery` の `screens/registry.rs` が「url-scheme の effect → app-shortcuts の effect」の順で呼ぶ関数を持つ（§21 の audio_play と同じ） |
| Windows の単一インスタンス転送を共有する 2 機能（url-scheme・file-association） | 調停（名前付き mutex・named pipe・生コマンドライン照合・種別バイトの多重化）は url-scheme が持つ。file-association は Windows だけ url-scheme に依存し、ファイル起動の解釈（目印の引数・検査・受け口・パスの上限）を `fandhe_cap_url_scheme::windows::register_file_route`（`FileRoute`）で 1 度だけ渡す。url-scheme は file-association へ依存しない。`fandhe-gallery` の `main` が `fandhe_cap_file_association::windows::register_route()` を `startup` より前に呼ぶ。経路が無いと（file-association を選ばないアプリ）ファイル起動は解釈されず、pipe の `F` 種別は拒否になる（成功にしない）。レジストリの部品（`open_key`・`set_value`・`utf16_bytes`・`wide`・`KeyGuard`）は公開し、失敗は `RegistryError`（Win32 コード）で返して各機能が自分の失敗型へ写す |
| `Http` / `Io` を持つ失敗型（background-download・background-upload） | `fandhe_device::http::check_url` の失敗（`DeviceError::Http`）と Windows の保存先操作の `std::io::Error` を、失敗型の `Http(String)`・`Io(String)` へ写す（`From` を実装）。表示文言は移行前と同じ書き出しで、テストで固定する。`String` を持つため `Copy` は外した |
| `MainActivity.deliverUrlIntent`・`onNewIntent`（`setIntent` を含む）・起動時の URL 配送 | 3 機能（url-scheme・deep-link・web-auth-session）が移ったため `MainActivity` から消した。各機能の Lifecycle が `deliverIntents`（url-scheme・deep-link）か `addOnNewIntentListener`（web-auth-session）で受ける。`UrlSchemeHelper.deliver` は https（deep-link）と `fandhe://web-auth`（web-auth-session）を除いて受信箱へ渡す。他機能の Java へは依存せず、同じ条件を持つ（機能 crate 同士を Java で結ばない）。`setIntent` を呼ばなくなるが、`MainActivity` に `getIntent()` の利用者は残っていない |
| Helper を static の入口にする機能（app-shortcuts・spotlight-index・background-download） | Context だけを使うため provider は作らない（§20 の secure-credential と同じ）。第 1 引数は `Context`（先頭で `getApplicationContext()`）。app-shortcuts の起動 Intent は `getLaunchIntentForPackage` の component で、取れなければ登録せず失敗にする |
| Helper を `HELPERS` + Lifecycle にする機能（web-auth-session・background-upload） | web-auth-session は `onHostCreated` で `attach`（`addOnNewIntentListener` を足す）、`onHostResumed`・`onHostPaused` で状態を進め、`onHostDestroyed` で `detach` する。要求が Helper に届かない（生成前・破棄後）ときは受理せず失敗で確定する（`requestStart` は `false`）。background-upload は `onHostCreated` で `attach` し、合図が要る状態なら LiveData の登録をし直す。`Activity.onCreate` の `super` の中で届くため、従来の「`super.onCreate` の後」との前後だけが違う（登録は冪等） |
| `awaitOperation` の写し | background-task（`MainActivity.awaitOperation`、#1347 で `BackgroundTaskHelper` へ移る）と background-upload が同じ内容を使う。background-upload の `BackgroundUploadHelper` に private の写しを持たせ、`MainActivity` の定義は background-task 側の PR が消す。WorkManager の共通部品が要る機能が 3 つ目になったとき一本化する |
| iOS・macOS の通知名 | file-association・spotlight-index の `.m` が持っていた文字列リテラル（`@"FandheSceneOpenURLNotification"` など）を、`fandhe_ios_app_events.h` の定数へ付け替えた（#1325 で積んだ残件） |
| 宣言に載せたもの | iOS・macOS の `CFBundleURLTypes`（url-scheme。`CFBundleURLName` はアプリの bundle id に依存するため書かない）、`CFBundleDocumentTypes`・`LSSupportsOpeningDocumentsInPlace`（file-association）、`UIApplicationShortcutItems`（app-shortcuts の iOS）、framework（`CoreSpotlight`・`AuthenticationServices`）、Android の `fandhe` scheme の VIEW の intent-filter（url-scheme・web-auth-session が同じ宣言を持ち、統合規則で 1 つ）、provider（`UrlSchemeLifecycle`・`DeepLinkLifecycle`・`WebAuthSessionLifecycle`・`BackgroundUploadLifecycle`）、`gradle`（`androidx.browser`・`androidx.work`）、`INTERNET` |

### 既知の制約・利用者の責務

- Web manifest の `shortcuts`・`file_handlers` は基礎 manifest（`fandhe-web-dom/web/manifest.webmanifest`）に残る。
  宣言の許可リスト（`WEB_MANIFEST_MEMBERS`）は広げない（#1627 で機能の宣言へ移す。§7）
- deep-link の `autoVerify` 付き https の intent-filter（ホストは確認用ドメインに依存）は flavor の `platforms/android/app/src/deeplink/AndroidManifest.xml` に残る。crate doc に利用者の責務として書いた
- 通信先の制限（iOS の ATS `NSAllowsLocalNetworking`・Android の `network_security_config.xml`）は、background-download・background-upload を選んだアプリが自分の設定に書く（宣言に載せない）
- Web の実装本体（`url_scheme`・`file_association`・`background_download`）は `fandhe-web-dom` に残り、契約だけを機能 crate から使う（§8）

### 対象外

- Windows の単一インスタンスの転送を `fandhe-platform-windows` の口へ一般化すること（使うのは 2 機能だけ。他に使う機能が出たら上げる）
- macOS の Apple Event・Windows の起動引数を受ける共通の口
- Web manifest の `shortcuts`・`file_handlers` を機能の宣言へ移すこと（#1627 へ切り出した。§7）
- 旧構造の撤去（#1194）、iOS・Android の実機確認（人間担当。URL 起動・App Links・背景転送の relaunch・Web 認証のコールバック・ショートカット・Spotlight）

## 24. 第 14 束（#1334）で出た型

第 14 束（print・print-screen・window-management・screen-orientation・autofill-otp・fullscreen-immersive・safe-area-insets・pen-stylus）で、
§17・§18 で口を足して待っていた 8 機能（7 crate）を移した。節番号は並列の第 12 束（§22）・第 13 束（§23）の後に続く。
はじめて出た型と、その扱いは次のとおり。

### `HostView` の追加（先行コミット）

§17 の範囲外としていた 3 種の口を足し、`EguiSenderExt`（`egui_context`・`canvas_*`）を撤去した。既定値は、嘘の成功にならない側（接触なし・読めない）へ倒した。

| 口 | 内容 |
|----|------|
| `WindowCommand::Fullscreen(bool)` | 全画面の切り替えの依頼。成否は `window_state().fullscreen` の読み戻しで判定する（macOS・Windows の fullscreen-immersive） |
| `native_pixels_per_point() -> Option<f32>` | OS 報告の画素密度（拡大率を含まない）。Android の insets（物理 px）を dp へ換算する。既定は `None`（safe-area-insets は「読めない」にする。`window_state().pixels_per_point` は拡大率を含むため流用しない） |
| `canvas_pointer(WidgetId)`・`canvas_pressed(WidgetId)`・`canvas_released(WidgetId)` | キャンバスの接触位置・押下・解放（pen-stylus）。既定は接触なし。`fandhe-render-egui` が `ctx.data` に書いた値を読む（書き込み側の `canvas_*_id` は描画側が使うため残す） |

### 手作業で気づいた型

| 型 | 扱い |
|----|------|
| 2 つの id を 1 つの crate にまとめる（print・print-screen） | `print_screen_page_effect` が `SLOT`・`.m`・`PrintHelper` を print と共用するため、crate は 1 つ（`fandhe-cap-print`）。宣言の `id` は print で、print-screen の対応表の `impl` は同じ crate のパスを指す（compose-mail-sms と同じ扱い、§15） |
| Web 実装の置き場 | 第 2 束以降の多数と同じく、Web 実装の本体は `fandhe-web-dom` に残し、`fandhe-web-dom` が機能 crate に依存して契約の純関数・定数・エラー型を使う（`DeviceError` から各機能のエラー型へ付け替えた）。`fandhe-web-dom/src/<stem>.rs` を `src/web.rs` へ動かす形にはしていない |
| `Send + Sync` を要求する trait で `HostView` を使う（window-management・fullscreen-immersive・autofill-otp） | `&CompletionSender<S>` を持つ実装にし、使うたびに `host_view()` を引く（§17）。dispatch の戻りは `Box<dyn … + '_>` / `Arc<dyn … + '_>`。autofill-otp は OS 実装を持たない（`platform_autofill_otp(sender)` が描画層へ委譲する） |
| iOS の入力欄のヒント（autofill-otp） | 機能 crate に C ABI を持ち込まず、driver が `HostView::set_text_input_hint` だけを呼ぶ（§17）。UIKit 側（入口 crate `fandhe` の `src/entry/ios_text_input.rs`・`ios/fandhe_ios_text_input.m`、#1200）は描画層の IME 橋渡しのため機能 crate へは動かさない。対応表 iOS 欄の `impl` は driver と `HostView` の口を指し、`note` に橋渡しの現在地を書いた |
| insets に値だけ要る機能（safe-area-insets） | Rust は `fandhe_platform_android::window_insets_px()` を読む。取り付けは `HostInsets` の最初の `addListener` で起きるため、`SafeAreaInsetsLifecycle` が `onHostStarted` で何もしない配り先（`static final` の同一インスタンス）を登録する（§18）。従来は `MainActivity` が fullscreen の配り先を常に登録していた |
| insets の配り先を持つ機能（fullscreen-immersive） | `FullscreenLifecycle` が `onHostCreated` で `attach`、`onHostStarted` で `HostInsets.addListener(activity, <helper が持つ同一インスタンス>)`、`onHostDestroyed` で `detach` する。`getDecorView()` を呼ぶため `onHostCreated` では登録しない。`current` の世代判定は従来どおり |
| タッチ入力を観測する機能（pen-stylus） | `PenStylusLifecycle` が `onHostCreated` で `HostInput.addTouchObserver(activity, <helper が持つ同一インスタンス>)`、`onHostPaused`・`onHostDestroyed` で接触なしへ戻す。イベントは消費しない |
| Helper を Lifecycle 化した 4 機能の `super` の前後 | `onHostPaused` / `onHostDestroyed` は `super.onXxx()` の中で届く。従来の `MainActivity` は print・screen-orientation・fullscreen・pen-stylus の `onDestroy` を `super.onDestroy()` の前（pen-stylus の `onPause` は `super.onPause()` の後）に呼んでいたため、`super` に対する前後だけが違う。どれも接触なしへ戻す・破棄済みにするだけの冪等な操作 |
| Helper が無い要求 | static の入口は Helper を `HELPERS` で引き、無ければ結果を待たせず失敗で確定する（print は `nativeOnPrintResult` へ `RESULT_PRESENT_FAILED`、screen-orientation は `RESULT_FAILED` / null、fullscreen は `RESULT_FAILED`） |
| feature `device` 無効ビルド向けの JNI no-op スタブ | `nativeOnFullscreenChanged`・`nativeOnPenSample`・`nativeOnPenClear` のスタブを `fandhe-egui-proxy` の `android.rs` から `fandhe-gallery` の `lib.rs` へ移した（§21 と同じ）。print の `reset_pending_tracking` は gallery の `android_main` が呼ぶ |
| 旧受け口の撤去 | `MainActivity` から 4 機能のフィールド・ラッパー・`fullscreenHelper::onInsets` の登録・`penStylusHelper::onTouch` の登録・`onPause` / `onDestroy` の呼び出しを消した。`fandhe-egui-proxy` の `windows` features のうち pen-stylus・print だけが使っていたもの（`Win32_UI_Input_Pointer`・`Win32_UI_Controls_Dialogs`・`Win32_Storage_Xps`）は機能 crate の宣言へ移した |
| `scaffold` が動かさない Helper | `FullscreenHelper` は stem（`fullscreen_immersive`）と名前が違うため `git mv` されない。手で `android/java/` へ移した |

## 25. 第 15 束（#1335）で出た型

第 15 束（health-data・car-display・payment-request・local-peer-connect・picture-in-picture）で、宣言で表せず後回しにしていた 5 機能を移した。
障害は #1328（PR #1340）で宣言に足した `kind = "activity-alias"`・`application-meta-data`・権限の `flags`・`main-activity-attributes` で解消し、
PiP の切り替わりの口は #1327（§18）で決着していた。はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| `<activity-alias>` と実体の Activity（health-data） | 宣言の `components` に `kind = "activity"`（`exported = false`）を先に、`kind = "activity-alias"`（`target-activity` で実体を指す。`attributes = { permission = ... }`・intent-filter を持つ）を後に書く。`scaffold` は実体の Activity を動かさないため `git mv` で `android/java` へ移す。固定文言のみ表示し Intent の extras を読まない作りと、alias がシステム専用権限を要求する点は変えない |
| `<application>` 直下の `<meta-data>`（car-display・payment-request） | 宣言の `application-meta-data`（`value` か `resource`）。`tests/gen.rs` に、生成側と現行 Manifest の同名の要素が同じ属性になる検査を足した。統合後の Manifest に依存 library 由来の同名が現れる場合の `verify-scope` の誤検知は、実例が出たら対応する |
| 権限の `flags`（local-peer-connect） | `permissions = [{ name = "...NEARBY_WIFI_DEVICES", flags = ["neverForLocation"] }]`。API 32 以下の `ACCESS_FINE_LOCATION` は他機能の宣言を共用し、ここでは足さない（§21 の bluetooth 系と同じ扱い） |
| MainActivity の属性と PiP リスナー（picture-in-picture） | 属性は宣言の `main-activity-attributes = { supportsPictureInPicture = "true" }`。切り替わりは provider の `onHostCreated` で `ComponentActivity.addOnPictureInPictureModeChangedListener` へ登録し、`onHostDestroyed` で外す（同一インスタンスの `Consumer` を Helper が持つ）。小窓から戻す Intent は `MainActivity.class` を参照せず `activity.getClass()` を使う |
| 最後の利用者が移った共通 Java の畳み込み（payment-request の `GmsAvailability`） | 使う機能が 1 つだけになったため、判定を Helper の private static へ移してファイルを消した（`DocumentScanHelper`・`ActivityRecognitionHelper` と同じ形）。GMS を使わない機能を選んだ利用者に Play services の依存を乗せない |
| Helper の入口と Lifecycle（payment-request・health-data・local-peer-connect・picture-in-picture） | §19 の型どおり、private コンストラクタ + `HELPERS`（`WeakHashMap`）+ static の入口（第 1 引数は `Activity`）。Helper が無い（生成前・破棄後）要求は成功にも待ちにもせず失敗で確定する（入口が `false` / 失敗コード / `null` を返す）。ランチャーのキーは従来の文字列のまま。local-peer-connect の Resumed / Paused は `super.onXxx()` の内側で届くため、従来の `MainActivity` との前後だけが違う（`foreground()` と `startPendingResume` の経路は前後で結果が変わらない） |
| 契約を使う Web 実装が機能 crate に依存する（payment-request・picture-in-picture） | §8 の「同じ機能の Web 実装が使う純関数・定数」と同じ。`fandhe-web-dom` が機能 crate に依存し、`DeviceError` は機能 crate の失敗型へ付け替える。Web の本体は `fandhe-web-dom` に残る |
| 失敗型を持たない機能（health-data） | 契約の `HealthDataFailure` が失敗の種類のため、`error.rs` を作らない（in-app-browser 等と同じ） |
| Rust 側の `unsafe` の削減（car-display・picture-in-picture） | 独自の `with_activity` をやめて `fandhe_platform_android::with_activity_class` + `call_static_method` に寄せた。Android で JNI のエクスポートが残らない car-display は全 OS で `forbid(unsafe_code)`、picture-in-picture は Apple だけ `deny` |
| `build.gradle.kts` の `implementation(...)` | car-app・wallet の依存の行と guava の constraints は、旧構造の撤去（#1194）までアプリ側に残す。宣言の `gradle` と版を一致させる（`tests/gen.rs` が確かめる） |

## 26. 第 16 束（#1354）で出た型

第 16 束（tts・file-picker・tsv-parse・mic-record・speech-recognition）で、第 10 束（§20）に積んだ未了の 5 機能（4 crate）を移した。
実装が共有ファイル（`device/android.rs`・`device/ios.rs`・`MainActivity.java`）に埋まった古い型で、`scaffold` だけでは動かせなかった。
はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| 2 つの id を 1 つの crate にまとめる（file-picker・tsv-parse） | tsv-parse の effect は file-picker の選択経路（`PickHooks`・`bridge`）をそのまま使う。crate は `fandhe-cap-file-picker` の 1 つで、宣言の `id` は file-picker。2 つの対応表の `impl` は同じ crate のパスを指す（§15 の compose-mail-sms と同じ扱い）。`scaffold` は契約を丸ごと `git mv` するため使わず、`driver.rs`（tsv-parse の effect は後に `driver.rs` へ統合した、#1368）・`.m` を手で移した |
| 契約の一部を他機能が共有する（file-picker） | `PickedFile`・`MAX_FILE_BYTES`・`read_picked*`・`sanitize_picked_name`・`pick_folder`・Windows の `PickCommand`・`windows_pick_command`・`run_windows_pick`・`BusyGuard` は写真選択・ドラッグ & ドロップ・ファイル関連付け・フォルダ監視も使うため `fandhe-device::file_picker` に残し、機能 crate の `contract` が一部を `pub use` で再公開する（§7）。`FilePicker` trait・`UnsupportedFilePicker`・`RfdFilePicker`（macOS・Windows）は機能 crate へ移した。`PickCommand` 以下は `pub(crate)` から `pub` へ上げた |
| OS の受け取りのうち `unsafe` を含まない部分を共有する（file-picker・写真選択） | iOS の「結果コード + 一時コピーのパス」を `fandhe_device::file_picker::picked_from_path_bytes`、Android の「結果コード + fd の `File` + 表示名」を `picked_from_document` として `fandhe-device` に置き、検証と読み取りを 1 か所にした。ポインタを読む `unsafe`（`slice::from_raw_parts`）と fd を包む `unsafe`（`OwnedFd::from_raw_fd`）は呼び出し側の crate に 1 行ずつ残す（`// SAFETY:` つき）。fd は名前の検証より先に所有権を取り、どの失敗経路でも 1 回だけ close される順序を変えない。写真選択（`fandhe-egui-proxy` の iOS・Android の受け口）も同じ関数に付け替えた。photo-picker の機能 crate 化（#1355）は機能 crate 同士の依存を作らず、この関数を使う（宣言・Java helper・`.m` が photo-picker だけを選ぶアプリへ混ざらない） |
| `DeviceError` を返す共有部品を機能 crate の失敗型へ写す | `FilePickerError` が `From<DeviceError>` を持ち、識別子ごと 1:1 に写す（`Unsupported`・`InvalidInput`・`Internal`。それ以外は `Internal("file_picker")`）。表示文言は移行前と同じ |
| 2 本の mailbox（受理と最終結果）を持つ Android 実装（tts） | `Slot`・`Mailbox`・`AndroidTts` を機能 crate の `android.rs` へ移した（`device/android.rs` で `Mailbox` を使うのは tts だけだった）。JNI の受け口 `nativeOnTtsAccepted`・`nativeOnTtsResult` は JNI 型を持たない `on_tts_accepted`・`on_tts_result` へ本体を分け、ホストのテストから通せるようにした。JNI のエクスポート名は `TtsHelper` のクラス名へ変わる |
| `Activity.onDestroy` の破棄処理を provider の `onHostDestroyed` へ移す（tts） | 破棄フラグ・保留要求の確定（status 2）・発話中の確定（status 7）・`TextToSpeech.shutdown()` を `TtsHelper.detach` が冪等にこの順で行う。従来は `super.onDestroy()` の前にフラグを立て、後で確定と解放をしていた。provider の通知は `super.onDestroy()` の中で届くため前後だけが違い、UI キュー上の要求の Runnable と `onTtsInit` がフラグを見て拒否する経路は変わらない |
| 前面の写しを Lifecycle へ移す（mic-record・speech-recognition） | `MainActivity.activityResumed` を、Helper のインスタンスの `resumed` へ移し、`onHostResumed` で true、`onHostPaused` で false にする。どちらも `super.onResume()` / `super.onPause()` の中で届き、従来は `super` の後で更新していたため前後だけが違う。許可ダイアログの応答との到着順は、応答側が `resumed` を見て保留（`*StartPendingResume`）にし、次の `onHostResumed` で再開する形で変わらず保つ |
| 許可ランチャーのキー | mic は `fandhe:MainActivity:2`、speech は `fandhe:MainActivity:3`、file picker は `fandhe:MainActivity:4`。再生成をまたいで保留中の結果を同じ登録へ配送するため、従来の文字列のまま明示する（写真選択の `:5` は `MainActivity` に残る） |
| `MainActivity.onCreate` が捨てていた static の要求 id | `micRecordRequest.take()`・`speechRequest.take()` は attach へ移していない。attach は要求を保持して構成変更をまたいで引き継ぎ（発行元の引き継ぎ待ちで新しい helper が受ける）、破棄は `fandhe-gallery` の `android_main` が呼ぶ `reset_pending_tracking` → 各 Helper の static `abortPending()` が行う。speech は許可ダイアログの結果待ち（`speechPermissionPending`）が残る間、`abortPending` 後も発行元を残す。file picker は今の契約どおり、再生成の後も static の id で新しい Activity が結果を拾う |
| Helper が無い要求 | 成功にも待ちにもしない。tts は status 2、mic・speech は内部エラー（code 2）、file picker は失敗（code 2）で確定する。停止の入口（`requestStop`）は止めるものが無いので何もしない |
| 宣言に載せたもの | tts の `android.queries`（`TTS_SERVICE`）、speech の `android.queries`（`RecognitionService`）、iOS・macOS の usage description（mic は `NSMicrophoneUsageDescription`、speech は `NSSpeechRecognitionUsageDescription` と `NSMicrophoneUsageDescription`。文言は `fandhe-gallery` の `fandhe-app.<os>.usage-descriptions`）、`RECORD_AUDIO`、provider 4 件、framework、Windows の `windows` feature（`Media_Capture`・`Media_MediaProperties`・`Storage_Streams`・`Media_SpeechRecognition`） |
| 終了時の片付け | `fandhe-egui-proxy::device::shutdown` は tts の停止だけを持っていたため関数ごと撤去し、`fandhe-gallery` の終了フックが `fandhe_cap_tts::shutdown()` を呼ぶ。`reset_pending_tracking`（mic・speech）は `fandhe-gallery` の `android_main` が呼ぶ |
| Web の参照の付け替え（mic-record・speech-recognition） | `fandhe-web-dom` が機能 crate に依存し、契約の純関数・定数・失敗型を使う。Web の本体は `fandhe-web-dom` に残る。tts・file-picker の Web は契約を使っていないため触っていない |
| 失敗型の表示文言 | 移行前の `DeviceError` の識別子（`mic_record`・`speech_recognition`・`file_picker`）のまま固定する。他の移行（`tts`・`biometric-auth` など）は id の表記になるが、画面に出る文言を変えないことを優先した。speech-recognition は `Disabled` を手で足した |
| `cargo-fandhe` の `tests/gen.rs` | macOS の Info.plist は生成物がキー名の昇順で並ぶため、`NSServices` より後ろに `NSSpeechRecognitionUsageDescription` が続く。`NSServices` の値だけを JSON と照合する検査で、そのキーの手前で切るようにした |

### 対象外

- photo-picker・image-recognition・barcode-scan の移行と、画像の復号・寸法検査の共通化（#1355）。この束は受け取りの関数を公開するところまで
- `fandhe-egui-proxy/macos/Info.plist`・`platforms/apple/FandheIosApp/Resources/Info.plist` の撤去と、旧構造の撤去（#1194）
- iOS・Android・Windows の実機確認（人間担当。権限ダイアログ・Activity 再生成・背景遷移での中断・TTS エンジンの検出・`RecognitionService` の検出）

## 27. 第 17 束（#1355）で出た型

第 17 束（photo-picker・image-recognition・barcode-scan）で、第 12 束（§22）に積んだ最後の 3 機能を移した。これで `fandhe-egui-proxy/src/device/` の
機能はなくなり、`device.rs` ごと撤去した。3 機能は互いの OS 実装を参照して循環していたため、1 つの束で解いた。はじめて出た型と、その扱いは次のとおり。

| 型 | 扱い |
|----|------|
| 1 つの OS の受け口を複数の機能が共有する（iOS の PHPicker） | 受け口 `fandhe_rust_photo_picker_outcome` と `.m` は photo-picker の crate が持つ。以前は要求 id の最上位ビット（`1 << 63`・`1 << 62`）のタグで 3 機能へ振り分けていたが、要求ごとに受け取り（`PickDeliver`）を `PendingDelivers`（`pending.rs`）へ登録し、受け口は id で 1 件を取り出して呼ぶ形に直した。公開の入口は `present_ios_photo_picker(deliver) -> bool` の 1 つで、受け口は機能を知らない。Android も同じ表を使う（`present_android_photo_picker`、#1696）。取り出しと消去は同じロックで行い、呼ぶのはロックを外してから（`deliver` の中で別の要求を登録してもデッドロックしない）。知らない id・二重の到着は捨てる。受け取りの後に `request_repaint` を呼ぶ（入力のない egui が次フレームを描かず処理中のまま止まるのを防ぐ） |
| 機能 crate 同士の依存（OS 機能そのものを使う） | image-recognition・barcode-scan とも `cfg(not(any(android, wasm32)))` で `fandhe-cap-photo-picker` に依存する。Android の文字認識は骨格（`Unsupported`）、wasm32 の文字認識は対象外（Web に標準 API が無い）、Android・wasm32 のバーコード読み取りは実装が無いため、写真選択の Java helper・provider や画像復号の依存を混ぜない（cargo-fandhe の到達判定は target ごとに辺をたどる）。wasm32 の `image_recognize_effect` は Android と同じ固定の `Unsupported` で完了させる。Windows・Linux は写真選択の宣言を持たないため依存を張っても宣言は混ざらない |
| OS に触れない検証を共有する（寸法の検査） | 文字認識の `precheck` を `fandhe_device::photo_picker::precheck_dimensions` へ上げ、文字認識とバーコード読み取りが使う（識別子は `photo_picker size` / `photo_picker header`。画面の文言には出さない） |
| 同じ復号処理の複製を 1 か所へ（表示用の復号） | `fandhe-device` に任意の feature `display-decode`（`image` と `fandhe-core` の optional 依存）を足し、`photo_picker::decode_for_display(bytes, format) -> Option<DisplayImage>` に辺・確保の上限（`MAX_PHOTO_SIDE`・`MAX_DECODE_ALLOC`）・表示辺（`DISPLAY_MAX_SIDE`）・縮小・RGBA 化をまとめた。写真選択・書類スキャン・スキャナー機器が使い、それぞれは形式名・サイズ・失敗への写像だけを持つ（複製していた定数と `image::Limits` の処理は消えた）。書類スキャンは `PageFormat` の判定で `image` を直接使うため、その依存は残る。`fandhe-cap-document-scan` はこの共有部品のために `fandhe-device`（feature `display-decode`）へ新たに依存する（`fandhe-device` から機能 crate への依存は張らない） |
| 同期 trait を通らない OS の公開入口 | `platform_photo_picker()` は macOS・Windows でダイアログを開き、iOS・Android・Linux は `Unsupported`（成功を偽装しない）。`platform_image_recognition()` は macOS で Vision、Windows で `OcrEngine`、それ以外は `Unsupported`。`platform_barcode_scan()` は macOS で Vision、それ以外は `Unsupported`。iOS・Android の OS はコールバック型で同期にできないため、begin / poll / discard 型の非同期の入口を足した（下の行） |
| begin / poll / discard 型の公開入口（§8.2） | photo-picker は iOS・Android の `begin_photo_pick` / `poll_photo_pick` / `discard_photo_pick`、image-recognition・barcode-scan は iOS の `begin_image_recognition` 等・`begin_barcode_scan` 等。前例は file-picker・mic-record。画面 effect と同じ `RequestSlot` を `SlotOwner`（`PUBLIC_OWNER` / `SCREEN_OWNER`）で分けて共有し、公開側は `begin_parking`（進行中の要求と自分の未取得の結果は断り、画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移す。受け取られない分は画面の次の開始か `reset` で解放し、残るのは最大 1 件）、画面は `begin_keeping_foreign` と `poll_and_finish_owned`（受け取り待ちへ移された自分の結果もそのまま受け取る）。poll と discard は `PUBLIC_POLL_LOCK` で直列にし、結果は要求ごとに 1 回だけ届く。失われた要求は `Err(Internal("… lost"))` を 1 回だけ返す。discard は Rust 側の記録だけを空にし、OS 側で進行中なら次の begin を OS の観測で busy にする（Android の `PhotoPickerHelper` は `RequestTracker.tryTrack` で code 3、iOS の `.m` は `g_activePicker` の `presentingViewController` / `isBeingPresented` / `isBeingDismissed` で code 3、Rust は `Internal("… busy")` へ写す）。discard 直後に古い画面の結果が新しい要求へ結びつくことはない（id 照合）。photo-picker の公開結果は同期の `PhotoPicker` と同じ検証済みの `PickedPhoto`（キャンセルは `Err(Cancelled)`）で、画面の結果だけ復号確認済みの画素を持つ（`deliver` が持ち主で決める）。image-recognition・barcode-scan の公開結果は写真選択の検査（`validate_photo` → ヘッダー検査）を通った OS の結果で、キャンセルは `Ok(None)` |
| 失敗型 | `PhotoPickerError`・`ImageRecognitionError`・`BarcodeScanError` が `From<DeviceError>` を持ち、識別子を 1:1 で写す。文字認識・バーコード読み取りは `From<PhotoPickerError>` も持つ。表示文言は移行前の識別子（`photo_picker`・`image_recognition`・`barcode_scan`）のまま |
| `MainActivity` に最後まで埋まっていた Android 実装 | `photoPickRequest`・`pickPhoto`・`requestPhotoPick`・`deliverPickedPhoto`・`photoExceedsLimit`・`convertPhotoToJpeg`・`decodeAndEncodeJpeg`・`PHOTO_*` を `PhotoPickerHelper`（private コンストラクタ + `HELPERS` + static 入口 `request(Activity, long)`）と `PhotoPickerLifecycle` へ移した。ランチャーのキーは `fandhe:MainActivity:5` のまま。JNI の受け口は `Java_com_fandhe_platform_PhotoPickerHelper_nativeOnPhotoPickerResult`。Helper が無い要求は失敗（code 2）で確定する。積んだ処理が選択画面を起動する直前に、要求の世代と Activity の状態（終了中・破棄済み・表から外れた）を見直す。`MainActivity` は写真選択の処理を持たない。`detach` は終了中（`isFinishing`）の破棄なら追跡を外して失敗（code 2）で確定し、公開入口の追加で `track` を `tryTrack`（追跡中は code 3 の busy）へ変えた |
| Activity 再生成時の破棄 | 契約は「保留中の要求は復元せず破棄」のまま。`reset_pending_tracking` を機能 crate が `pub` で公開し、`fandhe-gallery` の `android_main` が呼ぶ。`fandhe-egui-proxy` の `android.rs` からは消した |
| 旧構造の撤去 | `fandhe-egui-proxy/src/device.rs` と `src/device/`（`android.rs`・`ios.rs` を含む）を撤去した。`build.rs` から写真選択・文字認識・バーコード読み取りの `compile_*` を消し、使われなくなった `request_repaint`（iOS・Android）と `image_store` の再公開も消した。feature `device`・optional の依存・`windows` の features・`image` の依存は #1194 で撤去する |
| Web | 写真選択の Web（`fandhe-web-dom/src/file_picker.rs`）は動かしていない。バーコード読み取りの Web 本体は `fandhe-web-dom` に残し、`normalize_payloads` の参照先だけ `fandhe-cap-barcode-scan` へ付け替えた（web-dom が機能 crate に依存する）。wasm32 では写真選択の crate に依存しない |

### 対象外

- `fandhe-egui-proxy` の feature `device`・optional の依存・`windows` の features・`image` の依存、`macos/Info.plist` の撤去（#1194）
- iOS の `.m`・Java と Rust に複製されている `MAX_PHOTO_*`・`PHOTO_CONVERT_SIDE` を片側（Rust）から JNI・C ABI の引数で渡す形にすること（挙動を変えない移動を優先した。device-bridge-contracts 5 の既存の指摘対象）
- 写真選択の Web と、バーコード読み取りの Web 本体を `fandhe-web-dom` から機能 crate へ移すこと
- iOS・Android・Windows の実機確認（人間担当。PHPicker の振り分け・Activity 再生成での破棄・HEIC の変換・OCR の言語）

## 28. 旧構造の撤去（#1194）

全機能を機能 crate へ移した後に残っていた旧構造を撤去した。上の各節の「#1194 で撤去する」「#1194 まで残す」はここで済んだ。

| 項目 | 扱い |
|------|------|
| 全機能の一括切り替え（`fandhe-gallery`・`fandhe-egui-proxy` の feature `device`） | 撤去した。カタログは全機能 crate を常に依存に持つ。`device` 無効時の JNI の no-op スタブも消した（機能を選ばないアプリには Java の受け口自体が入らない）。`migrate-capability.mjs sync` は gallery の依存の一覧だけを書き直す |
| `fandhe-egui-proxy` の optional 依存（`fandhe-device`・`serde_json`・`jni`・`windows` とその features・`windows-future`・`windows-core`） | 使う箇所が無くなったので撤去した |
| カタログの Android Manifest・Gradle | 殻（`platforms/android`）は `<application>` の属性だけを持ち、権限・コンポーネント・Java / res の置き場・Gradle 依存は `cargo fandhe gen` の出力（`crates/fandhe-gallery/gen/android/`）を取り込む。手書きの `data_extraction_rules.xml` は gen のバックアップ規則に置き換えた。Gradle を呼ぶスクリプトは先に `scripts/build/gen-gallery.sh` を実行する |
| gen に出ていなかった Android の宣言 | location の `uses-feature`（`android.hardware.location*`、required=false）、mic-record・speech-recognition の `android.hardware.microphone`（required=false）、managed-app-config の `APP_RESTRICTIONS`（制限スキーマと表示名は crate の `android/res`）、file-provider の表示名（`file_provider_root_title`）を機能 crate へ移した |
| カタログの iOS・macOS の Info.plist・entitlements | 手書き（`FandheIosApp/Resources`・`FandheLiveActivity`・`FandheTextWidget`・`fandhe-egui-proxy/macos`）を撤去し、gen の出力を使う。iOS の .app は `scripts/ios/stage-info-plist.sh` が配置し、macOS の素の実行体へは `fandhe-gallery` の `build.rs` が同じ生成をして埋め込む。表示名・対応言語・LAN 内通信の許可はアプリ設定（`fandhe-app.<os>`）に書く |
| 切り離し手順書（`docs/architecture/device-feature-removal.md`） | 一括切り替えが無くなったので撤去した。機能を外すのは依存を外すだけで済む |
| `fandhe-device` の共通エラー型 `DeviceError` | 撤去した。各モジュールが使うバリアントだけの型（`PickError`・`StorageError`・`UrlRejected`・`InvalidUrl`・`PickColorError`・`InvalidPng`）を返し、機能 crate の `From` はそれぞれから写す。表示文言は旧型と同じ書き出しのまま。Web の背景ダウンロードは `fandhe-web-dom` に自前の型を置いた |
| フォルダ選択 `pick_folder`（macOS は rfd の `NSOpenPanel`） | 唯一の利用者 `fandhe-cap-file-watch` の driver へ移し、`fandhe-device` から rfd の依存を外した。Windows の PowerShell ダイアログの組み立てと実行は、ファイル選択・写真選択と共有するため `fandhe-device` に残す（`run_windows_dialog`・`windows_folder_command` を公開） |

### 対象外

- `fandhe-egui-proxy` そのもの（各 OS の入口・ソフトキーボード・TV のフォーカス移動・計測用の入口・iOS の入力欄の橋渡し）の撤去。#1200 で撤去した（§31）
- 機能を 1 つも登録しない利用者アプリで `HostInsets` が取り付けられない制約（§18 の範囲外）。#1200 で扱った（§31）
- 実機確認（人間担当。Android・iOS の生成物で組んだカタログの起動、macOS の許可プロンプト）

## 29. ドライバを `driver` モジュールへ分ける（#1199 の前段）

入口 crate `fandhe` が契約だけを再公開できるよう（consumer-app-structure.md §8.1）、全機能 crate のドライバを crate ルートから外した。

| 項目 | 扱い |
|------|------|
| `lib.rs` | `mod driver;` + `pub use driver::*;` を `pub mod driver;` に改め、crate ルートには状態型に依存しない入口（`platform_<stem>()`・begin / poll / discard・`reset_pending_tracking`・`register`・`shutdown` など）だけを名前で再公開する。OS 限定の入口は定義と同じ `cfg` を付けて再公開する |
| ドライバの見分け方 | `driver.rs` の公開項目のうち、シグネチャが `fandhe_core::screens` の型（または それを含む型の別名）を参照するもの。`CompletionSender<S>` を総称で受けるだけの入口はドライバに含めない |
| 呼び出し側 | `fandhe-gallery` の registry・main と `fandhe-web-dom` は `fandhe_cap_<stem>::driver::…` を呼ぶ。他の機能 crate のドライバ補助を使う機能（geofence → location）も `driver::` 経由で参照する |
| crate 内の参照 | OS 実装（`ios.rs`・`android.rs` 等）は `crate::<名前>` でドライバ内の共有状態・関数を参照しているため、全 crate で `#[allow(unused_imports)] pub(crate) use driver::*;` を置き、crate 内にだけ取り込む（公開範囲は変えない） |
| 雛形 | `migrate-capability.mjs scaffold` の `lib.rs` も同じ形（`pub mod driver;` + `pub use driver::platform_<stem>;`）にした |

## 30. 入口 crate `fandhe` に足す（#1199）

機能 crate を足したら、入口 crate `fandhe` からも選べるようにする。

| 項目 | 扱い |
|------|------|
| `crates/fandhe/Cargo.toml` | `[features]` に `<id> = ["dep:fandhe-cap-<id>"]`、`[dependencies]` に `fandhe-cap-<id> = { workspace = true, optional = true }` を id の順で足す |
| ルートの `Cargo.toml` | `[workspace.dependencies]` に `fandhe-cap-<id> = { path = "crates/fandhe-cap-<id>", version = "<全 crate 共通の版>" }` を名前の順で足す。公開する crate の通常依存には版が要るため（#1216） |
| `crates/fandhe/src/lib.rs` | `#[cfg(feature = "<id>")] pub mod <stem> { pub use fandhe_cap_<stem>::*; mod driver {} }` を足す。glob で crate ルートを出し、同名の非公開モジュールで機能 crate の `driver` を覆い隠す（入口からドライバへ届かない。consumer-app-structure.md §8.1）。`mod driver {}` には `#[allow(dead_code, hidden_glob_reexports)]` を付ける |
| 足し忘れ | `crates/fandhe/tests/features.rs` が、`crates/fandhe-cap-*` のすべてに feature・依存・再公開があるかを `cargo test` で検査する |

## 31. 各 OS の入口を `#[fandhe::main]` で生成する（#1200）

`fandhe-egui-proxy` に残っていた各 OS の入口を入口 crate `fandhe` へ移し、crate ごと撤去した。設計は consumer-app-structure.md §3.3。

| 項目 | 行き先・扱い |
| --- | --- |
| 入口の生成 | `fandhe-macros` の `#[fandhe::main]`（`fandhe::main` で再公開）。生成コードは `fandhe::__private` の `run`・`run_android`・`start_web` を呼ぶだけ |
| 各 OS の入口・ソフトキーボード・iOS の入力欄の橋渡し | `crates/fandhe/src/entry/`（`android.rs`・`ios.rs`・`web.rs`・`soft_keyboard.rs`・`ios_text_input.rs`）と `crates/fandhe/ios/fandhe_ios_text_input.m`（`build.rs` が iOS で compile）。`fandhe` は iOS だけ `deny(unsafe_code)` |
| 起動前の登録・終了処理・Activity 再生成時の破棄 | カタログの `main.rs`・`lib.rs` が機能ごとに呼んでいた一覧を `crates/fandhe/src/entry/lifecycle.rs` へ移し、feature で囲んだ。新しい機能 crate が crate ルートから `register` を出したら、ここへ同じ形で足す（`tests/features.rs` が足し忘れを落とす）。終了処理と再生成時の破棄は #1453 で登録表へ移した（§34） |
| 画面の名前での選択（`FANDHE_PROXY_APP`・debug システムプロパティ・自動撮影・Windows の URL・ファイル起動の既定画面・Android の画面ゲート） | カタログ専用として `crates/fandhe-gallery/src/select.rs` へ移した。入口は名前を知らない |
| TV のフォーカス移動・プロトタイプ・計測用の入口 | `crates/fandhe-gallery/src/demo/`。計測ビルド（`frame-metrics`・`cold-start-probe`・`debug-proxy-app`）は gallery の feature になった |
| 描画テスト | `fandhe-render-egui/tests/` へ移した。プロトタイプ・TV フォーカスを使う 3 本（`ax_tree`・`prototype_render`・`virtual_list_render`）は `fandhe-gallery/tests/` |
| カタログの依存 | `fandhe` を全機能の feature つきで使う。feature の一覧は `migrate-capability.mjs sync` が 2 つ目の目印ブロックへ書く |
| insets の取り付け | 共通層の `HostInsetsLifecycle` が何もしない配り先を登録する（機能を 1 つも選ばないアプリでも余白が取れる） |
| `cargo fandhe gen` | cdylib の lib target が無いアプリ（iOS・デスクトップだけ）には Android の生成物を出さない（従来はエラー） |
| 利用者の `build.rs` | 入口のためには要らない（`compile_objc` は `rustc-link-lib` で伝わる）。Swift 薄層・弱リンクを持つ 6 機能を選ぶときだけ、`import_link_args` での出し直しが要る（consumer-app-structure.md §9） |

## 32. コールバック型の機能に非同期の入口を足す（#1367）

§8.2 の「同期の `platform_<stem>()` では実機能に届かない機能は begin / poll / discard 型の入口も公開する」に合わせて、
第 1〜15 束の機能 crate を洗い出した（一覧は #1367）。入口が欠けていたのは compose-mail-sms の iOS・Android と
share-sheet の Windows で、ほかは同期の wrapper か既存の非同期の入口で OS まで届く。

### compose-mail-sms（iOS・Android）

| 項目 | 扱い |
| --- | --- |
| 入口 | `begin_compose_mail_sms(&ComposeRequest)`・`poll_compose_mail_sms`・`discard_compose_mail_sms`。crate ルートから出す。iOS / Android 以外は `Unsupported`（macOS・Windows は同期の `platform_compose_mail_sms`） |
| slot | 結果を画面の型ではなく OS の生の値（`ComposeOutcome` / `ComposeMailSmsError`）で置き、画面が取り出すときに写す。画面は `begin_excluding(&[PUBLIC])` と `poll_and_finish_owned`、公開入口は `begin_parking`（前例は file-picker・eye-dropper） |
| busy | 進行中の要求（作成画面が開いたまま）と公開側の未取得の結果は、どちらの開始も `Internal(BUSY)` で断る。discard は作成画面を閉じず、OS の結果が届くまで slot を残す。iOS は delegate が呼ばれないまま閉じられるとプロセス終了まで busy のまま残る（天井。reset が無い） |
| 失われた要求 | Android の再生成の reset で消えた要求は、公開側の poll が `Internal(LOST)` を 1 度だけ返す。画面状態は作り直される（残っていれば失敗で終える） |
| ホストのテスト | `bridge` を `test` でもコンパイルし、slot の扱い（受け取り待ち・busy・discard・lost）を確かめる |

### share-sheet（Windows）

macOS・iOS・Android は同期の `platform_share_sheet` で OS まで届く。Windows は UI スレッドから呼ぶ前提で、塞ぐと
キャンセルの観測（前面）が進まないため、同期の入口は `Unsupported` のまま非同期の入口を足した。

| 項目 | 扱い |
| --- | --- |
| 入口 | `begin_share_sheet(&ShareRequest)`・`poll_share_sheet`・`discard_share_sheet`。crate ルートから出す。Windows 以外は `Unsupported`（begin）・`None`（poll）・`false`（discard） |
| slot | 画面は `begin_replacing(&[PUBLIC])`（自分の前の要求は従来どおり置き換える）と `poll_and_finish_owned`、公開入口は `begin_parking` |
| busy | 公開の開始は、進行中の要求（画面経由を含む）と自分の未取得の結果があれば `Internal` で断る。画面の開始は、公開入口の要求が進行中・未取得のときだけ処理中の失敗で断る（自分の進行中は置き換える）。メインウィンドウが前面でない間（共有 UI が開いている等）も公開の開始を断る。discard 直後で共有 UI がまだ前面を取る前の開始は防げない（天井） |
| キャンセル | 共有 UI を閉じた通知が無いため、poll のたびに `GetForegroundWindow` で前面を観測し、画面と同じ判定で `Cancelled` を推定する。結果が出るまで 100ms 程度の間隔で poll する。前面を失った状態を一度も観測できなければ確定しないので、そのときは discard で捨てる |
| discard | 共有 UI は閉じず、進行中でも slot の記録を消す（後から届く結果は id の照合で捨てる） |
| 失われた要求 | 画面側は固定文言（`LOST`）の失敗で終える。公開側の poll は slot から消えた要求に `Err(Internal)` を 1 度だけ返す |
| ホストのテスト | `bridge` を `test` でもコンパイルし、結果の変換・受け取り待ち・discard・lost・同じ poll でのキャンセルを確かめる |

## 33. 同期入口の待ちを打ち切れるようにする（#1304）

calendar の `platform_calendar().add_event` と live-activity の `run_live_activity` は、OS の完了まで期限なしで待つ
（期限で失敗を返すと、後から OS 側で保存・開始が起き、再試行で重複するため）。macOS・iOS で OS のコールバックが失われると、
呼び出し側のスレッドが戻らず、後続の要求も busy で断られ続けた。§8.2 の begin / poll / discard を足して、呼び出し側が待ちを打ち切れるようにした。

| 項目 | 扱い |
| --- | --- |
| 入口 | calendar は `begin_add_event(&EventDraft)`・`poll_add_event`・`discard_add_event`（macOS・iOS・Android。ほかは `Unsupported`・`None`・`false`）。live-activity は `begin_live_activity(op)`・`poll_live_activity`・`discard_live_activity`。crate ルートから出す |
| 同期の入口 | 残す。`begin` と同じ経路で始め、`PublicEntry::wait` が結果か失われた要求まで待つ。doc に「OS の完了まで待つ。打ち切りたいときは begin / poll / discard を使う」と書いた |
| 共通部品 | `fandhe_runtime::request_slot::PublicEntry`。`RequestSlot` と `SlotOwner` の上に、公開入口の持ち主の印と poll・discard の直列化だけを足した（各 crate に複製していた `WAITERS`・`begin_external`・`cancel_external` を消した）。#1450 で app-badge・passkey-signin・notification も載せた（下の各節） |
| slot | 結果は OS の生の値（`Result<AddEventOutcome, CalendarError>`・`Result<LiveOutcome, LiveActivityError>`）で置き、画面が取り出すときに写す。画面は `begin_excluding(&[PUBLIC])` と `poll_and_finish_owned`、公開入口は `begin_parking`（前例は compose-mail-sms） |
| 未確定 | `poll` が `None` のまま `discard` した要求。失敗ではなく、OS 側で後から完了しうる。結果は届かない（id で照合して捨てる） |
| busy | 進行中の要求（画面経由を含む）と公開側の未取得の結果は、どちらの開始も `Internal("… busy")` で断る。discard は OS の操作を取り消さず、OS の結果が届くまで slot を残す（完了の通知が来るまで記録を消さない）。OS の結果が届かないままなら、プロセス終了まで busy のまま残る（天井。Android は `reset` で解ける） |
| 失われた要求 | Android の再生成の `reset` で消えた要求は、`poll`（同期の待ちを含む）が `Internal("… reset")` を 1 度だけ返す。公開側の届いた未取得の結果は `PublicEntry::reset` が残し、そのまま取り出せる（プロセスは生きていて、OS で済んだ操作を失敗にしない。#1450） |
| 旧版からの変更 | 画面の slot は画面用の結果（`AddOutcome`・`LiveResult`）ではなく生の値を持つ。画面が Android の再生成の `reset` で要求を失ったときは、失敗で終える |
| ホストのテスト | `bridge` を `test` でもコンパイルし、打ち切り・遅れて届いた結果の破棄・次の要求・画面との排他・同期の待ちの復帰を確かめる |

### app-badge（#1450）

| 項目 | 扱い |
| --- | --- |
| 入口 | `begin_app_badge(BadgeValue)`・`poll_app_badge`・`discard_app_badge`（iOS・Android）。macOS・Windows は同期の `set` が OS への 1 回の呼び出しで戻るため、ほかの OS と同じく `Unsupported`・`None`・`false` |
| slot | 依頼した値と OS の生の結果（`(u32, Result<BadgeOutcome, AppBadgeError>)`）を置く。画面は `begin_excluding(&[PUBLIC])`（旧版は公開側の未取得の結果を守らなかった）、公開入口は `PublicEntry::begin`。依頼の失敗は `abort` |
| busy・失われた要求 | どちらも `Internal`（エラー型に文言を持たない） |

### passkey-signin（#1450）

| 項目 | 扱い |
| --- | --- |
| 入口 | `begin_passkey_signin(PasskeyOp)`・`poll_passkey_signin`・`discard_passkey_signin`（Android）。Windows は同期の `run` が OS の UI の応答まで塞いで実結果を返すため、ほかの OS と同じく `Unsupported`・`None`・`false` |
| slot | OS の生の結果を置く（旧版と同じ）。Android の画面は `begin_excluding(&[PUBLIC])`、公開入口は `PublicEntry::begin`。Windows の画面のワーカーは同じ `SLOT` を従来どおり `begin` で使う（公開入口と同時には走らない） |
| busy・失われた要求 | どちらも `Internal`（エラー型に文言を持たない）。RP ID 未設定・不正は OS を呼ばずに `Unsupported` で、slot を空ける |

### notification（#1450）

| 項目 | 扱い |
| --- | --- |
| 入口 | `begin_notification(&NotificationRequest)`・`poll_notification`・`discard_notification`（iOS・Android）。macOS・Windows は同期の `notify` が OS の結果まで待って戻るため、ほかの OS と同じく `Unsupported`・`None`・`false` |
| slot | 画面用へ写した値ではなく OS の生の結果（`Result<NotifyOutcome, NotificationError>`）を置き、画面が取り出すときに写す。画面は `begin_excluding(&[PUBLIC])`、公開入口は `PublicEntry::begin`。開始順をそろえていた `START` のロックは、先行があれば断るため不要になり消した |
| 旧版からの変更 | 旧版は後から来た要求（画面・同期の入口とも）が先行を置き換え、先行の待ちを `Cancelled` で戻していた（先行の通知は後から出うる）。今は先行があれば busy（`Internal("notification busy")`）で断る。画面が Android の再生成の `reset` で要求を失ったときは、`Cancelled` ではなく失敗で終える |
| 失われた要求 | 進行中の要求は、公開側の `poll`（同期の待ちを含む）が `Internal("notification reset")` を 1 度だけ返す。届いた未取得の結果（旧 Activity の破棄が先に届けた `Internal("notification interrupted")` を含む）は `PublicEntry::reset` が残す |

## 34. 終了処理と再生成時の破棄を登録表へ移す（#1453）

入口の `lifecycle.rs` が feature つきで呼んでいた終了処理・画面の破棄・Android の再生成時の破棄を、`fandhe-runtime` の登録表
（`fandhe_runtime::teardown`）へ移した。機能 crate は初めて使われたときに自分を登録する。直接依存で選んだ標準機能と第三者の機能でも
片付けが走り、`fandhe-render-egui` の `set_teardown_hooks`（プロセスで 1 回だけ）は撤去した。契約は capability-crate-contract.md 3.4 節。

| 項目 | 扱い |
| --- | --- |
| 登録の口 | `fandhe_runtime::teardown::register(Teardown::new("<id>")…)`。`on_exit`（アプリの終了）・`on_screen_drop`（`ProxyApp` の破棄）・`on_android_recreate`（再生成の前）・`stage`（`Stage::Shared` は `Stage::Feature` の後に止める） |
| 表を回す側 | `ProxyApp::on_exit` と一覧表示中の `Menu::on_exit` が `run_exit`、`ProxyApp` の `Drop` が `run_screen_drop`、`fandhe` の Android の入口が `run_android_recreate` |
| 起動前の登録 | 移さない（`register`・Windows の起動時の処理は初めて使われるより前に要る）。`lifecycle.rs` の `before_launch` に残し、feature で選ぶか利用者が呼ぶ |
| 停止順 | audio-session だけ `Stage::Shared`。media-playback・now-playing-controls の後に止まる（登録順に依らない）。旧 `lifecycle.rs` の media-playback → now-playing-controls の前後は同じ段階の中なので保証しない（依存は無い） |
| 起動時の片付け | 旧版は Android の新しいプロセスでも `android_main` が全機能の `reset_*` を呼んでいた。前のプロセスが残した固定 id の通知を閉じていた 2 機能は、Java の `attach` がプロセスで最初の Activity の生成で 1 回だけ閉じる（live-activity の `LiveActivityHelper.attach` が `dismissAll`、now-playing-controls の `NowPlayingHelper.attach` が `cancel(TAG, NOTIFICATION_ID)`） |
| 検査 | `crates/fandhe/tests/features.rs` が、`register_teardown` の本体（コメントを除く）の `fandhe_runtime::teardown::register(…)`・`Teardown::new("<id>")`・各関数の `.on_exit(crate::…)`・`.on_android_recreate(crate::…)`、入口の先頭の `register_teardown()`（1 行の本体も見る）、`pub use … as` が無いこと、`lifecycle.rs` から直接呼ばないこと、audio-session の `.stage(fandhe_runtime::teardown::Stage::Shared)` を見る |

機能 crate に足す手順は次のとおり。

1. `driver.rs` に登録の関数を置く。再生成時の破棄は Android でだけ登録する（旧 `lifecycle.rs` と同じ）

   ```rust
   /// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
   pub(crate) fn register_teardown() {
       let t = fandhe_runtime::teardown::Teardown::new("<id>").on_exit(crate::shutdown);
       #[cfg(target_os = "android")]
       let t = t.on_android_recreate(crate::reset_pending_tracking);
       fandhe_runtime::teardown::register(t);
   }
   ```

2. 次の本体の先頭で `register_teardown();`（`driver.rs` の外は `crate::driver::register_teardown();`）を呼ぶ。
   crate ルートから出す関数、`driver.rs`・`lib.rs` の行頭の `pub fn`（effect を含む）、公開型（`driver.rs`・`lib.rs` の `pub struct` /
   `pub enum` と crate ルートが名前で出す型）の `impl` の `fn`（trait の実装を含む。`NativeBluetoothLe::scan` のように型を直接作って
   呼ぶ経路があるため）。`shutdown` などの片付けそのもの・`const fn`・std の trait（`Debug`・`From` など）の実装は除く。
   `contract.rs` の型は対象外（登録表が片付ける static の状態に触れない）。crate ルートの再公開に `as` で別名を付けない
3. 片付けの関数が、使われていない状態でも 2 回呼ばれても安全かを確かめる（登録表は呼ぶ回数を 1 回に絞らない）
4. 前のプロセスが残した OS の状態を起動時に片付ける必要があれば、`reset_*` に頼らず provider（`FeatureLifecycleProvider`）で行う
5. `cargo test -p fandhe --test features` を通す

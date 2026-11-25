//! fandhe-multi-platform の Web 共通層（TASK-21.4 / Issue #1185、REQ-21）。
//!
//! 端末機能の Web 実装が共有する部品を、DOM レンダラ（`fandhe-web-dom`）から切り出した crate。
//! `fandhe-platform-android` / `fandhe-platform-apple` と同じ位置づけで、機能 crate（`fandhe-cap-*`）が
//! 依存できるよう workspace 内の他 crate（`fandhe-core` を含む）に依存しない。
//!
//! # 公開するもの
//!
//! - 機能向け（`wasm32`）: [`Applier`]・[`WebEffect`]（状態の書き戻し）、[`is_live`]・[`root_of`]
//!   （マウントの生存確認）、[`on_mount_release`]（破棄時の解放の登録）、[`query_permission`]、
//!   隠した input の土台（[`open_file_input`]・[`open_color_input`]・[`close_input`]・[`read_file`]）
//! - レンダラ向け（`wasm32`）: [`register_mount`]・`Applier::new`
//! - 全ターゲット: [`query_param_bytes`]（URL クエリの復号、純関数）・[`media_pref`]（`matchMedia` の結果の写像、純関数）
//!
//! # `web-sys` の feature
//!
//! 本 crate は自分が使う分だけ宣言する。機能 crate は自分が使う feature を自分の `Cargo.toml`
//! （`wasm32` の target 依存）に書く。Cargo が和集合にするため、共通層へ集める必要はない。
//!
//! # 機能を crate へ移すとき（解放フック）
//!
//! 破棄時の `release_mount` は、機能 crate が effect の入口で `on_mount_release("<id>", release_mount)`
//! を呼んで登録する。未移行の機能は `fandhe-web-dom` の `mount::release_features` がまとめて登録する
//! ため、機能を移すときはその機能の行を `release_features` から消す。
//!
//! # 隠した input 要素（#1515 で足す土台）
//!
//! 隠した `<input>` でブラウザの選択画面を開く 5 crate（file-picker と同じ crate の tsv-parse・photo-picker・barcode-scan・
//! video-capture・color-picker）が共有する土台を、本 crate の `hidden_input`（`wasm32` 専用）に置く。
//! `fandhe-web-dom` の `file_picker.rs`・`color_picker.rs` も機能を移すまでこの土台を使う。各機能の PR はこれを使い、`<input>` の生成・購読・解放を自分で書かない。
//!
//! - 持ち主: 入力は「機能の id（`&'static str`）+ 持ち主（画面のマウント id か、公開入口）」の組で引く。同じ組の入力は 1 つだけで、
//!   残っていれば新しく開く前に解放する（古い完了の手は呼ばない）
//! - 開く: `open_file_input`（`type=file`・`hidden` 属性・`accept`・任意の `capture`）と `open_color_input`（`type=color`・初期値。
//!   `showPicker()` に要るため `hidden` にせず 1px・透明にする）。どちらも要求のたびに新しく作って `document.body` 直下へ足し
//!   （マウントの root は再描画で作り直されるため置かない）、購読してから `showPicker()`（color で有れば）か `click()` を同期で呼んで戻る。
//!   `click()` の前に `await` を挟まない（transient activation。画面ではボタンの click から、`#[fandhe::main]` ではボタンを押したフレームの
//!   中で呼ぶ）。`document.body` が無い・要素を作れない → `Err`。color で `type` を読み戻して `color` でない → `Err(Unsupported)`。
//!   `showPicker()` の例外 → `Err`。`Err` のときは足した要素・購読を残さない
//! - 確定は 1 回だけ: file は `change`（1 つ目の `File`、空なら `None`）か `cancel`（`None`）、color は `change`（`value`）で確定する。
//!   受けたコールバックの中では何も捨てず、`spawn_local` へ移ってから記録を表から外し、要素を DOM から除き、購読を外し、`Closure` と
//!   完了の手が捕まえた値を drop し、その後で完了の手を呼ぶ。確定の後に表へ何も残さない（#1599 の取り残しを繰り返さない）
//! - 閉じる: `close_input(id, 持ち主)` は記録を外して同じ後片付けをし、完了の手を呼ばずに drop する。ブラウザの選択画面はページから
//!   閉じられないため、閉じた後に選ばれた値は届かない。画面のマウントの持ち主の入力は、土台が自分で `on_mount_release` に登録した
//!   解放で、そのマウントの分だけを閉じる（機能 crate が書き漏らしても残らない）
//! - 読む: `read_file(file, max_bytes)` は `File::size()` で上限を確かめてから `arrayBuffer()` を待ち、読んだ長さをもう一度確かめて
//!   `Vec<u8>` を返す（上限超過と読み取り失敗を分けて返す）。ファイル名・中身・例外の `message` はログへ出さない
//! - 期限・タイマーは張らない。`pagehide`・`visibilitychange` でも閉じない（移す前と同じ）。`cancel` を出さないブラウザでは file が
//!   確定しないため、持ち主が閉じる
//! - 守らない範囲: ブラウザが選択画面を開かない・2 つ目を開かない場合（確定しないまま残り、持ち主が閉じる）、複数タブ
//! - 新しい依存は足さず（`web-sys` の feature だけ）、`unsafe` も使わない
//!
//! # 守る範囲
//!
//! 1 ページ内の単一スレッド（`wasm32`）。複数タブ・複数ページ間の整合は範囲外。
//!
//! `#![forbid(unsafe_code)]`: `wasm-bindgen` の `Closure` は safe API で、本 crate は `unsafe` を要求しない。

#![forbid(unsafe_code)]

mod media;
mod query;
pub use media::media_pref;
pub use query::query_param_bytes;

#[cfg(any(target_arch = "wasm32", test))]
mod release_hooks;

#[cfg(target_arch = "wasm32")]
mod hidden_input;
#[cfg(target_arch = "wasm32")]
mod mount;
#[cfg(target_arch = "wasm32")]
mod permission;

#[cfg(target_arch = "wasm32")]
pub use hidden_input::{
    InputOwner, OpenError, ReadError, close_input, open_color_input, open_file_input, read_file,
};
#[cfg(target_arch = "wasm32")]
pub use mount::{
    Applier, RenderTrigger, WebEffect, is_live, on_mount_release, register_mount, root_of,
};
#[cfg(target_arch = "wasm32")]
pub use permission::query_permission;

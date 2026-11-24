//! 連絡先選択の機能 crate（REQ-21 / TASK-21.4、Issue #1330、手順は `docs/operations/capability-crate-migration.md`）。
//!
//! OS の連絡先ピッカーで利用者に 1 件を選ばせ、表示名だけを受け取る（連絡先の一覧取得・書き込み・名前以外の項目は扱わない）。
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装（macOS・iOS は `apple`、Android は `android`）を
//! 1 つに集める。macOS・iOS・Android は OS コールバックの結果を pull 型の bridge（`RequestSlot`）で受ける。Web（Contact Picker API）は
//! `web.rs` が実装し（#1511 で `fandhe-web-dom` から移した）、Promise を返すため [`begin_contacts`] / [`poll_contacts`] /
//! [`discard_contacts`] で使う（同期の [`platform_contacts`] は wasm32 でも `Unsupported`）。それ以外は `Unsupported` 固定。
//!
//! 呼び出し元は最終成果物（`fandhe-gallery`）の画面レジストリと `fandhe-web-dom` の DOM 出力の画面（どちらも
//! `contact_pick_effect`）と、Activity 再生成時の
//! `reset_pending_tracking`（Android）。入口 [`platform_contacts`] は画面の状態型に依存しない。画面の状態型を参照してよいのは
//! `driver` だけ。
//!
//! 守る範囲: 1 プロセス内での要求と結果の順序・嘘の成功の禁止（キャンセルと失敗を区別し、古い世代の結果は捨てる）・
//! 名前（個人情報）をログへ出さないこと。守らない範囲: 連絡先アプリ側の挙動、再生成をまたいだ保留中の要求の復元（`reset_pending_tracking` を呼ぶ構成では破棄し、呼ばない構成では Java 側が引き継いだ結果を 1 度だけ届ける）、
//! Android で連絡先アプリが結果を返さない間に後続の要求が断られ続けること（固定タイムアウトは掛けない）。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "ios", target_os = "macos")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "android", target_os = "ios", target_os = "macos"),
    deny(unsafe_code)
)]

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
// 純関数（resolve 値・例外の写像）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;

pub use contract::*;
#[cfg(target_os = "android")]
pub use driver::reset_pending_tracking;
pub use driver::{begin_contacts, discard_contacts, platform_contacts, poll_contacts};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::ContactsError;

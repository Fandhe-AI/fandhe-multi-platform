//! digital-credentials（デジタル身分証の提示要求）の機能 crate（REQ-21 / TASK-21.4、手順は `docs/operations/capability-crate-migration.md`）。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs` と `fandhe-web-dom` の DOM 出力の画面（どちらも `digital_credentials_effect`）。
//! ネイティブ OS は全て `Unsupported`（Android は対応表で `possible` のまま未実装）で、成功へ倒さない。
//! Web（`navigator.credentials.get()`）は `web.rs` が実装し、Promise を返すため [`begin_digital_credentials`] /
//! [`poll_digital_credentials`] / [`discard_digital_credentials`] で使う（同期の `platform_digital_credentials()` は wasm32 でも `Unsupported`）。
//! 守る範囲は応答の中身（`data`）・例外の `message`・nonce をログや画面に出さないこと。守らない範囲は提示先の検証。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_digital_credentials()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

#![forbid(unsafe_code)]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(any(target_arch = "wasm32", test))]
mod web;

pub use contract::*;
pub use driver::{
    begin_digital_credentials, discard_digital_credentials, platform_digital_credentials,
    poll_digital_credentials,
};
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::DigitalCredentialsError;

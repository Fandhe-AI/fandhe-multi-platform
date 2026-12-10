//! cloud-db-sync の機能 crate（REQ-21 / TASK-21.4）。iCloud のプライベートデータベースへ文字列 1 件を保存・取得する。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`cloud_db_sync_note_effect`）。
//! 守る範囲・守らない範囲は `contract` の doc を参照。iOS は CloudKit（`ios`）、ほかの OS は `Unsupported`
//! （macOS は保留、ほかは対応表で `no`）。
//!
//! 契約（`contract`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_cloud_db_sync()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は iOS 実装の FFI に限る（`// SAFETY:` を付ける）。iOS だけ deny へ緩める。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
#[cfg(any(target_os = "ios", test))]
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
mod ios;

pub use contract::*;
pub use driver::platform_cloud_db_sync;

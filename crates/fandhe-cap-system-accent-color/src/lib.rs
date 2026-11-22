//! 機能 crate「システムのアクセント色」（system-accent-color）。契約（`contract`）・失敗の種類（`error`）・
//! effect ドライバ（`driver`）・OS 別実装（`android`・`macos`・`windows`・`web`、`macos/*.m`、`android/java/*`）・
//! 機能宣言（`Cargo.toml` の `[package.metadata.fandhe]`）を 1 つに集める（REQ-21 / TASK-21.4、Issue #1189。
//! 移行の手順は `docs/operations/capability-crate-migration.md`）。
//!
//! 呼び出し元: 利用側（`fandhe-gallery` の `screens/registry.rs`）が [`system_accent_color_show_effect`] を
//! 画面（`fandhe_core::screens::system_accent_color_show`）の effect として登録する。DOM 出力の画面には
//! `fandhe-web-dom` が wasm32 版の effect を渡す（Web 実装は本 crate の `web.rs`、#1485）。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 [`platform_system_accent_color`] は状態型に依存しない。
//!
//! 守る範囲と守らない範囲は `contract.rs` の契約を参照。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "macos")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "android", target_os = "macos"), deny(unsafe_code))]

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_arch = "wasm32", test))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::platform_system_accent_color;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::SystemAccentColorError;

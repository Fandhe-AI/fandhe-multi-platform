//! 機能 crate「画面スリープ抑止」（screen-wake-lock）。契約（`contract`）・失敗の種類（`error`）・effect ドライバ
//! （`driver`）・OS 別実装（`android`・`ios`・`macos`・`windows`、`ios/*.m`・`macos/*.m`、
//! `android/java/*`）・機能宣言（`Cargo.toml` の `[package.metadata.fandhe]`）を 1 つに集める
//! （REQ-21 / TASK-21.4、Issue #1187。移行の手順は `docs/operations/capability-crate-migration.md`）。
//!
//! 呼び出し元: 利用側（`fandhe-gallery` の `screens/registry.rs`）が `driver::wake_lock_toggle_effect` を画面
//! （`fandhe_core::screens::wake_lock_toggle`）の effect として登録し、Web の DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）は
//! wasm32 版の同名の effect を渡す。Web（Screen Wake Lock API）は `web.rs` が実装し（#1512 で `fandhe-web-dom` から移した）、
//! wasm32 の [`begin_screen_wake_lock`] 系と DOM 出力の画面で使う。egui・`fandhe-device` には依存しない。
//!
//! 守る範囲と守らない範囲は [`ScreenWakeLock`] の契約（`contract.rs`）を参照。

// unsafe は OS 実装の FFI（iOS・macOS・Windows）に限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
// Android の JNI 呼び出しは共通層（`fandhe-platform-android`）に閉じるため、unsafe を持たない。
#![cfg_attr(
    not(any(target_os = "ios", target_os = "macos", target_os = "windows")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "ios", target_os = "macos", target_os = "windows"),
    deny(unsafe_code)
)]

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(any(target_os = "ios", test))]
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
mod ios;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]
mod macos;
// 純関数（取り直しの判定・世代照合）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::{
    begin_screen_wake_lock, discard_screen_wake_lock, platform_screen_wake_lock,
    poll_screen_wake_lock, screen_wake_lock_held,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::ScreenWakeLockError;

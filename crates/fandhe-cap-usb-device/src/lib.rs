//! 機能 crate「USB 機器の一覧」（usb-device）。契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・
//! OS 別実装（`android`・`macos`・`windows`）・機能宣言（`Cargo.toml` の `[package.metadata.fandhe]`）を 1 つに集める
//! （REQ-21 / TASK-21.4、Issue #1189。移行の手順は `docs/operations/capability-crate-migration.md`）。
//!
//! 呼び出し元: 利用側（`fandhe-gallery` の `screens/registry.rs`、Web は `fandhe-web-dom` の DOM 出力の画面）が
//! `driver::usb_device_show_effect` を画面（`fandhe_core::screens::usb_device_show`）の effect として登録する。
//! 画面の状態型を参照してよいのは `driver` だけ。契約と OS 実装は状態型に依存しない。
//!
//! Web（WebUSB / WebHID）は `web.rs` が実装し（#1511 で `fandhe-web-dom` から移した）、Promise を返すため
//! [`begin_usb_device`] / [`poll_usb_device`] / [`discard_usb_device`] で使う（同期の [`platform_usb_device`] は wasm32 でも
//! `Unsupported`）。
//!
//! 守る範囲と守らない範囲は `contract.rs` の契約を参照。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "macos", target_os = "windows")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "android", target_os = "macos", target_os = "windows"),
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
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
// 純関数（resolve 値・例外の写像）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::{begin_usb_device, discard_usb_device, platform_usb_device, poll_usb_device};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::UsbDeviceError;

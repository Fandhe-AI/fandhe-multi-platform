//! color-picker（OS の色の選択ダイアログ）の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行、#1192）。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`color_picker_pick_effect`）と、DOM 出力の画面を組む `fandhe-web-dom` の
//! `demo.rs`（wasm32 版の `driver::color_picker_pick_effect`）。
//! iOS（`UIColorPickerViewController`）・macOS（`NSColorPanel`）・Windows（`ChooseColorW`）・Web（`<input type="color">`、`web`。#1515 で
//! `fandhe-web-dom` から移した）が実装し、他の OS は `Unsupported`。
//! 色の型と検証はスポイト（eye-dropper）と共有するため `fandhe-device` に残してある。
//! 守る範囲は範囲外の値・変換失敗・キャンセルを成功色に畳まないこと。守らない範囲は表示中の他機能の操作（Windows は
//! `ChooseColorW` が自前のメッセージループを回すため、表示中は描画が止まる）。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_color_picker()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "ios", target_os = "macos", target_os = "windows")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "ios", target_os = "macos", target_os = "windows"),
    deny(unsafe_code)
)]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::begin_color_pick;
pub use driver::{discard_color_pick, platform_color_picker, poll_color_pick};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::ColorPickerError;
pub use fandhe_device::eye_dropper::PickedColor;

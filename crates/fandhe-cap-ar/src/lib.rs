//! 機能 crate「AR 表示」（ar）。契約（`contract`）・effect ドライバ（`driver`）・iOS の実装（`ios`＝ARKit の FFI、
//! `ios/*.m`）・Android の実装（`android`＝ARCore、`android/java/`）・Web の実装（`web`＝WebXR `immersive-ar`、#1520 で `fandhe-web-dom` から移した）・機能宣言
//! （`Cargo.toml` の `[package.metadata.fandhe]`）を 1 つに集める
//! （REQ-21 / TASK-21.4、Issue #1187。移行の手順は `docs/operations/capability-crate-migration.md`）。
//!
//! 呼び出し元: 利用側（`fandhe-gallery` の `screens/registry.rs`）が `driver::ar_show_effect` を画面
//! （`fandhe_core::screens::ar_show`）の effect として登録する。DOM 出力（`fandhe-web-dom`）は同名の wasm32 版を
//! `mount_with_effect` に渡す。`#[fandhe::main]` の Web は [`platform_ar`] が返す Web の実装を直接使う
//! （契約は `contract` の「Web（wasm32）」。`ar-camera-view` の Web も同じ実装）。
//! カメラ映像の縮小（`camera_preview_stream`）と待ちの追跡（`compass`）は他機能も使う純粋なコードのため
//! `fandhe-device` に残し、そこへ依存する。egui には依存しない。
//!
//! 守る範囲と守らない範囲は [`ArTracking`] の契約（`contract.rs`）を参照。

// unsafe は iOS の FFI（`ios`）と Android の JNI エクスポート（`android`）だけ。それ以外の OS では禁止する。
#![cfg_attr(
    not(any(target_os = "ios", target_os = "android")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "ios", target_os = "android"), deny(unsafe_code))]

// Android の実装（ARCore、#1702）。純関数はホストで試験する。
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
mod android;
// OS 実装の結果コードの写像（iOS と Android で共有する）。
#[cfg(any(
    target_os = "ios",
    target_os = "android",
    all(test, not(target_arch = "wasm32"))
))]
mod codes;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
#[cfg(any(target_os = "ios", all(test, not(target_arch = "wasm32"))))]
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
mod ios;
// Android の位置を開始地点の座標へ写す純関数（Android の実装が使う。#1702）。
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
mod origin;
// 純関数は native からもテストできるよう gate を外す（ブラウザに触れる部分は内側の `mod browser` だけ wasm32）。
mod web;

pub use contract::*;
pub use driver::platform_ar;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
// `ArTracking::read_frame` の戻り値型。利用側が `fandhe-device` に直接依存せず実装できるよう再公開する。
pub use fandhe_device::camera_preview_stream::ScaledFrame;

//! user-idle の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。OS 全体の無操作時間を 1 秒間隔で読む。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`user_idle_show_effect`）。macOS（CoreGraphics）と Windows（`GetLastInputInfo`）が実装し、
//! Web 実装は `web.rs`（#1507 で `fandhe-web-dom` から移した）で、wasm32 の入口 `platform_web_user_idle()` と
//! wasm32 版 `driver::user_idle_show_effect` から使う。iOS・Android は OS 全体の値を返す API が無く `Unsupported`。
//! 守る範囲は不正値（NaN・負・折り返し）を成功に畳まないこと。守らない範囲は別セッション・RDP の入力。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_user_idle()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "macos", target_os = "windows"), deny(unsafe_code))]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(target_os = "macos")]
mod macos;
// 純関数は native からもテストできるよう gate を外す（ブラウザに触れる部分は内側の `mod browser` だけ wasm32）。
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::platform_user_idle;
#[cfg(target_arch = "wasm32")]
pub use driver::platform_web_user_idle;
pub use error::UserIdleError;
#[cfg(target_arch = "wasm32")]
pub use web::WebUserIdle;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;

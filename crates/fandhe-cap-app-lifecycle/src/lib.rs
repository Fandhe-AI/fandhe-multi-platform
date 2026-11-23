//! app-lifecycle（アプリの前面・背面・凍結の通知）の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行、#1192）。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`app_lifecycle_show_effect`）と、wasm32 版の同名 effect を渡す
//! `fandhe-web-dom` の `demo.rs`。Web 実装は `web.rs`（#1507 で `fandhe-web-dom` から移した）で、
//! `platform_app_lifecycle()` の wasm32 分岐と wasm32 版 `driver::app_lifecycle_show_effect` から使う。Android（Activity の Started / Stopped /
//! Resumed / Paused）・iOS・macOS（`NSApplication` の通知）・Windows（メインウィンドウの観測）が実装する。
//! 今の状態は覚えず、出来事が届くたびに OS へ問い直す。購読は id で照合し、停止後・再生成前の古い id の通知は捨てる。
//! 守る範囲は 1 プロセス内の受信順・失敗と非対応を成功に畳まないこと・全終了経路での購読の解除。
//! 守らない範囲は importance の更新が通知より遅れうること・マルチウィンドウでフォーカスが無くても前面と読まれうること。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_app_lifecycle()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は iOS・macOS・Windows の FFI と JNI エクスポート（`nativeOn*`）、Apple の `.m` から呼ばれる受け口（`driver.rs`）に限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    ),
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
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows;
// 純関数は native からもテストできるよう gate を外す（ブラウザに触れる部分は内側の `mod browser` だけ wasm32）。
mod web;

pub use contract::*;
pub use driver::platform_app_lifecycle;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::AppLifecycleError;

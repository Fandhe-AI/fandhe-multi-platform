//! audio-devices（音声の入出力デバイス一覧） の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//!
//! 呼び出し元は `fandhe-gallery` の画面登録（`audio_devices_show_effect`）と、DOM 出力の画面へ wasm32 版の effect を渡す
//! `fandhe-web-dom`。起動時と再取得操作の 1 回だけ OS を読む。Web（`enumerateDevices`）は `web.rs` が実装し（#1509）、
//! Promise で届くため wasm32 だけの [`begin_audio_devices`] / [`poll_audio_devices`] / [`discard_audio_devices`] で読む
//! （同期の `platform_audio_devices()` は wasm32 では `Unsupported`）。
//! 守る範囲は取れなかった結果を「0 件」の成功にしないことと 1 プロセス内の取得で、接続・切断の追従・
//! OS 間の件数の一致・複数プロセスは守らない。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_audio_devices()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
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
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
#[cfg(any(target_arch = "wasm32", test))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::{
    begin_audio_devices, discard_audio_devices, platform_audio_devices, poll_audio_devices,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::AudioDevicesError;

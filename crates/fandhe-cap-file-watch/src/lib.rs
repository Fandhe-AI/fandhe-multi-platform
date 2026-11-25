//! file-watch（選んだフォルダの作成・更新・削除の監視） の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//!
//! 呼び出し元は `fandhe-gallery` の画面登録（`file_watch_show_effect`）と、DOM 出力の画面（`fandhe-web-dom` の `demo.rs` が
//! wasm32 版の `driver::file_watch_show_effect` を渡す）。Web 実装（`web`。#1514 で `fandhe-web-dom` から移した）は wasm32 の
//! `platform_file_watch()`・公開入口 [`begin_file_watch_scan`] / [`poll_file_watch_scan`] / [`discard_file_watch_scan`]・
//! DOM 出力の画面が使う。フォルダ選択は `fandhe-device` の `file_picker` に残る共有部品を使う。
//! 守る範囲は監視の開始失敗を成功にしないことと、停止・破棄時の OS 監視資源の解放で、OS 側の通知の取りこぼし・
//! 複数プロセス・フォルダ外の変更は守らない。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_file_watch()` は状態型に依存しないため、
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
#[cfg(target_os = "macos")]
mod macos;
// 純関数（一覧の生値 → 走査結果・`type` → 合図・`dir` の検証・期限の判定）はホストのテストでも確かめるため `test` でもコンパイルする。
// ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::{
    begin_file_watch_scan, discard_file_watch_scan, platform_file_watch, poll_file_watch_scan,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::FileWatchError;

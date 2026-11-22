//! dynamic-type（OS の文字サイズ設定への追従）の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行、#1302）。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`text_scale_effect`）と、DOM 出力の画面に wasm32 版の effect を
//! 渡す `fandhe-web-dom`（Web 実装は本 crate の `web.rs`、#1485）。OS の倍率は pull で読み、拡大率の適用と
//! ドラッグ中の保留は `fandhe_runtime::HostView` 越しに行う（egui を知らない）。iOS（`UIFont`）・Android
//! （`Configuration.fontScale`）・Windows（`UISettings.TextScaleFactor`）・Web（ブラウザの既定フォントサイズ）が実装し、
//! macOS は公開 API が無く `Unsupported`。
//! 守る範囲は「読めない」を `1.0` で代用しないこと・ドラッグ中に拡大率を変えないこと・描画コンテキスト単位の適用記録。
//! 守らない範囲は稼働中の設定変更への追従（再読込は画面の再表示。Web の DOM 出力は `ResizeObserver` で読み直す）。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_dynamic_type()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は iOS の FFI だけ。該当 OS だけ deny へ緩める。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

#[cfg(target_os = "android")]
mod android;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_arch = "wasm32", test))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::platform_dynamic_type;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::DynamicTypeError;

//! screen-orientation の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行、#1334）。画面の向きの固定・解除と読み戻し。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`screen_orientation_show_effect`）と、Web の DOM 出力の画面（`fandhe-web-dom` の `demo.rs` が wasm32 版 `screen_orientation_show_effect` を渡す）。
//! iOS・Android・Web が実装し（Android は `ScreenOrientationLifecycle` が Helper を Activity ごとに付ける。Web は `web.rs` で、#1512 で `fandhe-web-dom` から移し、
//! `platform_screen_orientation()` の wasm32 分岐で返す）、他の OS は `Unsupported`。
//! 守る範囲は依頼と完了の分離・失敗を成功と見せないこと・期限後に適用しないこと、
//! 守らない範囲は分割画面・マルチウィンドウでの OS による無視・再生成での固定の引き継ぎ（`contract` の doc を参照）。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_screen_orientation()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は iOS の FFI に限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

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
// 純関数（コード写像・期限判定・失敗の写像）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;

pub use contract::*;
pub use driver::platform_screen_orientation;
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::ScreenOrientationError;

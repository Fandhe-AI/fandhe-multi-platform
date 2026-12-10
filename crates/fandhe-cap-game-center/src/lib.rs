//! game-center の機能 crate（REQ-21 / TASK-21.6）。OS のゲーム基盤へサインインする。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`game_center_sign_in_effect`）。
//! 範囲はサインインまでで、ランキング・実績・マルチプレイは持たない（`contract` の doc）。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 [`platform_game_center`] は状態型に依存しない。

// unsafe は iOS の FFI に限る（`// SAFETY:` を付ける）。iOS だけ deny へ緩める。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
// iOS の実体。ホストの試験でも戻りコードの写像を検査するため `test` でも載せる。
#[cfg(any(target_os = "ios", test))]
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
mod ios;

pub use contract::*;
pub use driver::platform_game_center;
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::GameCenterError;

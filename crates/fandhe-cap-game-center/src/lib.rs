//! game-center の機能 crate（REQ-21 / TASK-21.6）。OS のゲーム基盤へサインインする。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`game_center_sign_in_effect`）。
//! 範囲はサインインまでで、ランキング・実績・マルチプレイは持たない（`contract` の doc）。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 [`platform_game_center`] は状態型に依存しない。

#![forbid(unsafe_code)]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;

pub use contract::*;
pub use driver::platform_game_center;
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::GameCenterError;

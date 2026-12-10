//! age-range（年齢区分の確認: OS が保持する年齢区分の共有を 1 回求める）の機能 crate（REQ-21 / TASK-21.4）。
//! 今はどの OS も `Unsupported` を返す（iOS の DeclaredAgeRange は #1218 で足す。Android・macOS は保留）。
//! `fandhe-gallery` の画面登録から effect `age_range_check_effect` が呼ばれる。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_age_range()` は状態型に依存しない。

#![forbid(unsafe_code)]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。入口 crate `fandhe` からは再公開しない。
pub mod driver;
mod error;

pub use contract::*;
pub use driver::platform_age_range;
pub use error::AgeRangeError;

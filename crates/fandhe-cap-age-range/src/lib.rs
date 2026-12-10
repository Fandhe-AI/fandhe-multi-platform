//! age-range（年齢区分の確認: OS が保持する年齢区分の共有を 1 回求める）の機能 crate（REQ-21 / TASK-21.4）。
//! iOS は DeclaredAgeRange（Swift 薄層を弱リンク）。Android・macOS は保留、Windows・Web は対象外で `Unsupported`。
//! `fandhe-gallery` の画面登録から effect `age_range_check_effect` が呼ばれる。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_age_range()` は状態型に依存しない。

// unsafe は iOS の FFI に限る（`// SAFETY:` を付ける）。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。入口 crate `fandhe` からは再公開しない。
pub mod driver;
mod error;
#[cfg(any(target_os = "ios", test))]
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
mod ios;

pub use contract::*;
pub use driver::platform_age_range;
pub use error::AgeRangeError;

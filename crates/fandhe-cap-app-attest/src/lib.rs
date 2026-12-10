//! app-attest の機能 crate（REQ-21 / TASK-21.4）。端末・アプリの真正性証明（Android の Key Attestation・iOS の App Attest）。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`app_attest_effect`）。Android（`AppAttestHelper` の static を JNI で呼ぶ）と
//! iOS（`ios/fandhe_ios_app_attest.m` を C ABI で呼ぶ）を実装し、他の OS は `Unsupported`。Activity の作り直しと画面の破棄では登録表（`fandhe_runtime::teardown`）が `reset_pending_tracking` を呼ぶ。
//! 守る範囲は 1 プロセス内の要求と完了の順序・失敗を成功に畳まないこと・鍵エントリの解放。
//! 守らない範囲はチェーンの信頼性（サーバー側の判断）・StrongBox の不使用・複数プロセス間（`android`・`ios` の doc を参照）。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_app_attest()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// iOS の C ABI 呼び出しだけが unsafe（`ios.rs`）。JNI の unsafe は `fandhe-platform-android` に集約されている。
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

pub use contract::*;
pub use driver::{platform_app_attest, reset_pending_tracking};
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::AppAttestError;

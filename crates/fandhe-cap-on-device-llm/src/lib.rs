//! on-device-llm（端末内 LLM による応答生成） の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//!
//! 呼び出し元は `fandhe-gallery` の画面登録（`on_device_llm_effect`）と、Activity 再生成時と画面の破棄に `reset_pending_tracking` を呼ぶ
//! 登録表（`fandhe_runtime::teardown`）。契約（応答検査・期限・失敗の細分類）は Web 実装（`web.rs`。#1513 で `fandhe-web-dom` から移し、wasm32 の [`begin_on_device_llm`] 系と
//! DOM 出力の画面（`fandhe-web-dom` の `demo.rs` が wasm32 版の `driver::on_device_llm_effect` を渡す）で使う）と共有する。
//! Apple（iOS / macOS）は Swift 薄層（FoundationModels を弱リンク）で、Android は未実装（Unsupported）。
//! 守る範囲はモデル未取得・拒否・混雑・期限切れ・空応答を成功にしないことと 1 プロセス内の要求順序で、応答の非決定性・
//! 複数プロセス・プロンプトの内容の検証（長さの上限のみ）は守らない。プロンプトと応答はログへ出さない。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_on_device_llm()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(not(any(target_os = "ios", target_os = "macos")), forbid(unsafe_code))]
#![cfg_attr(any(target_os = "ios", target_os = "macos"), deny(unsafe_code))]

#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(target_os = "ios")]
mod ios;
// 純関数（availability・例外の `name`・応答の写像）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;

pub use contract::*;
pub use driver::{
    begin_on_device_llm, discard_on_device_llm, platform_on_device_llm, poll_on_device_llm,
    reset_pending_tracking,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::OnDeviceLlmError;

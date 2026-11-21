//! http-get（HTTP 取得・GET 限定）の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行、Issue #1186）。
//!
//! 契約（`contract`: [`Http`]・[`UreqHttp`]・[`parse_items`]）・失敗の種類（`error`: [`HttpGetError`]）・
//! effect ドライバ（`driver`: [`http_fetch_effect`]、native は別スレッド・wasm32 は `Applier` 版）・Web 実装（`web`: 状態型に依存しないブラウザの `fetch`、wasm32 のみ）・
//! 機能宣言（`Cargo.toml`）を 1 つに集める。呼び出し元は画面カタログ（`fandhe-gallery` の
//! `screens/registry.rs` の `effect "http_fetch"` 行）と、DOM レンダラ `fandhe-web-dom` のデモ（`http_fetch_effect`、wasm32）。
//! 取得先の検証（`fandhe_device::http::check_url`）は背景ダウンロード・アップロードと共有のため `fandhe-device` に残る。
//!
//! 守る範囲: https と、ループバック・私設 IPv4 宛ての http だけを許し、リダイレクトを追わず、プロキシを使わず、
//! 本文上限・期限・件数上限を超えさせないこと（失敗を成功に畳まない）。守らない範囲: 取得先サーバーの正しさ、
//! 平文 http 先の盗聴（開発・実機検証用の固定 URL 前提）。
//! 画面の状態型を参照してよいのは `driver` だけ（`web` は状態型に依存しない fetch の口だけを持つ）。
//! 同期の入口 [`platform_http_get`] は wasm32 で [`UnsupportedHttp`] を返す（`#[fandhe::main]` の Web からは取得できない。#1456）。

#![forbid(unsafe_code)]

mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
mod web;

pub use contract::*;
pub use driver::{fetch_items, platform_http_get};
// 同期の入口は全ターゲットで出す（#1456。wasm32 で cfg に外すと、`#[fandhe::main]` の Web で利用者のコードが
// コンパイルできなくなる。wasm32 は `Unsupported` を返す）。
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::HttpGetError;

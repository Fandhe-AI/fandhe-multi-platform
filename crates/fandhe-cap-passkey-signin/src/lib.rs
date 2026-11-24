//! passkey-signin（パスキーの登録とサインイン） の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//!
//! 呼び出し元は `fandhe-gallery` の画面登録と `fandhe-web-dom` の DOM 出力の画面（どちらも `passkey_signin_effect`）と、
//! Activity 再生成時に `reset_pending_tracking` を呼ぶ登録表（`fandhe_runtime::teardown`）。Web（WebAuthn）は `web.rs` が実装し（#1510）、
//! Promise を返すため [`begin_passkey_signin`] / [`poll_passkey_signin`] / [`discard_passkey_signin`] で使う
//! （同期の `platform_passkey_signin()` は wasm32 でも `Unsupported`）。base64url は `digital_credentials`・`web_auth_session` も使うため `fandhe-device::passkey` に残し、ここから再公開する。
//! Android は Credential Manager を使い、Activity ごとの helper（`PasskeyLifecycle`）で要求と OS の UI を持つ。
//! 守る範囲は不整合な応答・失敗・非対応を成功にしないことと 1 プロセス内の同時 1 要求で、署名と rpIdHash の検証・複数プロセスは
//! 守らない。challenge・資格情報 ID・署名・応答 JSON はログ・`Debug` に出さず、永続化しない。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_passkey_signin()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。Android の同期の `run` は OS の完了まで待つ。待ちを打ち切れる入口は
//! [`begin_passkey_signin`] / [`poll_passkey_signin`] / [`discard_passkey_signin`]（打ち切った要求は OS 側で後から完了しうる）。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "windows")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "android", target_os = "windows"), deny(unsafe_code))]

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
#[cfg(any(target_arch = "wasm32", test))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
#[cfg(target_os = "android")]
pub use driver::reset_pending_tracking;
pub use driver::{
    begin_passkey_signin, discard_passkey_signin, platform_passkey_signin, poll_passkey_signin,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::PasskeySigninError;

//! 生体認証の機能 crate（REQ-21 / TASK-21.4、Issue #1330、手順は `docs/operations/capability-crate-migration.md`）。
//!
//! 生体認証（指紋・顔）の成否を 1 回確かめる。契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・
//! OS 実装（iOS・macOS は `LAContext`、Android は `BiometricPrompt`、Windows は Windows Hello）を 1 つに集める。
//! 認証 UI はいずれもコールバック型のため、`BiometricAuth` trait を通さず pull 型の bridge（`RequestSlot`）で結果を受ける
//! （trait 経由は Linux などの `Unsupported` 固定だけ）。Web（WebAuthn）は `web.rs` が実装し（#1510 で `fandhe-web-dom` から移した）、
//! Promise を返すため [`begin_biometric_auth`] / [`poll_biometric_auth`] / [`discard_biometric_auth`] で使う
//! （同期の [`platform_biometric_auth`] は wasm32 でも `Unsupported`）。
//!
//! 呼び出し元は最終成果物（`fandhe-gallery`）の画面レジストリと `fandhe-web-dom` の DOM 出力の画面（どちらも
//! `biometric_check_effect`）と、Activity 再生成時の `reset_pending_tracking`（Android）。入口 [`platform_biometric_auth`] は画面の状態型に依存しない。画面の状態型を
//! 参照してよいのは `driver` だけ。
//!
//! 守る範囲: 1 プロセス内での要求と結果の順序・嘘の成功の禁止（キャンセル・使えない・不一致を区別し、古い世代の結果は
//! 捨てる）・生体データや OS の文言を持ち回らないこと。守らない範囲: Windows の「認証した」が PIN を含みうること
//! （`driver::outcome_from_verification` の doc）、再生成をまたいだ保留中の要求の復元（破棄する契約）、
//! Android で OS が認証 UI の結果を返さない間に後続の要求が断られ続けること（固定タイムアウトは掛けない。`contract::BiometricAuth::authenticate` の doc）。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    ),
    deny(unsafe_code)
)]

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple;
mod contract;
/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
mod error;
// 純関数（写像・hex・UV 判定）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
#[cfg(target_os = "android")]
pub use driver::reset_pending_tracking;
pub use driver::{
    begin_biometric_auth, discard_biometric_auth, platform_biometric_auth, poll_biometric_auth,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::BiometricAuthError;

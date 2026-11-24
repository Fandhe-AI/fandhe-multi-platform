//! app-badge（アプリアイコンのバッジ数） の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//!
//! 呼び出し元は `fandhe-gallery` の画面登録（`app_badge_set_effect`）と、Activity 再生成時に `reset_pending_tracking` を呼ぶ
//! 登録表（`fandhe_runtime::teardown`）。契約の値（`BadgeValue`）は Web 実装（本 crate の `web.rs`、#1509。wasm32 の begin / poll と DOM 出力の画面 effect が使う）と共有する。
//! Android は通知権限のランチャーを持つため `AppBadgeLifecycle`（`FeatureLifecycleProvider`）で Activity ごとに helper を付ける。
//! 守る範囲は権限拒否・非対応・失敗を成功にしないことと 1 プロセス内の要求順序で、OS が実際にバッジを描くか
//! （ランチャーの仕様・通知の集約）・複数プロセスは守らない。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_app_badge()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。iOS・Android の同期の `set` は OS の完了まで待つ。待ちを打ち切れる入口は
//! [`begin_app_badge`] / [`poll_app_badge`] / [`discard_app_badge`]（打ち切った要求は OS 側で後から設定されうる）。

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
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows;

pub use contract::*;
#[cfg(target_os = "android")]
pub use driver::reset_pending_tracking;
pub use driver::{begin_app_badge, discard_app_badge, platform_app_badge, poll_app_badge};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::AppBadgeError;
#[cfg(any(target_arch = "wasm32", test))]
mod web;

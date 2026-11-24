//! flashlight（ライト・トーチの点灯 / 消灯）の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//! iOS は `AVCaptureDevice.torchMode`、Android は `CameraManager.setTorchMode`、Windows は `Lamp`、Web は
//! `MediaStreamTrack` の `torch` を `web.rs` が実装し（#1512 で `fandhe-web-dom` から移した）、wasm32 の [`begin_flashlight`] 系と
//! DOM 出力の画面で使う。`fandhe-gallery` の画面登録から effect `flashlight_toggle_effect` が呼ばれ、Web の DOM 出力の画面
//! （`fandhe-web-dom` の `demo.rs`）は wasm32 版の同名の effect を渡す。
//!
//! 守る範囲: 1 プロセス内の順序、失敗を成功と見せないこと、背景中と破棄後に点けないこと（OS から読み戻した値だけを「点灯中」と出す）。
//! 守らない範囲: 外部からの点け消しへの追従遅れ、他アプリのカメラ使用中の一時的な食い違い、熱による減光、プロセス終了時の後片付け。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_flashlight()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "ios", target_os = "windows")),
    forbid(unsafe_code)
)]
#![cfg_attr(any(target_os = "ios", target_os = "windows"), deny(unsafe_code))]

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
// 純関数（例外の `name` の写像・読み戻し・確認ループの判定）はホストのテストでも確かめるため `test` でもコンパイルする。
// ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows;

pub use contract::*;
pub use driver::{
    begin_flashlight, discard_flashlight, flashlight_is_on, platform_flashlight, poll_flashlight,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::FlashlightError;

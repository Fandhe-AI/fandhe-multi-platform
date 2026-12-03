//! location（現在地の取得）の機能 crate（REQ-21 / TASK-21.4、Issue #1332）。
//!
//! # アプリからの使い方
//!
//! ボタンで 1 回だけ取るなら [`begin_location`] / [`poll_location`] / [`discard_location`] を使う。OS の分岐は要らない。
//! 期限は [`LOCATION_TIMEOUT`]（30 秒）で、過ぎると `Err(LocationError::Timeout)`。
//!
//! ```no_run
//! use fandhe_cap_location::{Fix, begin_location, discard_location, poll_location};
//!
//! /// 画面の状態。`request` が `Some` の間は取得中。
//! struct Here {
//!     request: Option<u64>,
//!     message: String,
//! }
//!
//! /// 「現在地を取る」ボタンを押したとき。
//! fn on_press(s: &mut Here) {
//!     match begin_location() {
//!         Ok(id) => (s.request, s.message) = (Some(id), "取得中".to_string()),
//!         // Busy（取得中の要求がある）・Unsupported（Linux・非 secure context の Web）など。
//!         Err(e) => s.message = e.to_string(),
//!     }
//! }
//!
//! /// フレームごとに呼ぶ。`None` の間は `POLL_INTERVAL` 後に読み直す。
//! /// `fandhe` の effect は `&Here` を受け取るため、状態の書き換えは `tx.send` で積む（getting-started.md 5.1 節・6.3 節）。
//! fn on_frame(s: &mut Here) {
//!     let Some(id) = s.request else { return };
//!     match poll_location(id) {
//!         None => {}
//!         Some(Ok(Fix { latitude_deg, longitude_deg, .. })) => {
//!             s.message = format!("{latitude_deg:.5}, {longitude_deg:.5}");
//!             s.request = None;
//!         }
//!         Some(Err(e)) => (s.request, s.message) = (None, e.to_string()),
//!     }
//! }
//!
//! /// 画面を捨てるときは未回収の要求を捨てる（捨てないと期限まで次の begin が Busy）。
//! fn on_close(s: &mut Here) {
//!     if let Some(id) = s.request.take() {
//!         discard_location(id);
//!     }
//! }
//! ```
//!
//! 位置を表示し続けるなら、[`platform_location`] が返す共有の測位状態を [`Location::last_fix`] で読む。
//! 測位が続く間、値は繰り返し更新される（継続配信型。`Ok(None)` は未取得、`Err` は失敗）。期限は持たない
//! （[`Location::last_fix`] の doc 参照）。測位は `platform_location()` の初回呼び出しで始まる。
//!
//! | OS | 測位の開始 |
//! |---|---|
//! | Windows | PowerShell の子プロセスを起動する |
//! | Android | 権限要求と測位開始を依頼する（Activity が前面にないときは次の `onResume`） |
//! | iOS・macOS | CoreLocation を起動する（どのスレッドからでもよいが、main の run loop、つまり egui のイベントループが要る） |
//! | wasm32 | `navigator.geolocation.watchPosition` をページに 1 本始める（非 secure context は `Err(LocationError::Unsupported)`） |
//! | Linux | 始まらない。`last_fix()` は `Err(LocationError::Unsupported)` |
//!
//! `restart_location`（Windows・Android・iOS・macOS・wasm32 だけにある）は、持っている座標と失敗を捨てて「取得中」へ戻し、
//! 測位を起動し直す。測位中に呼んでも始め直す（Windows は子プロセスを起動し直し、Android は開始要求を出し直す）ため、
//! 失敗からのやり直しに使い、初回の開始には使わない。
//!
//! # 構成
//!
//! iOS・macOS は CoreLocation、Android は `LocationManager`（Play services 不使用）、Windows は PowerShell 子プロセス経由の
//! `Geolocator`。Web は `navigator.geolocation`（`web.rs`。#1506 で `fandhe-web-dom` の `location.rs` から移した）。
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_location()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。
//!
//! 守る範囲: 嘘の成功を出さないこと（権限拒否・サービス無効・未対応を座標へ畳まない）、バックグラウンドでは測位しないこと、
//! 座標をログへ出さないこと、終了時に子プロセス・リスナーを残さないこと。
//! 守らない範囲: 測位精度そのもの・network provider が精度なしの結果を返す場合の欠落、OS 側の測位の非同期確定との時間差。
//!
//! 位置情報画面とジオフェンス画面が測位を共用する。ほかの呼び出し元は `fandhe-gallery` の画面登録（`driver::location_effect`）と、
//! `fandhe-cap-geofence`（`shared_location_precise`・`restart_location`・`start_apple_location_once`・`driver::to_failure_kind`・
//! `POLL_INTERVAL` を使う）。

// unsafe は OS 実装の FFI・JNI エクスポートに限る（`// SAFETY:` を付ける）。該当 OS だけ deny へ緩める。
#![cfg_attr(
    not(any(target_os = "android", target_os = "ios", target_os = "macos")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "android", target_os = "ios", target_os = "macos"),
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
mod web;

pub use contract::*;
#[cfg(target_os = "android")]
pub use driver::reset_retry_tracking;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_arch = "wasm32"
))]
pub use driver::restart_location;
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub use driver::start_apple_location_once;
pub use driver::{
    LOCATION_TIMEOUT, POLL_INTERVAL, begin_location, discard_location, platform_location,
    poll_location, shared_location, shared_location_precise, stop_shared_location,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::LocationError;

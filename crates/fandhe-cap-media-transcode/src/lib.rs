//! media-transcode（実行時に作った音声 1 本の AAC（m4a）への変換と出力の検証） の機能 crate（REQ-21 / TASK-21.4、Issue #1183 の手順で移行）。
//!
//! 呼び出し元は `fandhe-gallery` の画面登録（`media_transcode_effect`）と、Activity 再生成時と画面の破棄に `reset_pending_tracking` を呼ぶ
//! 登録表（`fandhe_runtime::teardown`）。Web は WebCodecs のエンジン（`web`。#1514 で `fandhe-web-dom` から移した）を、
//! 公開入口 [`begin_media_transcode`] / [`poll_media_transcode`] / [`discard_media_transcode`] と DOM 出力の画面
//! （`fandhe-web-dom` の `demo.rs` が wasm32 版の `driver::media_transcode_effect` を渡す）が使い、同じ契約（出力の m4a 検査・
//! 失敗の細分類）に通す。MP4 box の走査は
//! 動画変換 `fandhe-device::video_transcode` も使うため `fandhe-device::media_transcode` に残している。
//! 守る範囲は 0 バイト・形式違い・長さ不一致・期限切れを成功にしないことと、一時ファイルとコーデックの解放で、OS ごとの
//! 所要時間とビットレートの違い・複数プロセスは守らない。出力のバイト列と OS のエラー文はログへ出さない。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `platform_media_transcode()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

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
// 純関数（例外の `name` の写像・期限の判定）と結果の型はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
pub use driver::{
    begin_media_transcode, discard_media_transcode, platform_media_transcode, poll_media_transcode,
    reset_pending_tracking,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::MediaTranscodeError;

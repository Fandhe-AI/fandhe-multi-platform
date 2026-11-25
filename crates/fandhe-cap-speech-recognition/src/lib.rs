//! 音声認識（speech-recognition）の機能 crate（REQ-21 / TASK-21.4、Issue #1354、手順は
//! `docs/operations/capability-crate-migration.md`）。OS の音声認識で 1 回ぶんの聞き取り（上限 30 秒）を行い、認識した文字列を受け取る。
//! macOS・iOS は `SFSpeechRecognizer`（`apple/fandhe_apple_speech_recognition.m`）、Android は `SpeechRecognizer`
//! （`SpeechRecognitionHelper`）、Windows は WinRT `SpeechRecognizer` が実装する。Web は Web Speech API（`web`。#1513 で
//! `fandhe-web-dom` から移した）が下の非同期の入口と DOM 出力の画面（`fandhe-web-dom` の `demo.rs` が wasm32 版の `driver::speech_recognize_effect` を渡す）を実装する。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装（macOS・iOS は `apple`、Android は `android`、Windows は
//! `windows`、Web は `web`）を 1 つに集める。macOS・iOS・Android・Windows・Web は結果が非同期に届く pull 型の bridge（`RequestSlot`）で受け、
//! `SpeechRecognizer` トレイトを通らない（入口 [`platform_speech_recognition`] は `Unsupported` 固定の同期実装を返し、成功を偽装しない）。
//! 画面の状態型に依存しない非同期の入口は [`begin_speech_recognition`]（開始）・[`request_stop_speech_recognition`]（停止要求）・[`poll_speech_recognition`]（結果を 1 度だけ取得）・[`discard_speech_recognition`]（取り出さない要求を捨てる）。
//! 画面 effect と同じ slot を共有し、進行中は busy。公開側の未取得の結果は守り、画面側の届いた未取得の結果は公開入口の開始が捨てずに画面の受け取り待ちへ移す（画面はそのまま受け取る）。画面の状態型を参照してよいのは `driver` だけ。
//!
//! 呼び出し元は最終成果物（`fandhe-gallery`）の画面レジストリ（`speech_recognize_effect`）と、画面状態が再生成で初期化される構成の
//! `reset_pending_tracking`（Android、任意）。保留中の要求の回収（再生成の引き継ぎ・終了時の中断）は Java 側がこの crate 内で完結する。
//!
//! 守る範囲: 1 プロセス内での要求と結果の順序・嘘の成功の禁止（権限拒否・キャンセル・ライフサイクル中断・認識失敗・認識サービス不在を
//! 区別し、古い世代の結果は捨てる）・背景（`onStop`・非前景）で聞き取りを始めないこと・認識結果の文字列をログに出さないこと。
//! 守らない範囲: 連続認識・言語選択（システム言語固定）、認識サービス側のタイムアウトの個別調整、背景遷移・終了をまたいだ聞き取りの継続
//! （構成変更では聞き取りも権限ダイアログ待ちの要求も再生成後の helper が引き継ぐが、構成変更でない `onStop` では中断する）。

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
// 純関数（`onerror` のコードの写像）はホストのテストでも確かめるため `test` でもコンパイルする。ブラウザ呼び出しは wasm32 だけ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

pub use contract::*;
#[cfg(target_os = "android")]
pub use driver::reset_pending_tracking;
pub use driver::{
    begin_speech_recognition, discard_speech_recognition, platform_speech_recognition,
    poll_speech_recognition, request_stop_speech_recognition,
};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::SpeechRecognitionError;

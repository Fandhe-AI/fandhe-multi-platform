//! 機能 crate（`fandhe-cap-*`）が共有する、OS に触れない型・検証・定数・符号化を置くクレート
//! （docs/architecture/consumer-app-structure.md §8。機能 crate への移行後は共有部品だけが残る。
//! 名前は #1215 で決める）。
//!
//! 呼び出し元は機能 crate と `fandhe-web-dom`。利用者は直接依存せず、共有型は機能 crate が再公開する。
//! 依存方向は本クレート → `fandhe-core`（任意の feature `display-decode` のときだけ）の一方向で、
//! `fandhe-core` から本クレートを参照することはない（coding-rust.md の二層アーキテクチャ原則）。
#![forbid(unsafe_code)]

pub mod camera_preview_stream;
/// 方位（コンパス）。`wait_tracker` の旧パスで、再公開だけを持つ。
pub mod compass;
/// 端末・OS 情報（機種・OS 版・空き容量）。
pub mod device_info;
pub mod drag_drop;
pub mod eye_dropper;
pub mod file_picker;
pub mod http;
/// 音声 1 本の再生・一時停止・停止。
pub mod media_playback;
pub mod media_transcode;
pub mod mp4_mux;
/// base64url の共有部品（パスキー本体は機能 crate `fandhe-cap-passkey-signin`）。
pub mod passkey;
pub mod photo_library;
pub mod photo_picker;
pub mod storage;
/// 端末内翻訳（固定の原文を 1 回訳す）。
pub mod translation;
pub mod url_scheme;
/// 値が届かない時間の追跡（`WaitTracker`・`NO_READING_TIMEOUT_MS`）。ar・compass-heading・environment-sensors が共有する。
pub mod wait_tracker;
/// Wi-Fi の電源状態の判定（`radio_off`）だけ。wifi-info と wifi-connect が共有する純関数で、機能の契約は `fandhe-cap-wifi-info`
/// が持つ（consumer-app-structure.md §8）。
pub mod wifi_info;

use std::path::PathBuf;

// エラー型は共有しない（consumer-app-structure.md §8）。各モジュールが使うバリアントだけを持つ
// （`file_picker::PickError`・`storage::StorageError`・`http::UrlRejected` など）。

/// カメラ実装が返す静止画（RGBA・行優先・パディングなし）。
///
/// `rgba.len()` は常に `width * height * 4` になる契約（`fandhe-cap-camera-capture` の `DummyCamera` のテスト参照）。
#[derive(Debug, Clone)]
pub struct Image {
    /// 画像の幅（ピクセル）。
    pub width: u32,
    /// 画像の高さ（ピクセル）。
    pub height: u32,
    /// RGBA・行優先・パディングなしの生バイト列（長さは `width * height * 4`）。
    pub rgba: Vec<u8>,
}

/// `Storage` 実装がファイルを読み書きする起点ディレクトリ。
///
/// 機能 crate の effect ドライバ（`fandhe-cap-local-storage-kv` 等）が構築して `storage::FsStorage::new` へ
/// 渡す契約で、本クレート自身は Android / iOS のサンドボックスパスを知らない
/// （依存方向の一方向性を保つため、プラットフォーム固有 API はここに置かない）。
#[derive(Debug, Clone)]
pub struct DataDir(pub PathBuf);

//! iOS 向け音声再生実装。
//! 本 crate の `driver::platform_playback` の iOS 経路から呼ばれ、macOS と共用の
//! `apple`（`apple/fandhe_apple_media_playback.m`、`AVAudioPlayer`）を返す。
//! `fandhe-cap-network-status` の `ios.rs` と同様、Linux ホストの `cargo test` では共用実装が存在しないため、
//! 関数と import は iOS 限定にしている。
//!
//! # iOS 固有の挙動
//!
//! - 背景遷移・割り込み開始（通話など）で再生中なら一時停止して `Interrupted` にする。
//!   復帰しても勝手に再開しない。バックグラウンド再生はしない。
//! - `AVAudioSession` の category は変えない（既定のまま）。消音スイッチが入っていると鳴らない。
//! - `play` の直前に音声セッションを有効にする（`setActive:YES`、同期で遅いことがある）。`g_lock` の外で待ち、
//!   その間に来た同じ世代の `pause`・`stop`・中断は [`crate::contract::MediaPlayback::play`] の契約どおり後勝ち。
//! - 権限・usage description は不要。
//!
//! # 再描画（契約表 4）
//!
//! `.m` が OS コールバック（delegate・通知）で状態を変えた直後、`g_lock` を外してから
//! [`fandhe_rust_media_playback_changed`] を呼ぶ。ここで `fandhe_runtime::request_repaint` を呼び
//! 次フレームを起こす（入力が無いと egui が描画せず表示が止まるため）。
//!
//! # 守る範囲と守らない範囲（契約表 11）
//!
//! 守る: 1 プロセス内の操作順、中断を成功の終了や失敗に畳まないこと、復帰で勝手に再開しないこと。
//! 守らない: 他アプリの音声との調停（category を既定のまま変えないため、`play` の直前の `setActive:YES` が
//! 他アプリの再生を止めうる）、消音スイッチ、位置表示のポーリング間隔ぶんの遅れ。

#[cfg(target_os = "ios")]
use std::sync::Arc;

#[cfg(target_os = "ios")]
use crate::contract::MediaPlayback;

/// iOS の実装を返す。
#[cfg(target_os = "ios")]
pub(crate) fn implementation() -> Arc<dyn MediaPlayback> {
    crate::apple::implementation()
}

/// `.m` が状態を変えた直後に呼ぶ受け口。引数なし・ポインタなしで、main queue（通知）または
/// 再生スレッド（delegate）から呼ばれる。`request_repaint` は Mutex を取るだけで `dispatch_sync` は
/// しない（デッドロックしない）。panic しない。
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn fandhe_rust_media_playback_changed() {
    fandhe_runtime::request_repaint();
}

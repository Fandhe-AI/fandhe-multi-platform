//! Phase 11 の拡充ループ（親 #97、Issue #364）: ピクチャ・イン・ピクチャ（映像の小窓表示）の契約。
//! 本 crate の `driver.rs`（effect ドライバ）が [`PictureInPicture`] を
//! 呼び、各 OS 実装（macOS: AVKit の sample buffer 経路 = #364、iOS・Android・Web は後続の子）が
//! 本トレイトを実装する。小窓に出す映像は実行時に生成する単色フレーム（[`FRAME_COLORS`] を
//! [`FRAME_INTERVAL`] ごとに切り替え）で、URL・ファイルパス・バイナリ素材は受けない。
//!
//! 範囲は「小窓にする」「小窓をやめる」のみ。音声、シーク、自動開始、Document PiP、egui 画面そのものの
//! 小窓化は扱わない（Android は Activity ごと小窓になるが、それは OS の挙動）。
//!
//! # 結果の種類（契約表 6・10）
//!
//! - 成功: [`PipPhase::Active`]
//! - 「小窓をやめる」と、OS の小窓側の閉じる・戻す操作は失敗ではなく [`PipPhase::Exited`]（小窓から戻った）。
//!   開始中のキャンセル（`Starting` 中の `stop`）も失敗にせず `Exited`
//! - 非対応は `Err(Unsupported("picture_in_picture"))`。macOS 12 未満と `isPictureInPictureSupported == NO`
//!   もここに含める。成功値へ倒さない
//! - 失敗の写し方: `PictureInPictureError::Disabled` → [`PipFailure::NotPossible`]、`PermissionDenied` →
//!   [`PipFailure::NotAllowed`]、期限切れ（[`START_DEADLINE`]）はドライバが `Timeout` にして `stop` を呼ぶ
//!
//! # ライフサイクル（契約表 1）
//!
//! - macOS: 窓が背面・最小化でも小窓は続く。終了時は終了処理の登録表（`fandhe_runtime::teardown`）が `shutdown` で止めて解放する
//! - 全 OS（Web の DOM 出力を除く）: 画面（`ProxyApp`）を離れたら、画面が準備した小窓を `stop` → `shutdown` で解放し、ドライバの
//!   追跡を初期値へ戻す（`driver::release_screen`、#1731）。公開入口が準備し直した小窓は止めない
//! - iOS: 小窓中の背景遷移は正常（中断にしない）
//! - Android: 小窓に入るときの `onPause` を中断と扱わない。Activity の作り直しでは `reset_pending_tracking`
//! - Web: `pagehide` で小窓を閉じる
//!
//! # 世代（契約表 2）
//!
//! `prepare` ごとに世代を進める。OS コールバックは自分の世代を照合し、判定と更新は同じロックの内側で行う。
//! `Starting` 中に `stop` が呼ばれたら、開始の完了後に必ず止める（期限切れの後始末も同じ経路）。
//!
//! # Web（wasm32）
//!
//! Web の実装は #1517 で `fandhe-web-dom` から本 crate の `web.rs` へ移した。
//! 本トレイトは要求を同期で受けて結果を [`PictureInPicture::snapshot`] で読む形のため、Web もそのまま実装する。
//! 音声の土台は使わない。
//!
//! - 入口: `platform_picture_in_picture()` の wasm32 分岐が Web の実装を返す。実装は id だけを持ち、`<video>`・`<canvas>`・
//!   トラック・タイマー・購読・`Closure` は `web.rs` の thread_local の表に置く
//! - prepare: `document.pictureInPictureEnabled`・`<video>` の `requestPictureInPicture`・`<canvas>` の
//!   `captureStream` の 3 つを確かめ、欠ければ `Err(Unsupported)`（資源は残さない）。[`FRAME_WIDTH`] ×
//!   [`FRAME_HEIGHT`] の `<canvas>` の `captureStream` を `<video muted playsinline>` に入れて body に置き、`Preparing` で戻る。
//!   `play()` の resolve で `Ready`、reject で `Failed(Internal)`。色は [`POLL_INTERVAL`] ごとに `performance.now()` の経過から
//!   [`frame_color`] で引いて塗る（`Instant::now()`・`SystemTime::now()` は使わない）
//! - start: `Ready`・`Exited` のときだけ受け、それ以外と古い世代は `InvalidInput("picture_in_picture")`（ネイティブと同じ）。呼ばれた中で
//!   同期に `requestPictureInPicture()` を呼んで `Starting`（transient activation を保つ）。`enterpictureinpicture` か resolve で
//!   `Active`。reject は `NotAllowedError` → `Failed(NotAllowed)`、`NotSupportedError` → `Failed(Unsupported)`、それ以外 →
//!   `Failed(Internal)`
//! - stop: 自分の小窓なら `exitPictureInPicture()` を呼んで `Stopping`、`leavepictureinpicture` で `Exited`。`Starting` 中なら開始の
//!   確定後に閉じる。小窓が出ていなければすぐ `Exited`
//! - 期限: [`START_DEADLINE`] は呼び出し側が測る（ネイティブと同じ。Web では `performance.now()`）
//! - 小窓はページに 1 つ（`document.pictureInPictureElement`）なので、最後に開いた側が持つ。別の持ち主が開いたら、前の持ち主は
//!   `leavepictureinpicture` で `Exited` になる。自分の小窓かどうかは要素の一致で見る
//! - ライフサイクル: `pagehide`（bfcache を含む）で自分の小窓を閉じ、`visibilitychange` では閉じない（小窓はタブを離れても見せるため。
//!   移す前と同じ）
//! - shutdown: 自分の小窓を閉じる → タイマーを解く → 購読を外す → トラックを `stop()` → `<video>` を DOM から除く。冪等。
//!   `driver::shutdown` は公開入口の実装に加え、DOM 出力の画面の全マウントの資源も解放する（持ち主の種類を問わない）
//! - DOM 出力の画面は、同名の wasm32 版 `driver::pip_show_effect`（`fandhe_platform_web::Applier` を受け取る。1 文目で
//!   `register_teardown()` を呼ぶ）が Web の実装をマウントごとに 1 つ使い、公開入口と共有しない。マウントの破棄は `on_mount_release` で
//!   行う（`fandhe-web-dom` の `release_features` の行を消す）
//! - 例外の `message` はログへ出さない
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 プロセス内の操作順、失敗を成功値へ畳まないこと、資源の解放。
//! 守らない範囲: ポーリング間隔ぶんの表示の遅れ、画面内プレビューと OS 側の映像の色替えの時刻ずれ、
//! 小窓の位置・大きさ（OS が決める）、複数窓・複数プロセス・複数タブ、Android で小窓の間に画面が静止すること。

use std::time::Duration;

use crate::error::PictureInPictureError;

/// 小窓に出す単色フレームの RGB。[`frame_color`] がこの表を巡回する（OS 側の映像と画面内プレビューで共有）。
pub const FRAME_COLORS: [[u8; 3]; 5] = [
    [0xE5, 0x39, 0x35],
    [0xFB, 0x8C, 0x00],
    [0x43, 0xA0, 0x47],
    [0x1E, 0x88, 0xE5],
    [0x8E, 0x24, 0xAA],
];
/// 色を切り替える間隔。
pub const FRAME_INTERVAL: Duration = Duration::from_secs(1);
/// 映像の幅（ピクセル、16:9）。
pub const FRAME_WIDTH: u32 = 320;
/// 映像の高さ（ピクセル）。
pub const FRAME_HEIGHT: u32 = 180;
/// 準備・開始・終了の各遷移の期限。
pub const START_DEADLINE: Duration = Duration::from_secs(5);
/// 画面が状態を取り直す間隔。
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// 準備開始からの経過時間に対する色。`(elapsed / FRAME_INTERVAL) % 色数` で引く純関数。
pub fn frame_color(elapsed: Duration) -> [u8; 3] {
    let idx = (elapsed.as_millis() / FRAME_INTERVAL.as_millis()) as usize % FRAME_COLORS.len();
    FRAME_COLORS[idx]
}

/// 小窓の進行状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipPhase {
    /// 未準備。
    Idle,
    /// 映像源と controller を作成中（可否の確定待ち）。
    Preparing,
    /// 小窓にできる。
    Ready,
    /// 小窓への切り替え中。
    Starting,
    /// 小窓に出ている。
    Active,
    /// 小窓から戻している最中。
    Stopping,
    /// 小窓から戻った。失敗ではない。
    Exited,
    /// 失敗。
    Failed(PipFailure),
}

/// 失敗の種別。OS の生コードは持たない（security.md A09）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipFailure {
    /// 非対応。
    Unsupported,
    /// OS がいまは小窓にすることを許さない（Android の設定で無効など）。
    NotPossible,
    /// ユーザー操作の外・拒否で止められた（Web）。
    NotAllowed,
    /// それ以外。
    Internal,
}

/// 最新状態のスナップショット。`generation` は `prepare` が返した世代。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipSnapshot {
    /// 状態が属する世代。
    pub generation: u64,
    /// 進行状態。
    pub phase: PipPhase,
}

/// ピクチャ・イン・ピクチャ。
pub trait PictureInPicture: Send + Sync {
    /// 映像源と controller を作り、世代を進めて返す。前の資源を解放してから作り、失敗経路でも
    /// 作りかけを解放する。非対応は `Unsupported`。
    fn prepare(&self) -> Result<u64, PictureInPictureError>;
    /// 小窓にする。受付は `Ready` / `Exited` のときだけ。結果は非同期で、[`Self::snapshot`] で確定する。
    /// 古い世代は `InvalidInput("picture_in_picture generation")`。
    fn start(&self, generation: u64) -> Result<(), PictureInPictureError>;
    /// 小窓をやめる。`Starting` 中なら開始の完了後に必ず止める。古い世代は `InvalidInput`。
    fn stop(&self, generation: u64) -> Result<(), PictureInPictureError>;
    /// 最新状態。
    fn snapshot(&self) -> PipSnapshot;
    /// アプリ終了時の解放。冪等。
    fn shutdown(&self);
}

/// 非対応 OS 向けの実装。常に `Unsupported` を返し、成功値へは倒さない。
pub struct UnsupportedPictureInPicture;

impl PictureInPicture for UnsupportedPictureInPicture {
    fn prepare(&self) -> Result<u64, PictureInPictureError> {
        Err(PictureInPictureError::Unsupported)
    }
    fn start(&self, _generation: u64) -> Result<(), PictureInPictureError> {
        Err(PictureInPictureError::Unsupported)
    }
    fn stop(&self, _generation: u64) -> Result<(), PictureInPictureError> {
        Err(PictureInPictureError::Unsupported)
    }
    fn snapshot(&self) -> PipSnapshot {
        PipSnapshot {
            generation: 0,
            phase: PipPhase::Idle,
        }
    }
    fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_color_cycles() {
        assert_eq!(FRAME_COLORS.len(), 5);
        assert_eq!(frame_color(Duration::ZERO), FRAME_COLORS[0]);
        assert_eq!(frame_color(Duration::from_secs(1)), FRAME_COLORS[1]);
        assert_eq!(frame_color(Duration::from_millis(4900)), FRAME_COLORS[4]);
        assert_eq!(frame_color(Duration::from_secs(5)), FRAME_COLORS[0]);
    }

    #[test]
    fn unsupported_never_succeeds() {
        let p = UnsupportedPictureInPicture;
        assert!(matches!(
            p.prepare(),
            Err(PictureInPictureError::Unsupported)
        ));
        assert!(p.start(1).is_err() && p.stop(1).is_err());
        assert_eq!(p.snapshot().phase, PipPhase::Idle);
    }
}

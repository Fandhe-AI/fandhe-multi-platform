//! ロック画面・OS のメディア操作の契約（Issue #381、親 #98）。再生中の曲名と再生状態を OS の
//! 「再生中」表示（macOS はコントロールセンターとメディアキー）へ渡し、OS から来た再生・一時停止を
//! 画面へ返す橋渡し。本 crate の `driver.rs` が `audio_play` 画面
//! （media-playback）の再生・一時停止の間だけ [`NowPlaying::publish`] を呼び、OS 側の操作は
//! [`SharedOsCommand`] 経由で拾う。
//!
//! # 契約
//!
//! - `publish` の結果は 3 種類: `Ok`（OS へ渡した。Apple は結果が返らないため「表示中」とは言わない）/
//!   `Err(Unsupported("now_playing"))` / `Err(Internal | InvalidInput("now_playing"))`。権限は要らないので
//!   `PermissionDenied` は返さない
//! - OS からの一時停止・再生は失敗ではなく、画面の `Paused` / `Playing` への遷移として扱う（契約表 10）
//! - 位置は `position_ms <= duration_ms` のときだけ渡す。範囲外は変換の前に `None` へ落とす（[`NowPlayingInfo::new`]）
//! - `publish` は更新でも新しい番号を返す。番号は使い回さない。画面の片付けは [`NowPlaying::clear_if`] で自分の番号だけを取り下げる
//!   （共通の決まりは `docs/architecture/capability-crate-contract.md` 3.5 節）
//! - `clear_if` / `clear` / `shutdown` は冪等。登録したコマンドの解除と表示の取り下げを済ませてから戻る
//! - 曲名・位置・OS の生エラーをログへ出さない
//!
//! # 並行経路の集約（契約表 11）
//!
//! 受け口 [`SharedOsCommand`] は利用者（画面・公開入口の呼び出し側）ごとに作り、`publish` に渡す。OS 側のコールバック
//! （macOS の main queue、Android の main Looper、Windows の SMTC のスレッド）は、届いた時点で開いている受け口へ置くだけで、
//! 画面の状態には触れない。利用者は [`SharedOsCommand::take`] で取り出す。
//! 受け口の開け閉めは OS 実装が番号を変えるのと一度に行う。閉じると保留中の操作も捨てるので、古い操作で再開しない。
//!
//! # Web（wasm32）
//!
//! Web の実装は #1517 で `fandhe-web-dom` から本 crate の `web.rs` へ移した。
//! 本トレイトは同期で渡して OS の操作を [`SharedOsCommand`] から読む形のため、Web もそのまま実装する。
//!
//! - 入口: `platform_now_playing_controls()` の wasm32 分岐が Web の実装を返す。実装は JS の値を持たず、登録した handler の
//!   `Closure` は `web.rs` の thread_local に置く
//! - publish: `navigator.mediaSession` か `MediaMetadata` が無ければ `Err(Unsupported)`。[`DEMO_TITLE`] の `MediaMetadata` と
//!   `playbackState`（`playing` / `paused`）を渡し、`play`・`pause` の action handler を登録する。途中で例外が出たら表示を消して
//!   `Err(Internal)`（前の表示も残らない）。`Ok` はブラウザへ渡しただけを表し、表示されたとは言わない。位置（`setPositionState`）は渡さない
//! - handler: `document.hidden` の間に届いた操作は捨てる（移す前と同じ）。それ以外は受け口へ置き、置けたら利用者の画面を起こす
//!   （公開入口は `fandhe_runtime::request_repaint()`）
//! - clear: `metadata` を外して `playbackState` を `none` にする。action handler は `null` にせず残す（`null` にするとブラウザの
//!   既定動作がページの `<audio>` を直接動かすため）。handler を外すのは shutdown と、最後に publish したマウントの破棄
//! - DOM 出力の画面は、同名の wasm32 版 `driver::sync_audio_play`（`fandhe_platform_web::Applier` を受け取る）がマウントごとの
//!   [`SharedOsCommand`] を使う。`Loading` の間は操作を残すことは移す前と同じ
//! - 曲名・例外の `message` はログへ出さない
//!
//! # 守る範囲と守らない範囲
//!
//! 守る: 1 プロセス内の順序、停止を確定した後の古い操作で再開しないこと、嘘の成功を出さないこと、
//! 登録の解放。
//! 守らない: ポーリング間隔ぶんの反映の遅れ、macOS で窓を最小化している間の遅れ、PiP との
//! `AVAudioSession` の取り合い、複数タブ・複数プロセス、`publish` と同じフレームに届いた操作の取りこぼし。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::error::NowPlayingControlsError;

/// OS の「再生中」に出す曲名（SSOT）。Apple には FFI の引数で渡す。
pub const DEMO_TITLE: &str = "Fandhe のサンプル音声";

/// OS から届く操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsMediaCommand {
    /// 再生。
    Play,
    /// 一時停止。
    Pause,
    /// 再生と一時停止の切り替え（メディアキー）。
    Toggle,
}

/// OS へ渡す「いまの再生」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NowPlayingInfo {
    /// 再生中なら true、一時停止中なら false。
    pub playing: bool,
    /// 再生位置（ミリ秒）。取れなければ `None`。
    pub position_ms: Option<u64>,
    /// 長さ（ミリ秒）。取れなければ `None`。
    pub duration_ms: Option<u64>,
}

impl NowPlayingInfo {
    /// 位置が長さを超えるなど矛盾する値は `None` に落として作る。OS の値へ変換する前にここを通す。
    pub fn new(playing: bool, position_ms: Option<u64>, duration_ms: Option<u64>) -> Self {
        let position_ms = match (position_ms, duration_ms) {
            (Some(p), Some(d)) if p > d => None,
            (p, _) => p,
        };
        Self {
            playing,
            position_ms,
            duration_ms,
        }
    }
}

/// OS のメディア操作 UI への橋渡し（モジュール doc の「契約」節）。UI スレッドから同期で呼ばれ、すぐ戻ること。
pub trait NowPlaying: Send + Sync {
    /// 曲名（[`DEMO_TITLE`]）と再生状態を OS へ渡し、OS 側の再生・一時停止を `commands` で受け付ける。
    /// - 戻り値: この表示の番号（[`clear_if`](Self::clear_if) に渡す）。更新でも新しい番号になる
    /// - 失敗: 前の番号の表示が残ることがある。要らなければ `clear_if` で取り下げる
    fn publish(
        &self,
        info: NowPlayingInfo,
        commands: &SharedOsCommand,
    ) -> Result<u64, NowPlayingControlsError>;
    /// `number` の表示がまだ出ているときだけ取り下げ、受け口を閉じる。ほかの `publish` が出した表示には触れない。
    fn clear_if(&self, number: u64);
    /// 誰が出したかによらず、今の表示を取り下げて受け口を閉じる（冪等）。
    fn clear(&self);
    /// アプリ終了時の後片付け（冪等）。
    fn shutdown(&self);
}

/// 非対応 OS・未実装 OS の dispatch 先。ダミーの成功実装へは倒さない。
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedNowPlaying;

impl NowPlaying for UnsupportedNowPlaying {
    fn publish(
        &self,
        _info: NowPlayingInfo,
        _commands: &SharedOsCommand,
    ) -> Result<u64, NowPlayingControlsError> {
        Err(NowPlayingControlsError::Unsupported)
    }
    fn clear_if(&self, _number: u64) {}
    fn clear(&self) {}
    fn shutdown(&self) {}
}

#[derive(Debug, Default)]
struct Inner {
    armed: bool,
    pending: VecDeque<OsMediaCommand>,
    lost: Option<u64>,
}

/// 保留できる操作の上限。再開の確定待ちが長引いても無限に溜めない。
const MAX_PENDING: usize = 64;

/// OS から来た操作の受け口。利用者ごとに作って [`NowPlaying::publish`] に渡し、[`take`](Self::take) で取り出す。
/// [`arm`](Self::arm)・[`disarm`](Self::disarm)・[`mark_lost`](Self::mark_lost)・[`push`](Self::push) は
/// [`NowPlaying`] の実装が呼ぶ。
#[derive(Debug, Clone, Default)]
pub struct SharedOsCommand {
    inner: Arc<Mutex<Inner>>,
}

impl SharedOsCommand {
    /// 未 arm（操作を受け付けない）で作る。
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 操作の受付を始める。
    pub fn arm(&self) {
        self.lock().armed = true;
    }

    /// 受付を止め、保留中の操作も捨てる。
    pub fn disarm(&self) {
        let mut g = self.lock();
        g.armed = false;
        g.pending.clear();
    }

    /// `number` の表示を OS が失った。受付を止め、番号を残す。
    pub fn mark_lost(&self, number: u64) {
        self.disarm();
        self.lock().lost = Some(number);
    }

    /// OS が最後に失った表示の番号。[`NowPlaying::publish`] が返した番号と同じなら、その表示はもう出ていない。
    pub fn lost(&self) -> Option<u64> {
        self.lock().lost
    }

    /// 同じ受け口（`clone` を含む）か。
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// armed で、かつ保留の上限内のときだけ到着順（FIFO）で保留する。戻り値は保留したかどうか。
    /// 上限で捨てた分は false を返す（OS へ成功を返さない。上書きはしない）。
    pub fn push(&self, cmd: OsMediaCommand) -> bool {
        let mut g = self.lock();
        if g.armed && g.pending.len() < MAX_PENDING {
            g.pending.push_back(cmd);
            true
        } else {
            false
        }
    }

    /// 保留中の操作を古い順に 1 件取り出す。呼び出し側は空になるまで繰り返す。
    pub fn take(&self) -> Option<OsMediaCommand> {
        self.lock().pending.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_before_arm_is_dropped() {
        let c = SharedOsCommand::new();
        assert!(!c.push(OsMediaCommand::Play));
        assert_eq!(c.take(), None);
    }

    #[test]
    fn pushes_are_fifo() {
        let c = SharedOsCommand::new();
        c.arm();
        assert!(c.push(OsMediaCommand::Play));
        assert!(c.push(OsMediaCommand::Pause));
        assert_eq!(c.take(), Some(OsMediaCommand::Play));
        assert_eq!(c.take(), Some(OsMediaCommand::Pause));
        assert_eq!(c.take(), None);
    }

    #[test]
    fn push_over_limit_returns_false() {
        let c = SharedOsCommand::new();
        c.arm();
        for _ in 0..MAX_PENDING {
            assert!(c.push(OsMediaCommand::Toggle));
        }
        assert!(!c.push(OsMediaCommand::Toggle));
    }

    #[test]
    fn two_toggles_both_kept() {
        let c = SharedOsCommand::new();
        c.arm();
        c.push(OsMediaCommand::Toggle);
        c.push(OsMediaCommand::Toggle);
        assert_eq!(c.take(), Some(OsMediaCommand::Toggle));
        assert_eq!(c.take(), Some(OsMediaCommand::Toggle));
        assert_eq!(c.take(), None);
    }

    #[test]
    fn disarm_drops_pending_and_rejects_later_pushes() {
        let c = SharedOsCommand::new();
        c.arm();
        c.push(OsMediaCommand::Play);
        c.disarm();
        assert_eq!(c.take(), None);
        assert!(!c.push(OsMediaCommand::Toggle));
        assert_eq!(c.take(), None);
    }

    #[test]
    fn clone_shares_state() {
        let a = SharedOsCommand::new();
        let b = a.clone();
        a.arm();
        assert!(b.push(OsMediaCommand::Toggle));
        assert_eq!(a.take(), Some(OsMediaCommand::Toggle));
    }

    #[test]
    fn unsupported_publish_is_not_success() {
        let r = UnsupportedNowPlaying.publish(
            NowPlayingInfo::new(true, None, None),
            &SharedOsCommand::new(),
        );
        assert!(matches!(r, Err(NowPlayingControlsError::Unsupported)));
    }

    #[test]
    fn out_of_range_position_is_dropped() {
        assert_eq!(
            NowPlayingInfo::new(true, Some(10), Some(5)).position_ms,
            None
        );
        assert_eq!(
            NowPlayingInfo::new(true, Some(5), Some(5)).position_ms,
            Some(5)
        );
        assert_eq!(
            NowPlayingInfo::new(true, Some(5), None).position_ms,
            Some(5)
        );
    }
}

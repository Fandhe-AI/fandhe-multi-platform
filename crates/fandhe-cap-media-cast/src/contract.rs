//! Phase 11 の拡充ループ（親 #99、Issue #386）: 外部機器への再生（AirPlay・Cast 等）の契約。
//! 機能 crate の `driver.rs`（effect ドライバ）が [`MediaCast`] を呼び、
//! 各 OS 実装（macOS: AVKit `AVRoutePickerView` + `AVAudioPlayer` = #386、iOS・Windows・Web は後続の子）が
//! 本トレイトを実装する。送る音は `fandhe_device::media_playback::demo_wav` の実行時生成 WAV で、
//! URL・ファイルパスは受けない。出力先の選択 UI は OS のものを使い、アプリは作らない。
//!
//! 範囲は「ループ再生」「出力先を選ぶ UI を出す」「選ばれた出力先の名前（OS が教えるときだけ）と接続状態」。
//! 画面ミラーリング・動画・シーク・アプリからの切断・Cast SDK・Presentation API は扱わない。
//! Android は Cast SDK が GMS 前提のため保留（`UnsupportedMediaCast` に入る）。
//!
//! # 結果の種類（契約表 6・10）
//!
//! - 成功: [`CastPlayback::Playing`]。「外部で再生中」([`RouteState::Connected`]) は OS が通知したときだけ出す。
//!   macOS で読めなければ [`RouteState::NotReported`]（接続中とは言わない）
//! - キャンセル: ピッカーを閉じた・Web の `NotAllowedError` などは失敗にせず、元の経路へ戻す
//!   （[`RouteState::Choosing`] → [`RouteState::Local`] 等）。再生の停止も失敗ではなく [`CastPlayback::Stopped`]
//! - 失敗: [`CastFailure`]。非対応は `Err(Unsupported("media_cast"))`。成功値へ倒さない。
//!   OS の生コードは持たない（security.md A09）
//!
//! # ライフサイクル（契約表 1）
//!
//! - macOS: 窓が背面・最小化でも続ける。終了時は終了処理の登録表（`fandhe_runtime::teardown`）から [`MediaCast::release`] を呼ぶ
//! - iOS: 背景遷移で止めて [`CastPlayback::Interrupted`] にする
//! - Web: `pagehide` で [`CastPlayback::Interrupted`] にする
//!
//! # 世代（契約表 2）
//!
//! `prepare` ごとに世代を進める。OS のイベントは自分の世代を照合し、判定と更新は同じロックの内側で行う。
//! 古い世代の `play` / `stop` / `show_picker` は `InvalidInput("media_cast generation")`。
//!
//! # 期限（契約表 3）
//!
//! 期限は単調時計で測る。準備・再生・停止は [`START_DEADLINE`]、[`RouteState::Connecting`] は
//! [`CONNECT_DEADLINE`]（Windows・Web が使う）。期限後に届いた `Connected` は成功にしない。
//! [`RouteState::Choosing`] は利用者が操作している間なので期限を付けない。
//!
//! # 出力先の名前
//!
//! 画面にだけ出す（ログ・保存・ID の取得はしない）。OS が返した文字列は
//! `fandhe_device::device_info::clean_text` を通す。
//!
//! # Web（wasm32）
//!
//! Web の実装は #1517 で `fandhe-web-dom` から本 crate の `web.rs` へ移した。
//! 本トレイトは要求を同期で受けて結果を [`MediaCast::snapshot`] で読む形のため、Web もそのまま実装する（[`PickerKind::App`]）。
//!
//! - 入口: `platform_media_cast()` の wasm32 分岐が Web の実装を返す。実装は id だけを持ち、`<audio>`・blob URL・購読・`Closure` は
//!   `web.rs` の thread_local の表に置く
//! - prepare: 0 バイトと 16 MiB 超（Windows と同じ上限）は `InvalidInput`。前の世代を解放してから、`fandhe_platform_web` の音声の
//!   土台で `<audio loop>` を body 直下へ不可視で置く（移す前と同じ）。`remote` か `remote.prompt` が無ければ
//!   作りかけを残さず `Err(Unsupported)`。準備できたら `Ready`、経路は `remote.state` から
//! - play: 古い世代は `InvalidInput("media_cast generation")`（stop・show_picker も同じ）。呼ばれた中で同期に `play()` を呼ぶ
//!   （transient activation を保つ）。resolve → `Playing`、reject は土台の分類から `NotAllowedError` → `Failed(Blocked)`、
//!   `AbortError` → `Stopped`、それ以外 → `Failed(Os)`。要素の `error` → `Failed(Os)`、確定後の `pause` → `Stopped`
//! - show_picker: 呼ばれた中で同期に `remote.prompt()` を呼んで `Choosing` にする。前の prompt が保留中なら出し直さず `Ok`。
//!   reject は `NotAllowedError` → キャンセル（元の経路へ戻す）、`NotFoundError` → `NoDevices`、`NotSupportedError` →
//!   `Failed(SourceNotSupported)`（移す前の写像と同じ）
//! - 経路: `remote` の `connecting` → `Connecting`、`connect` → `Connected { name: None }`（ブラウザは名前を教えない）、
//!   `disconnect` → `Disconnected`、それ以外 → `Local`
//! - 期限: [`START_DEADLINE`]・[`CONNECT_DEADLINE`] は呼び出し側が測る（ネイティブと同じ）。Web では `performance.now()` で測り、
//!   `Instant::now()`・`SystemTime::now()` は使わない
//! - ライフサイクル: `pagehide`（bfcache を含む）で止めて `Interrupted` にし、戻っても再開しない。`visibilitychange` では止めない
//!   （タブを切り替えても外部機器での再生が続くのが正しい。移す前と同じ）
//! - release: 購読を外す → `disableRemotePlayback` を立てる → 土台の drop（`pause()` → `src` を外す → DOM から除く → revoke）。冪等
//! - shutdown: 公開入口の実装に加え、DOM 出力の画面の全マウントの資源も解放する（持ち主の種類を問わない）
//! - DOM 出力の画面は、同名の wasm32 版 `driver::cast_show_effect`（`fandhe_platform_web::Applier` を受け取る。1 文目で
//!   `register_teardown()` を呼ぶ）が Web の実装をマウントごとに 1 つ使い、公開入口と共有しない。期限のタイマーは release の前に解く。
//!   マウントの破棄は `on_mount_release` で行う（`fandhe-web-dom` の `release_features` の行を消す）
//! - 例外の `message` はログへ出さない
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 プロセス内の操作順、失敗を成功値へ畳まないこと、資源の解放、古い世代の通知を捨てること。
//! 守らない: 他画面との `AVAudioSession` の同時利用、OS の UI で切り替えた反映がポーリング間隔
//! （[`POLL_INTERVAL`]）ぶん遅れること、複数窓・複数プロセス・複数タブ、受信機側の品質や遅延。

use std::sync::Arc;
use std::time::Duration;

use crate::error::MediaCastError;

/// 準備・再生・停止の各遷移の期限。
pub const START_DEADLINE: Duration = Duration::from_secs(5);
/// [`RouteState::Connecting`] の期限（Windows・Web）。
pub const CONNECT_DEADLINE: Duration = Duration::from_secs(15);
/// 画面が状態を取り直す間隔。
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// 再生の進行状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastPlayback {
    /// 未準備。
    Idle,
    /// 準備済み（再生できる）。
    Ready,
    /// 再生中。
    Playing,
    /// 停止した。失敗ではない。
    Stopped,
    /// 背景遷移・`pagehide` で止まった。失敗ではない。
    Interrupted,
    /// 失敗。
    Failed(CastFailure),
}

/// 出力先の経路の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteState {
    /// この端末で鳴らしている。
    Local,
    /// 出力先を選んでいる（OS のピッカーが開いている）。
    Choosing,
    /// 接続中（Windows・Web）。
    Connecting,
    /// 外部機器へ出ている。名前は OS が教えたときだけ `Some`（`fandhe_device::device_info::clean_text` 済み）。
    Connected {
        /// 出力先の名前。
        name: Option<String>,
    },
    /// 外部機器から外れた。
    Disconnected,
    /// 出力先が見つからない。
    NoDevices,
    /// 経路の状態を OS から読めない（接続中とは言わない）。
    NotReported,
}

/// 失敗の種別。OS の生コードは持たない（security.md A09）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastFailure {
    /// 非対応。
    Unsupported,
    /// ユーザー操作の外・拒否・OS の制限で止められた。
    Blocked,
    /// この音源は送れない。
    SourceNotSupported,
    /// OS の失敗。
    Os,
    /// 期限切れ。
    Timeout,
    /// それ以外。
    Internal,
}

/// 出力先の選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    /// OS のボタンを画面に重ねる（Apple）。アプリからは開かない。
    Native,
    /// アプリのボタンからピッカーを出す（Windows・Web）。
    App,
}

/// 最新状態のスナップショット。`generation` は `prepare` が返した世代。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastSnapshot {
    /// 状態が属する世代。
    pub generation: u64,
    /// 再生の状態。
    pub playback: CastPlayback,
    /// 出力先の経路。
    pub route: RouteState,
    /// 出力先の選び方。
    pub picker: PickerKind,
}

/// 外部機器への再生。
pub trait MediaCast: Send + Sync {
    /// 音源（WAV）を受けて資源を作り、世代を進めて返す。前の資源を解放してから作り、失敗経路でも
    /// 作りかけを解放する。0 バイトは `InvalidInput("media_cast wav")`。非対応は `Unsupported`。
    fn prepare(&self, wav: Arc<[u8]>) -> Result<u64, MediaCastError>;
    /// ループ再生を始める。結果は非同期で、[`Self::snapshot`] で確定する。古い世代は `InvalidInput`。
    fn play(&self, generation: u64) -> Result<(), MediaCastError>;
    /// 再生を止める。再生中でなければ何もしない。古い世代は `InvalidInput`。
    fn stop(&self, generation: u64) -> Result<(), MediaCastError>;
    /// 出力先のピッカーを出す。[`PickerKind::Native`] の実装は `Unsupported`（OS のボタンから選ぶ）。
    fn show_picker(&self, generation: u64) -> Result<(), MediaCastError>;
    /// 最新状態。
    fn snapshot(&self) -> CastSnapshot;
    /// 資源の解放。冪等。失敗経路・期限切れ・アプリ終了のすべてで呼ぶ。
    fn release(&self);
}

/// 非対応 OS 向けの実装。常に `Unsupported` を返し、成功値へは倒さない。
pub struct UnsupportedMediaCast;

impl MediaCast for UnsupportedMediaCast {
    fn prepare(&self, _wav: Arc<[u8]>) -> Result<u64, MediaCastError> {
        Err(MediaCastError::Unsupported)
    }
    fn play(&self, _generation: u64) -> Result<(), MediaCastError> {
        Err(MediaCastError::Unsupported)
    }
    fn stop(&self, _generation: u64) -> Result<(), MediaCastError> {
        Err(MediaCastError::Unsupported)
    }
    fn show_picker(&self, _generation: u64) -> Result<(), MediaCastError> {
        Err(MediaCastError::Unsupported)
    }
    fn snapshot(&self) -> CastSnapshot {
        CastSnapshot {
            generation: 0,
            playback: CastPlayback::Idle,
            route: RouteState::Local,
            picker: PickerKind::App,
        }
    }
    fn release(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_never_succeeds() {
        let c = UnsupportedMediaCast;
        let wav: Arc<[u8]> = Arc::from(vec![1u8]);
        assert!(matches!(c.prepare(wav), Err(MediaCastError::Unsupported)));
        assert!(c.play(1).is_err() && c.stop(1).is_err() && c.show_picker(1).is_err());
        let s = c.snapshot();
        assert_eq!(s.playback, CastPlayback::Idle);
        assert_eq!(s.route, RouteState::Local);
        c.release();
    }
}

//! Phase 11 の拡充ループ（親 #1135、Issue #1335）: 画面の録画・キャプチャの抽象と契約。
//!
//! 録画の開始・停止（macOS の ScreenCaptureKit、iOS の ReplayKit、Android の
//! MediaProjection、Windows の Graphics.Capture + MediaTranscoder、Web の
//! getDisplayMedia）はいずれも OS 側の同意 UI と完了が非同期に届くため、`mic_record` と同じ pull 型で扱う。
//! 本 crate の `driver.rs` の `RequestSlot` /
//! `poll_and_finish` が `fandhe_core::screens::screen_capture` の状態機械へ直接書き戻し、
//! 本トレイトは「依頼の受理だけを返すエンジン契約」としてのみ存在する。
//!
//! # 結果の三値（契約表 10）
//!
//! - 成功: 明示停止・期限（10 秒）による自動停止・OS や利用者が OS 側 UI で止めた場合。
//!   macOS は書き出し完了通知（`recordingOutputDidFinishRecording:`）を受けた場合のみ成功
//!   （失敗通知・完了待ちタイムアウトはファイルサイズによらず失敗）。0 バイトは失敗（[`build_capture_result`]）
//! - キャンセル: 同意 UI を閉じた・拒否した（`ScreenCaptureError::Cancelled`）。失敗として見せない
//! - 失敗: 権限拒否（`PermissionDenied`）、0 バイト、エンコード失敗、ライフサイクル破棄
//!   （`Internal("screen_capture interrupted")`）、API が無い（`Unsupported`）
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 プロセス・1 画面内の順序、first-wins（結果は 1 回きり、古い世代は捨てる）、
//! 0 バイトを成功にしない、一時ファイルとネイティブハンドルの全経路解放、同意の毎回取得、
//! 映像の内容・ファイルパスをログへ出さない。
//!
//! 守らない: 映像の中身、OS 同意 UI の見た目と再確認頻度、TCC の許可主体が起動元の
//! ターミナルに付くこと、複数タブ・複数プロセス、プロセス死、端末別エンコーダ制約、
//! iOS の背景遷移で書き出し済みの分。
//!
//! 映像のバイト列は Rust 側へ読み込まない。OS が書いた一時ファイルの長さ（Web は
//! `Blob.size`）だけを [`build_capture_result`] へ渡す。上限は設けない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1513）の契約。移すまで wasm32 は `Unsupported`。
//! 本トレイトはもともと「依頼の受理だけを返す」形なので、Web も [`ScreenCapturer`] のエンジンとして実装し、`platform_screen_capture()`
//! に wasm32 の分岐を足す（結果は `driver` の slot へ届ける）。
//!
//! - 入口: ネイティブと同じ `begin_capture(max_duration)` / `poll_capture(id)` / `abandon_capture(id)` と、止める
//!   `platform_screen_capture().stop(id)` に wasm32 の分岐を足す（新しい名前は足さない）
//! - 画面共有のストリームと録画器は、ネイティブと同じく 1 つだけ持つ。公開入口と画面（DOM 出力の `screen_capture`。マウントごと）は `driver`
//!   の slot 1 つを `SCREEN_OWNER` / `PUBLIC_OWNER` で共有し、進行中・未取得の要求があれば他方は busy で断る（`begin_parking`、
//!   `consumer-app-structure.md` 8.2 節）。ストリーム・`MediaRecorder`・タイマーは slot の要求 1 件に結びつけて Web のエンジンが持ち、
//!   作る・止める・捨てるのはエンジンだけ。入口とマウントは資源を持たない。マウント同士・公開入口とは同時に 1 つ
//! - begin: busy → `Err(Internal("busy"))`（ネイティブと同じ）。`max_duration` は 1 ms 未満を `Err(InvalidInput)` にし、10 秒
//!   （`MAX_CAPTURE_MS`）で丸める（`setTimeout` の桁あふれを防ぐ。ネイティブは丸めない）。secure context でない・
//!   `navigator.mediaDevices.getDisplayMedia` か `MediaRecorder` が無い → `Err(Unsupported)`。`getDisplayMedia({ video: true })` は
//!   ブラウザが利用者の操作の直後（transient activation）を求めるため、`start` の中で同期に呼ぶ。同期例外 →
//!   `Err(Internal("screen_capture start"))`。どれも結果は届かず、slot を空ける
//! - 同意と開始: reject は `NotAllowedError`・`PermissionDeniedError` → `Err(Cancelled)`（共有の選択を閉じた・拒否した。ブラウザは
//!   利用者のキャンセルとシステムの拒否を区別しない）、`InvalidStateError` → `Err(Internal("screen_capture needs gesture"))`
//!   （操作の直後でない）、`NotSupportedError`・`TypeError` → `Err(Unsupported)`、それ以外 → `Err(Internal("screen_capture"))`。
//!   resolve したら `MediaRecorder` を作って `start()` し、`max_duration` の `setTimeout` で止める
//! - 結果（成功）: `stop(id)`・期限・利用者がブラウザの「共有を停止」を押した（映像トラックの `ended`）のどれで止まっても、`onstop` で
//!   集めた `Blob` の `size` と mime と長さを [`build_capture_result`] に通す（0 バイトは失敗）。長さは `start()` の直前からの単調時計
//!   `performance.now()` で測る（`Instant::now()` は wasm32 で panic する）。映像の中身は読まない
//! - `stop(id)`: 録画中なら `MediaRecorder.stop()`。共有の選択中なら印を付け、ストリームが届いたら録画せずにトラックを止めて
//!   `Err(Cancelled)` で確定する。id が進行中と一致しなければ何もしない
//! - `abandon_capture`: ネイティブと同じく届いた結果を捨てるだけ（録画中は `stop(id)` で止めてから捨てる）。共有の選択はページから
//!   閉じられないため、選択中に止めた要求は応答が届いて確定するまで busy のまま
//! - `pagehide` で録画中・選択中の要求を止め（`Blob` は集めない）、`Err(Internal("screen_capture interrupted"))`（ネイティブの中断と同じ）
//!   で確定する。`pageshow` で戻っても再開しない。裏に回っただけ（`visibilitychange` で hidden）では止めない（画面共有は裏のタブでも
//!   続き、期限で止まる）。リスナーは初回の begin・effect で登録し、ページの寿命まで持つ
//! - 資源: 成功・失敗・キャンセル・`pagehide`・マウントの破棄のすべての経路で、トラックを止め（ブラウザの共有中の表示が消える）、
//!   録画器と `ended` のハンドラとタイマーを外す。画面のマウントの破棄は、そのマウントの要求だけを止めて捨てる
//!   （`fandhe_platform_web::on_mount_release`。公開入口の要求には触れない）。ページ終了時の後片付けはブラウザに任せる
//! - 映像・共有した画面やタブの名前・例外の `message` はログへ出さない

use std::time::Duration;

use crate::error::ScreenCaptureError;

/// 録画結果。本番経路は必ず [`build_capture_result`] を通す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureResult {
    /// 映像のバイト数（中身は保持しない）。
    pub size_bytes: u64,
    /// MIME タイプ（例: `"video/mp4"`）。
    pub mime: String,
    /// 録画時間（ミリ秒）。
    pub duration_ms: u64,
}

/// [`CaptureResult`] の不変条件（0 バイト・0 ミリ秒を成功にしない）の SSOT。
/// 各 OS 実装はネイティブから受け取った値を必ずここへ通す。
pub fn build_capture_result(
    size_bytes: u64,
    mime: String,
    duration_ms: u64,
) -> Result<CaptureResult, ScreenCaptureError> {
    if size_bytes == 0 {
        return Err(ScreenCaptureError::InvalidInput);
    }
    if duration_ms == 0 {
        return Err(ScreenCaptureError::InvalidInput);
    }
    Ok(CaptureResult {
        size_bytes,
        mime,
        duration_ms,
    })
}

/// 画面録画エンジンの契約。`Ok` は「依頼を受理した」ことだけを意味し、結果は後から
/// bridge へ 1 回だけ届く。画面の effect と公開入口（`begin_capture`）は 1 つの slot を共有し、
/// 併用時は先行の進行中、および公開側が `poll_capture` で取り出す前の結果を置き換えず後続を拒否する（画面側には「処理中」の失敗を表示する）。
pub trait ScreenCapturer: Send + Sync {
    /// 録画を依頼する。`max_duration` で実装側が自動停止する。
    fn start(&self, request_id: u64, max_duration: Duration) -> Result<(), ScreenCaptureError>;
    /// 停止を依頼する。`request_id` が進行中と一致しなければ無視される。
    fn stop(&self, request_id: u64) -> Result<(), ScreenCaptureError>;
}

/// 対応不可の環境（Linux 等）。常に `Unsupported("screen_capture")`。
pub struct UnsupportedScreenCapturer;

impl ScreenCapturer for UnsupportedScreenCapturer {
    fn start(&self, _request_id: u64, _max_duration: Duration) -> Result<(), ScreenCaptureError> {
        Err(ScreenCaptureError::Unsupported)
    }

    fn stop(&self, _request_id: u64) -> Result<(), ScreenCaptureError> {
        Err(ScreenCaptureError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_bytes_and_zero_duration() {
        assert!(matches!(
            build_capture_result(0, "video/mp4".into(), 1_000),
            Err(ScreenCaptureError::InvalidInput)
        ));
        assert!(matches!(
            build_capture_result(10, "video/mp4".into(), 0),
            Err(ScreenCaptureError::InvalidInput)
        ));
    }

    #[test]
    fn accepts_valid_input() {
        let r = build_capture_result(10, "video/mp4".into(), 1_500).unwrap();
        assert_eq!((r.size_bytes, r.duration_ms), (10, 1_500));
    }

    #[test]
    fn unsupported_capturer_returns_unsupported() {
        let c = UnsupportedScreenCapturer;
        assert!(matches!(
            c.start(1, Duration::from_secs(1)),
            Err(ScreenCaptureError::Unsupported)
        ));
        assert!(matches!(c.stop(1), Err(ScreenCaptureError::Unsupported)));
    }
}

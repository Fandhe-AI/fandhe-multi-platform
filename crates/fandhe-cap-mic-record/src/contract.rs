//! Phase 11 の拡充ループ（親 #953、Issue #954・#956）: マイク録音の抽象。
//!
//! `biometric_auth`/`share` と同じ理由（OS 側の権限確認・録音完了がいずれも
//! コールバック型で非同期に届く）で、iOS/macOS（実装済み）は本トレイトを
//! **通らず**、`fandhe_core::screens::mic_record`（端末依存ゼロの状態機械）へ
//! 本 crate の `driver` の `RequestSlot`/`poll_and_finish`（pull 型 bridge）から
//! 直接書き戻す（`fandhe-cap-biometric-auth` の `contract.rs` モジュール doc の「本トレイトを通らない」記述と
//! 同じ判断）。Windows は同一フレーム内で `start`→`stop` を呼び切る同期呼び出しが
//! 録音時間 0 ms を生み必ず失敗するため（`windows.rs`
//! の モジュール doc 参照）、本トレイトはセッション管理を持たない
//! 「OS 呼び出しのエンジン」としてのみ実装され、駆動（ワーカースレッド・期限タイマ・
//! 停止合図）は本 crate の `windows::present`/
//! `request_stop` が担う。本トレイトは対応不可プラットフォーム（Linux、現時点の
//! Android/Web。Web は下の「Web（wasm32）」節のとおり移した後も同期の入口ではこれを返す）向けの
//! [`UnsupportedMicRecorder`] と、将来 Android が同期実装を持つ場合の受け皿として存在する。
//!
//! [`Recording`] の不変条件（0 バイト禁止・`duration_ms == 0` 禁止・
//! [`MAX_RECORDING_BYTES`] 超過禁止）は [`build_recording`] に一本化する（呼び出し元
//! ごとに同じ検証を書き直さない SSOT、`camera::MAX_IMAGE_BYTES`/`file_picker::
//! MAX_FILE_BYTES` と同型の方針）。macOS 実装（`apple.rs`）もネイティブから受け取ったバイト列を必ずここへ通す。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1513）の契約。移すまで wasm32 は `Unsupported`。
//! `getUserMedia`（許可ダイアログを含む）・`MediaRecorder` の停止・`Blob.arrayBuffer()` はどれも非同期で、[`MicRecorder::stop`] の
//! 同期の戻り値では返せない。そのため同期の `platform_mic_record()` は wasm32 でも [`UnsupportedMicRecorder`]。
//!
//! - 入口: ネイティブと同じ `begin_mic_record(max_duration)` / `request_stop_mic_record(id)` / `poll_mic_record(id)` /
//!   `discard_mic_record(id)` に wasm32 の分岐を足す（新しい名前は足さない）。結果は [`Recording`]（バイト列を含む）
//! - マイクのストリームと録音器は、ネイティブと同じく 1 つだけ持つ。公開入口と画面（DOM 出力の `mic_record`。マウントごと）は `driver` の
//!   slot 1 つを共有し、進行中・未取得の要求があれば他方は busy で断る（`consumer-app-structure.md` 8.2 節の既定）。ストリーム・
//!   `MediaRecorder`・タイマーは slot の要求 1 件に結びつけて持ち、作る・止める・捨てるのは slot の持ち主の経路だけ。入口とマウントは
//!   資源を持たない。1 つのマウントの挙動は移す前と同じで、マウント同士・公開入口とは同時に 1 つ（後から始めた側は処理中の失敗。ネイティブの画面と同じ）
//! - begin: `max_duration` はネイティブと同じく検証して丸める（1 ms 未満は `Err(InvalidInput)`、上限 30 秒）。busy → `Err(Internal("mic_record busy"))`。
//!   secure context でない・`navigator.mediaDevices.getUserMedia` か `MediaRecorder` が無い → `Err(Unsupported)`。`getUserMedia({ audio: true })`
//!   は begin の中で同期に呼び、同期例外 → `Err(Internal("mic_record start"))`。どれも結果は届かず、slot を空ける
//! - 許可と開始: `getUserMedia` の reject は `NotAllowedError`・`PermissionDeniedError` → `Err(PermissionDenied)`、`NotFoundError`・
//!   `OverconstrainedError`・`NotSupportedError`・`SecurityError` → `Err(Unsupported)`、それ以外 → `Err(Internal("mic_record"))`。
//!   resolve したら `MediaRecorder` を作って `start()` し、`max_duration` の `setTimeout` で `stop()` を呼ぶ。録音の長さは `start()` の直前からの
//!   単調時計 `performance.now()` で測る（`Instant::now()` は wasm32 で panic し、`Date.now()` は時計の巻き戻しで 0 になりうる）
//! - 結果: `onstop` で集めた `Blob` の `size` を先に見て、0 か [`MAX_RECORDING_BYTES`] 超なら中身を読まずに `Err(InvalidInput)`。
//!   それ以外は `arrayBuffer()` で読み、mime（`MediaRecorder.mimeType`、空なら `Blob.type`）と長さとともに [`build_recording`] に通す。
//!   `MediaRecorder` の `onerror`・`arrayBuffer()` の reject → `Err(Internal("mic_record"))`
//! - `request_stop`: 録音中なら `stop()` を呼んで `true`（録音できた分が成功で届く）。許可ダイアログの応答待ちなら印を付けて `true` にし、
//!   ストリームが届いたら録音せずにトラックを止めて `Err(Cancelled("mic_record"))` で確定する（ネイティブの「許可確認中のキャンセル」、`driver` の結果コード 4 と同じ）
//! - discard: 記録を捨て、録音中なら録音器とトラックを止めて中身を読まない。許可ダイアログはページから閉じられないため、応答が届く
//!   までは busy のまま残し、届いたストリームはすぐ止める。資源を止めて確定するまで次の begin は busy で、確定した結果は id で照合して捨てる
//! - `pagehide` で録音中・応答待ちの要求を止め（中身は読まない）、公開入口の要求は `Err(Internal("mic_record interrupted"))`（ネイティブの
//!   中断と同じ）で確定する。画面の表示は移す前と同じ。`pageshow` で戻っても再開しない。裏に回っただけ（`visibilitychange` で hidden）
//!   では止めない（ブラウザは裏のタブでも録音を続け、上限で止まる）。リスナーは初回の begin・effect で登録し、ページの寿命まで持つ
//! - 資源: 成功・失敗・キャンセル・discard・`pagehide`・マウントの破棄のすべての経路で、トラックを止め（マイクの表示が消える）、
//!   録音器のハンドラとタイマーを外す。画面のマウントの破棄は、そのマウントの要求だけを止めて捨てる（`fandhe_platform_web::on_mount_release`。
//!   公開入口の要求には触れない）。ページ終了時の後片付けはブラウザに任せる
//! - 録音のバイト列は poll で渡すまでの間だけ記録に持つ（画面は移す前と同じく大きさ・mime・長さだけを持つ）。バイト列・デバイス名・
//!   例外の `message` はログへ出さない

use std::time::Duration;

use crate::error::MicRecordError;

/// 録音 1 件あたりのバイト数上限（8 MiB、メモリ枯渇防止。`camera::MAX_IMAGE_BYTES`/
/// `file_picker::MAX_FILE_BYTES` と同型の SSOT 定数）。
pub const MAX_RECORDING_BYTES: usize = 8 * 1024 * 1024;

/// 録音結果。[`build_recording`] のみが構築する契約（フィールドは呼び出し元の
/// テストで直接組み立てられるよう非公開にはしないが、本番経路は必ず
/// [`build_recording`] を通す、モジュール doc 参照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    /// 録音データの生バイト列（`mime` が示すエンコード方式、例: AAC）。
    pub bytes: Vec<u8>,
    /// MIME タイプ（例: `"audio/mp4"`）。
    pub mime: String,
    /// 録音時間（ミリ秒）。
    pub duration_ms: u64,
}

/// [`Recording`] の不変条件を検証しながら構築する（SSOT、モジュール doc 参照）。
/// 0 バイト・`duration_ms == 0`・[`MAX_RECORDING_BYTES`] 超過はいずれも
/// `MicRecordError::InvalidInput` にする（録音結果自体の契約違反だが、
/// `file_picker::read_picked_from` 等と同様に既存バリアントを再利用し、
/// 新しいバリアントを増やさない）。
pub fn build_recording(
    bytes: Vec<u8>,
    mime: String,
    duration_ms: u64,
) -> Result<Recording, MicRecordError> {
    if bytes.is_empty() {
        return Err(MicRecordError::InvalidInput("mic_record bytes"));
    }
    if duration_ms == 0 {
        return Err(MicRecordError::InvalidInput("mic_record duration"));
    }
    if bytes.len() > MAX_RECORDING_BYTES {
        return Err(MicRecordError::InvalidInput("mic_record size"));
    }
    Ok(Recording {
        bytes,
        mime,
        duration_ms,
    })
}

/// マイク録音の契約（同期実装向け。モジュール doc の「対応不可」節を参照）。
pub trait MicRecorder: Send + Sync {
    /// 録音を開始する。`max_duration` を超えたら実装側が自動停止する契約
    /// （macOS ネイティブ側は `AVAudioRecorder.recordForDuration:` を使う、
    /// モジュール doc 参照）。録音中に再度呼ばれたら `Err`（二重開始を許さない）。
    fn start(&self, max_duration: Duration) -> Result<(), MicRecordError>;
    /// 録音を止めて結果を返す。録音していないときに呼ばれたら `Err`。
    fn stop(&self) -> Result<Recording, MicRecordError>;
}

/// 対応不可プラットフォーム用（Linux、現時点の Android/Web。Web は移した後も同期の入口ではこれ、モジュール doc の「Web（wasm32）」節）。
/// 常に `Unsupported("mic_record")` を返す。
pub struct UnsupportedMicRecorder;

impl MicRecorder for UnsupportedMicRecorder {
    fn start(&self, _max_duration: Duration) -> Result<(), MicRecordError> {
        Err(MicRecordError::Unsupported)
    }

    fn stop(&self) -> Result<Recording, MicRecordError> {
        Err(MicRecordError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn build_recording_rejects_empty_bytes() {
        let err = build_recording(Vec::new(), "audio/mp4".to_string(), 1_000).unwrap_err();
        assert!(matches!(
            err,
            MicRecordError::InvalidInput("mic_record bytes")
        ));
    }

    #[test]
    fn build_recording_rejects_zero_duration() {
        let err = build_recording(vec![1, 2, 3], "audio/mp4".to_string(), 0).unwrap_err();
        assert!(matches!(
            err,
            MicRecordError::InvalidInput("mic_record duration")
        ));
    }

    #[test]
    fn build_recording_rejects_oversized_bytes() {
        let err = build_recording(
            vec![0u8; MAX_RECORDING_BYTES + 1],
            "audio/mp4".to_string(),
            1_000,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            MicRecordError::InvalidInput("mic_record size")
        ));
    }

    #[test]
    fn build_recording_accepts_valid_input() {
        let recording = build_recording(vec![1, 2, 3], "audio/mp4".to_string(), 1_500).unwrap();
        assert_eq!(recording.bytes, vec![1, 2, 3]);
        assert_eq!(recording.mime, "audio/mp4");
        assert_eq!(recording.duration_ms, 1_500);
    }

    #[test]
    fn unsupported_mic_recorder_returns_unsupported_error() {
        let err = UnsupportedMicRecorder
            .start(Duration::from_secs(1))
            .unwrap_err();
        assert!(matches!(err, MicRecordError::Unsupported));
        let err = UnsupportedMicRecorder.stop().unwrap_err();
        assert!(matches!(err, MicRecordError::Unsupported));
    }

    /// トレイトの契約（二重 `start()`・未録音の `stop()` は `Err`）を実際に守る
    /// 参照実装（`biometric_auth::AlwaysCancelledAuth` と同じ「契約を実装で
    /// 固定する」目的のモック）。
    struct MockMicRecorder {
        recording: Mutex<bool>,
    }

    impl MockMicRecorder {
        fn new() -> Self {
            Self {
                recording: Mutex::new(false),
            }
        }
    }

    impl MicRecorder for MockMicRecorder {
        fn start(&self, _max_duration: Duration) -> Result<(), MicRecordError> {
            let mut recording = self.recording.lock().unwrap_or_else(|e| e.into_inner());
            if *recording {
                return Err(MicRecordError::Internal("mic_record busy"));
            }
            *recording = true;
            Ok(())
        }

        fn stop(&self) -> Result<Recording, MicRecordError> {
            let mut recording = self.recording.lock().unwrap_or_else(|e| e.into_inner());
            if !*recording {
                return Err(MicRecordError::Internal("mic_record not recording"));
            }
            *recording = false;
            build_recording(vec![1, 2, 3], "audio/mp4".to_string(), 1_000)
        }
    }

    #[test]
    fn double_start_is_rejected() {
        let recorder = MockMicRecorder::new();
        recorder.start(Duration::from_secs(1)).unwrap();
        let err = recorder.start(Duration::from_secs(1)).unwrap_err();
        assert!(matches!(err, MicRecordError::Internal(_)));
    }

    #[test]
    fn stop_without_start_is_rejected() {
        let recorder = MockMicRecorder::new();
        let err = recorder.stop().unwrap_err();
        assert!(matches!(err, MicRecordError::Internal(_)));
    }

    #[test]
    fn stop_after_start_succeeds_and_allows_restart() {
        let recorder = MockMicRecorder::new();
        recorder.start(Duration::from_secs(1)).unwrap();
        let recording = recorder.stop().unwrap();
        assert_eq!(recording.duration_ms, 1_000);
        // 停止後は再度開始できる（二重開始ガードが停止後まで残らない）。
        recorder.start(Duration::from_secs(1)).unwrap();
    }
}

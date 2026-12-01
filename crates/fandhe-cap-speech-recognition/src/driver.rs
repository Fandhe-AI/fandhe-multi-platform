//! Phase 11 の拡充ループ（親 #1023、Issue #1024）: 型サンプル「音声認識」の effect
//! ドライバ。`fandhe_core::screens::speech_recognize`（端末依存ゼロ）の要求を観測し、
//! 結果を `CompletionSender` 経由で返す（`fandhe-gallery` の `screens/registry.rs` の `effect`
//! 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//!
//! 全ターゲットでコンパイルされる（OS ごとの実装は各 OS の cfg で切り替える）。実装済みは macOS・Windows（#1024）・iOS（#1025）・
//! Android（#1026）。Web は本 crate の `web.rs`（#1513 で `fandhe-web-dom` から移した。下の「Web（wasm32）」）。
//!
//! # macOS/iOS/Windows/Android: pull 型 `bridge`（`fandhe-cap-mic-record` の `driver.rs` と同型）
//!
//! macOS/iOS の権限確認（`SFSpeechRecognizer.requestAuthorization:`/マイク権限）・
//! Android の `RECORD_AUDIO` ランタイム許可・認識完了はいずれも非同期に届く。Windows は権限プロンプト自体は出ないが、
//! `CompileConstraintsAsync`/`RecognizeAsync`/`StopRecognitionAsync` が非同期 API で、
//! 同一フレーム内で `start`→`stop` を呼び切る同期 `drive` では録音時間 0 ms 相当の
//! 問題が生じるため、macOS/iOS/Android と同じ pull 型に乗せる（`fandhe-cap-mic-record` の `driver.rs` モジュール doc
//! 「同期 drive 経路が使えない理由」と同じ判断）。3 OS とも `SpeechRecognizer`
//! トレイトを **通らず**コアの状態機械へ直接書き戻す（`crate::contract` の doc 参照）。Android の `present`/`request_stop` は
//! `android::request_speech_start`/`android::request_speech_stop` へ振り分ける
//! （`fandhe-cap-mic-record` の `driver.rs` の Android 分岐と同型、Issue #1026）。
//!
//! # macOS/iOS/Windows/Android/Web 以外: `SpeechRecognizer` トレイト経由（`UnsupportedSpeechRecognizer` 固定）
//!
//! Linux は `crate::contract::
//! UnsupportedSpeechRecognizer` を経由し、固定文言（`UNAVAILABLE`）を表示する
//! （将来横展開する Issue がこの分岐を実装へ差し替える）。
//!
//! # Web（wasm32）
//!
//! 公開入口の `begin_speech_recognition` / `request_stop_speech_recognition` /
//! `poll_speech_recognition` / `discard_speech_recognition` の wasm32 分岐と、DOM 出力の画面用の同名の wasm32 版 `speech_recognize_effect`
//! （`fandhe_platform_web::Applier` を受け取る）が `web.rs` を使う。両者はネイティブと同じく本ドライバの slot 1 つと認識セッション 1 つを共有し、
//! 進行中は他方が busy。ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を使うため wasm32 では外す（`contract` の「Web（wasm32）」）。画面の結果は、エンジンが slot へ届けた直後の知らせで受け取って書き戻す。

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
use std::sync::Mutex;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
use std::time::Instant;

use fandhe_core::screens::speech_recognize::{
    ListenOutcome, SpeechRecognizeState, finish_listen, mark_listening, take_start_request,
};
// ListenPhase は macOS/Windows/Android の `drive_callback`（本番コード）と、それ以外の
// `drive_reports_unsupported_via_finish_listen`（テストのみ）から使う（`fandhe-cap-mic-record` の `driver.rs`
// の `RecordPhase` import と同じ理由）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    test
))]
use fandhe_core::screens::speech_recognize::ListenPhase;
// mark_stopping/take_stop_request/tick/MAX_LISTEN_MS は macOS/Windows/Android の pull 型
// `drive_callback` でのみ使う（それ以外は同期 `drive` が start/stop をまとめて
// 呼び切るため中間状態を持たない、`fandhe-cap-mic-record` の `driver.rs` と同じ判断）。
use crate::contract::{SpeechRecognizer, UnsupportedSpeechRecognizer};
use crate::error::SpeechRecognitionError;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
use fandhe_core::screens::speech_recognize::{
    MAX_LISTEN_MS, mark_stopping, take_stop_request, tick,
};

#[cfg(target_arch = "wasm32")]
use fandhe_core::screens::speech_recognize::{mark_stopping, take_stop_request, tick};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `SpeechRecognizer`/`bridge::deliver` 未対応環境（Unsupported）で画面へ出す固定案内
/// （`SpeechRecognitionError` の内部構造は含めない、security.md A09。`fandhe-cap-mic-record` の driver の `
/// UNAVAILABLE` と同型）。
const UNAVAILABLE: &str = "この環境では音声認識を使えません";

/// `SpeechRecognitionError` を画面へ渡す文言へ変換する。`Unsupported` は固定文言へ畳み、
/// それ以外は `Display` の文言をそのまま転送する（`fandhe-cap-mic-record` の driver の `
/// to_message` と同じ方針）。
fn to_message(e: SpeechRecognitionError) -> String {
    match e {
        SpeechRecognitionError::Unsupported => UNAVAILABLE.to_string(),
        other => other.to_string(),
    }
}

/// OS/`SpeechRecognizer` からの生の結果 → [`finish_listen`] へ渡す
/// `Result<ListenOutcome, String>` への変換（SSOT）。`SpeechRecognitionError::Cancelled` は
/// 正常な利用者操作（権限確認中の停止・OS 側のキャンセル）であり失敗ではないため、
/// `to_message` を経由させず `Ok(ListenOutcome::Cancelled)` へ写す（`fandhe-cap-mic-record` の `driver.rs::
/// to_outcome` の Cancelled 分岐と同じ判断）。
fn to_outcome(
    result: Result<crate::contract::SpeechOutcome, SpeechRecognitionError>,
) -> Result<ListenOutcome, String> {
    use crate::contract::SpeechOutcome;
    match result {
        Ok(SpeechOutcome::Recognized(text)) => Ok(ListenOutcome::Recognized(text)),
        Ok(SpeechOutcome::NoMatch) => Ok(ListenOutcome::NoMatch),
        Ok(SpeechOutcome::Cancelled) => Ok(ListenOutcome::Cancelled),
        Err(SpeechRecognitionError::Cancelled(_)) => Ok(ListenOutcome::Cancelled),
        Err(other) => Err(to_message(other)),
    }
}

/// iOS/macOS `.m`/Android `SpeechRecognitionHelper` 側から届く結果コード（`code`）→ `SpeechRecognitionError` の
/// 写像（SSOT、実装計画 §3.3・§2.2 の表参照）。Android のコード 5 は `fandhe-cap-mic-record` の `driver.rs::
/// error_from_code` のコード 5（ライフサイクル中断）と同じ意味。
///
/// | code | 意味 | 写像 |
/// |---|---|---|
/// | 1 | 権限拒否（マイク / 音声認識） | `PermissionDenied("speech_recognition")` |
/// | 3 | 二重開始（busy） | `Internal("speech_recognition busy")` |
/// | 4 | 許可確認中に利用者が「停止」でキャンセル | `Ok(Cancelled)`（`to_outcome` が写す） |
/// | 5 | 中断（iOS: バックグラウンド遷移で破棄、Issue #1025。Android: 構成変更でない `onStop`・`onDestroy`・非前景での開始） | `Internal("speech_recognition interrupted")` |
/// | 6 | 認識器を作れない（`SFSpeechRecognizer` が nil・言語未対応。Android: `isRecognitionAvailable == false`） | `Unsupported("speech_recognition")` |
/// | 7 | 認識器が一時的に使えない（`isAvailable == NO`） | `Disabled("speech_recognition")` |
/// | 8 | 無音（`kAFAssistantErrorDomain` 1110 等） | `Ok(NoMatch)`（`to_outcome` が写す） |
/// | それ以外 | 内部エラー（エンジン起動失敗等） | `Internal("speech_recognition")` |
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    allow(dead_code)
)]
pub(crate) fn error_from_code(
    code: i32,
) -> Result<crate::contract::SpeechOutcome, SpeechRecognitionError> {
    use crate::contract::SpeechOutcome;
    match code {
        4 => Ok(SpeechOutcome::Cancelled),
        8 => Ok(SpeechOutcome::NoMatch),
        1 => Err(SpeechRecognitionError::PermissionDenied),
        3 => Err(SpeechRecognitionError::Internal("speech_recognition busy")),
        5 => Err(SpeechRecognitionError::Internal(
            "speech_recognition interrupted",
        )),
        6 => Err(SpeechRecognitionError::Unsupported),
        7 => Err(SpeechRecognitionError::Disabled("speech_recognition")),
        _ => Err(SpeechRecognitionError::Internal("speech_recognition")),
    }
}

/// Android の `RecognitionListener.onError(int)` が渡す生のエラーコード（`android.speech.
/// SpeechRecognizer` の `ERROR_*` 定数）→ `SpeechRecognitionError` の写像（SSOT、実装計画 §2.3 の
/// 表参照）。Java 側では switch に書かず本関数へ委譲する（API 31 以降の定数を直接
/// 参照すると `InlinedApi` 警告が出るうえ、host での単体テストができなくなるため、
/// `biometric_auth::outcome_from_android_code` と同じ判断）。定数値は
/// developer.android.com/reference/android/speech/SpeechRecognizer で一次確認済み
/// （取得日 2026-10-01）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn outcome_from_android_error(
    error: i32,
) -> Result<crate::contract::SpeechOutcome, SpeechRecognitionError> {
    use crate::contract::SpeechOutcome;
    match error {
        // ERROR_NETWORK_TIMEOUT = 1
        // ERROR_NETWORK = 2
        // ERROR_SERVER = 4
        // ERROR_TOO_MANY_REQUESTS = 10
        // ERROR_SERVER_DISCONNECTED = 11
        // ERROR_LANGUAGE_UNAVAILABLE = 13
        // いずれも一時的に使えない（オフライン等、`Disabled` に畳む `error_from_code`
        // コード 7 と同じ意味づけ）。
        1 | 2 | 4 | 10 | 11 | 13 => Err(SpeechRecognitionError::Disabled("speech_recognition")),
        // ERROR_AUDIO = 3
        3 => Err(SpeechRecognitionError::Internal("speech_recognition audio")),
        // ERROR_CLIENT = 5
        5 => Err(SpeechRecognitionError::Internal(
            "speech_recognition client",
        )),
        // ERROR_SPEECH_TIMEOUT = 6
        // ERROR_NO_MATCH = 7
        6 | 7 => Ok(SpeechOutcome::NoMatch),
        // ERROR_RECOGNIZER_BUSY = 8
        8 => Err(SpeechRecognitionError::Internal("speech_recognition busy")),
        // ERROR_INSUFFICIENT_PERMISSIONS = 9
        9 => Err(SpeechRecognitionError::PermissionDenied),
        // ERROR_LANGUAGE_NOT_SUPPORTED = 12
        12 => Err(SpeechRecognitionError::Unsupported),
        // それ以外（14: ERROR_CANNOT_CHECK_SUPPORT、15: ERROR_CANNOT_LISTEN_TO_DOWNLOAD_EVENTS、
        // 将来 OS が追加する未知の値）は内部エラーへ畳む既知の天井。
        _ => Err(SpeechRecognitionError::Internal("speech_recognition")),
    }
}

/// Windows の `windows::core::Error::code().0`（HRESULT の生値）→ 段階別の固定
/// ラベルへの写像（SSOT、`windows.rs` の呼び出し元ごとに
/// 同じ判定を書き直さない、`fandhe-cap-mic-record` の driver の `error_from_hresult` と同型）。
/// `E_ACCESSDENIED`（`0x80070005`、マイクのプライバシー設定で拒否）と、音声認識の
/// オンライン音声認識プライバシー設定が未同意のときに返る `0x80045509` のみ
/// `PermissionDenied("speech_recognition")` へ、それ以外は `Internal(stage)` へ畳む
/// （既知の天井、実装計画 §3.5）。呼び出し元（`windows.rs`）は
/// Windows 限定モジュールのため、本関数自体には `cfg` を付けず全ターゲットで
/// コンパイル・テスト対象にする（`fandhe-cap-mic-record` の `driver.rs::error_from_hresult` と同じ方針）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn error_from_hresult(code: i32, stage: &'static str) -> SpeechRecognitionError {
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
    const E_PRIVACY_STATEMENT_DECLINED: i32 = 0x8004_5509_u32 as i32;
    if code == E_ACCESSDENIED || code == E_PRIVACY_STATEMENT_DECLINED {
        SpeechRecognitionError::PermissionDenied
    } else {
        SpeechRecognitionError::Internal(stage)
    }
}

/// Windows の `SpeechRecognitionResultStatus`（`windows::Media::SpeechRecognition::
/// SpeechRecognitionResultStatus`）→ [`crate::contract::
/// SpeechOutcome`]/`SpeechRecognitionError` の写像（SSOT、実装計画 §3.3 の表参照）。呼び出し元
/// （`windows.rs`）は Windows 限定モジュールのため、本関数自体には
/// `cfg` を付けず全ターゲットでコンパイル・テスト対象にする（[`error_from_hresult`]
/// と同じ方針）。`status` の生値は `windows` crate の列挙値をそのまま受け取る
/// （呼び出し元が `.0` を渡す想定、下記テスト参照）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn outcome_from_status(
    status: i32,
    text: String,
) -> Result<crate::contract::SpeechOutcome, SpeechRecognitionError> {
    use crate::contract::{SpeechOutcome, outcome_from_transcript};
    // `windows::Media::SpeechRecognition::SpeechRecognitionResultStatus` の値
    // （Microsoft Learn 確認済み。Success = 0、TopicLanguageNotSupported = 1、
    // GrammarLanguageMismatch = 2、GrammarCompilationFailure = 3、
    // AudioQualityFailure = 4、UserCanceled = 5、Unknown = 6、
    // TimeoutExceeded = 7、PauseLimitExceeded = 8、NetworkFailure = 9、
    // MicrophoneUnavailable = 10。cursor 指摘: 旧実装は実際の値と異なる並びを
    // 誤って仮定しており、UserCanceled を NoMatch へ、Unknown を Cancelled へ
    // 誤写像していた）。
    match status {
        0 => outcome_from_transcript(text),
        // 無音・沈黙起因の打ち切りは「結果なし」として扱う（AudioQualityFailure/
        // TimeoutExceeded/PauseLimitExceeded）。
        4 | 7 | 8 => Ok(SpeechOutcome::NoMatch),
        5 => Ok(SpeechOutcome::Cancelled),
        1 | 2 => Err(SpeechRecognitionError::Unsupported),
        3 => Err(SpeechRecognitionError::Internal(
            "speech_recognition grammar",
        )),
        9 => Err(SpeechRecognitionError::Internal(
            "speech_recognition network",
        )),
        10 => Err(SpeechRecognitionError::Internal(
            "speech_recognition microphone",
        )),
        _ => Err(SpeechRecognitionError::Internal("speech_recognition")),
    }
}

/// macOS/Windows 経路: OS 側コールバックとの橋渡し（pull 型、`fandhe-runtime/src/request_slot.rs::RequestSlot` の facade。モジュール doc 参照）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
pub(crate) mod bridge {
    use fandhe_runtime::request_slot::{RequestSlot, SlotOwner};

    /// OS からの生の結果。画面へ渡すときは `super::to_outcome` で変換し、公開入口の poll はそのまま返す
    /// （どちらも同じ slot を共有するため、変換前の形で置く）。
    pub(crate) type Outcome =
        Result<crate::contract::SpeechOutcome, crate::error::SpeechRecognitionError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    /// 公開入口 [`super::begin_speech_recognition`] が追う自分の分の要求（画面側が置き換え・横取りしない）。
    pub(crate) static PUBLIC_OWNER: SlotOwner = SlotOwner::new();
    /// 公開側の poll 本体（持ち主の照合・取得・喪失判定・解放）を直列にする。並行 poll で成功と喪失が二重に返らないため。
    pub(crate) static PUBLIC_POLL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 公開入口の自分の分の要求を捨てる（`super::discard_*` の本体）。持ち主が `request_id` と一致するときだけ slot を空にして
    /// 持ち主を外し、「捨てた時点で進行中（結果未着）だったか」を返す。他人の id・取り出し済み・0 は `None`。poll と同じロックで直列にする。
    pub(crate) fn discard_public(request_id: u64) -> Option<bool> {
        let _guard = PUBLIC_POLL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if request_id == 0 || PUBLIC_OWNER.current() != request_id {
            return None;
        }
        let in_flight = SLOT
            .snapshot()
            .is_some_and(|(id, ready)| id == request_id && ready.is_none());
        SLOT.clear(request_id);
        PUBLIC_OWNER.release(request_id);
        Some(in_flight)
    }
    /// 画面 effect が追う自分の分の要求（公開入口と slot を共有するため区別する）。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();

    /// 画面側の開始（進行中の要求と、公開入口の未取得の結果は置き換えない）。本番とテストで同じ除外を使う。
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_keeping_foreign(&SLOT)
    }

    /// 公開入口の開始（進行中の要求と、自分の未取得の結果は置き換えない）。画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移す。
    /// 画面の effect が回らず結果が取り出されないままでも公開入口が busy のまま残らず、生きている画面の結果も失わないため。
    /// 移した結果は画面の poll（`poll_and_finish_owned`）がそのまま受け取り、受け取られない分は画面の次の開始か Android の reset で解放される
    /// （残るのは最大 1 件で、結果の文字起こしは上限 `MAX_TRANSCRIPT_BYTES`（16 KiB）まで）。
    pub(crate) fn begin_public() -> Option<u64> {
        PUBLIC_OWNER.begin_parking(&SLOT, &SCREEN_OWNER)
    }

    /// 実際にネイティブ側の聞き取りが開始した request_id（`0` は「まだ未開始」の
    /// 番兵、`RequestSlot::next_request_id` が `1` から採番するのと同じ流儀）。
    /// 権限確認待ちの間は経過時間を進めないための合図（`mic_record::bridge::
    /// STARTED_REQUEST_ID` と同じ役割）。
    static STARTED_REQUEST_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// 持ち主を付けずに登録する（テスト用。本番は [`SCREEN_OWNER`]・[`PUBLIC_OWNER`] 経由で登録する）。
    #[cfg(test)]
    pub(crate) fn begin() -> u64 {
        SLOT.begin()
    }

    /// ネイティブ側が実際に聞き取りを開始した瞬間に呼ぶ（macOS:
    /// `fandhe_rust_speech_started` 経由、Windows: `present` のワーカーから直接。
    /// 任意スレッド）。
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn mark_started(request_id: u64) {
        STARTED_REQUEST_ID.store(request_id, std::sync::atomic::Ordering::Relaxed);
    }

    /// `request_id` が実際に聞き取り開始済みか（権限確認待ちの間は `false`）。
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_started(request_id: u64) -> bool {
        STARTED_REQUEST_ID.load(std::sync::atomic::Ordering::Relaxed) == request_id
    }

    /// 現在進行中の要求 ID（テスト用。本番は持ち主ごとの `current()` を使う）。
    #[cfg(test)]
    pub(crate) fn current_request_id() -> Option<u64> {
        SLOT.snapshot().map(|(request_id, _)| request_id)
    }

    /// OS からの結果を `super::to_outcome` で画面用へ変換してから置く（任意
    /// スレッド。macOS はメインスレッド、Windows はワーカースレッドから届く契約、
    /// `apple.rs`/`windows.rs` の doc
    /// 参照）。`request_id` 不一致・未登録・既に結果ありは捨てて `false`。
    pub(crate) fn deliver(
        request_id: u64,
        result: Result<crate::contract::SpeechOutcome, crate::error::SpeechRecognitionError>,
    ) -> bool {
        SLOT.deliver(request_id, result)
    }

    /// Android 専用: Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ばれる
    /// （`fandhe-cap-mic-record` の `bridge::reset` と同じ位置づけ）。[`SLOT`]・
    /// [`STARTED_REQUEST_ID`] はプロセス static のため Activity 再生成をまたいで
    /// 残るが、画面状態（`SpeechRecognizeState`）は再生成のたびに `Default`（`Idle`）
    /// で作り直される。放置すると再生成前に開始した聞き取りが破棄されずに残り、
    /// 新しい `Idle` 状態を [`super::drive_callback`] が見て早期 return するため
    /// 結果が画面へ一切反映されない。ここで両方を丸ごと捨て、以後届く旧
    /// `request_id` の [`deliver`]/[`mark_started`] を確実に無視させる。Java 側
    /// （`SpeechRecognitionHelper`）は再生成で保留中の要求を捨てず、権限ダイアログの結果を新しい
    /// helper が引き継いで同じ id で 1 度だけ届ける（終了による破棄は中断（5）を 1 度だけ届ける）。
    /// 画面状態が `Idle` へ戻る構成（`fandhe-gallery`）向けで、状態を保つ外部アプリは呼ばなくてよい。
    /// 呼び出し順に依存しない（`fandhe-cap-mic-record` の `bridge::reset` doc 参照）。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn reset() {
        SLOT.reset();
        STARTED_REQUEST_ID.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// OS へ聞き取り開始を依頼する（iOS/macOS: `apple::present`、Android:
/// `android::request_speech_start`。
/// Windows は戻り値の形が異なる（`Result<(), SpeechRecognitionError>`）ため、この共通関数には
/// 含めず `drive_callback` から `windows::present` を直接呼ぶ、
/// `fandhe-cap-mic-record` の `driver.rs` モジュール doc と同じ判断）。
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn present(request_id: u64, max: std::time::Duration) -> bool {
    crate::apple::present(request_id, max)
}

#[cfg(target_os = "android")]
fn present(request_id: u64, max: std::time::Duration) -> bool {
    crate::android::request_speech_start(request_id, max.as_millis() as i32)
}

/// OS へ停止を依頼する（`present` と同じ振り分け）。
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn request_stop(request_id: u64) -> bool {
    crate::apple::request_stop(request_id)
}

#[cfg(target_os = "android")]
fn request_stop(request_id: u64) -> bool {
    crate::android::request_speech_stop(request_id)
}

/// 直近の `speech_recognize_effect` 呼び出し時刻（経過時間の実測用）。`fandhe-cap-mic-record` の `driver.rs::
/// LAST_TICK`/`measure_dt_ms` を共用する（Issue #1024、複製回避、`fandhe-cap-mic-record` の `driver.rs`
/// 「1 回の呼び出しで進める経過ミリ秒の上限」節参照）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
static LAST_TICK: Mutex<Option<Instant>> = Mutex::new(None);

/// macOS/iOS/Windows/Android 経路の effect ドライバ本体（`fandhe-cap-mic-record` の driver の `drive_callback`
/// と同型）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn drive_callback(state: &SpeechRecognizeState, sender: &CompletionSender<SpeechRecognizeState>) {
    if let Some(request) = take_start_request(state) {
        let _ = sender.send(Box::new(mark_listening));

        // 公開入口の進行中・未取得の要求は置き換えず、画面側を処理中の失敗で終える。
        let Some(request_id) = bridge::begin_screen() else {
            let generation = request.generation;
            let message = to_message(SpeechRecognitionError::Internal("speech_recognition busy"));
            let _ = sender.send(Box::new(move |s: &mut SpeechRecognizeState| {
                finish_listen(s, generation, Err(message));
            }));
            return;
        };
        let max = std::time::Duration::from_millis(MAX_LISTEN_MS);
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
        if !present(request_id, max) {
            // 提示依頼自体が同期的に失敗した（コールバックは二度と来ない）。
            bridge::deliver(
                request_id,
                Err(SpeechRecognitionError::Internal(
                    "speech_recognition present",
                )),
            );
        }
        #[cfg(target_os = "windows")]
        if let Err(e) = crate::windows::present(request_id, max) {
            // 提示依頼自体が同期的に失敗した（聞き取り中で busy、ワーカースレッド
            // 自体が起動しない。`windows::present` の doc 参照）。
            bridge::deliver(request_id, Err(e));
        }
        return;
    }

    if take_stop_request(state).is_some() {
        let _ = sender.send(Box::new(mark_stopping));
        // 「現在進行中のセッション」の request_id と照合する（macOS は `.m` 側、
        // Windows は `windows::SESSION` が照合する契約、
        // `fandhe-cap-mic-record` の `driver.rs::drive_callback` の対応する分岐と同じ位置づけ）。停止依頼
        // 自体が届かなくても（既に終了済み等）、自動停止 or 既存の結果配送が
        // 追随するため、ここでは戻り値を追加でハンドリングしない。
        let request_id = bridge::SCREEN_OWNER.current();
        if request_id != 0 {
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
            let _ = request_stop(request_id);
            #[cfg(target_os = "windows")]
            let _ = crate::windows::request_stop(request_id);
        }
        return;
    }

    // 経過秒数は OS からの継続 push ではなく画面側の時刻で進める
    // （`fandhe_core::screens::speech_recognize` モジュール doc 参照）。ただし
    // ネイティブ側が実際に聞き取りを開始する（`bridge::mark_started`）までは
    // 進めない（`fandhe-cap-mic-record` の `driver.rs::drive_callback` の対応する分岐と同じ判断）。
    let own = bridge::SCREEN_OWNER.current();
    let started = own != 0 && bridge::has_started(own);
    let dt_ms = fandhe_runtime::tick::measure_dt_ms(
        &LAST_TICK,
        state.phase == ListenPhase::Listening && started,
    );
    if dt_ms > 0 {
        let _ = sender.send(Box::new(move |s: &mut SpeechRecognizeState| tick(s, dt_ms)));
    }

    if state.phase != ListenPhase::Listening && state.phase != ListenPhase::Stopping {
        return;
    }

    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &bridge::SCREEN_OWNER,
        sender,
        |_request_id| {},
        move |s: &mut SpeechRecognizeState, outcome| {
            let outcome = to_outcome(outcome);
            // 反映できる状態か（`Idle` へ既に戻っていないか）を確かめてから
            // `finish_listen` し、反映できたときだけ `true` を返す（`RequestSlot`
            // 側がそれを見て `clear` する）（`fandhe-cap-mic-record` の `driver.rs` と同じ判断）。
            if s.phase != ListenPhase::Idle {
                finish_listen(s, generation, outcome);
                true
            } else {
                false
            }
        },
        // 自分の要求が受け口にも受け取り待ちにも無い（reset で失われた）。待ち続けず失敗で終える（Idle なら何もしない）。
        move |s: &mut SpeechRecognizeState| {
            if s.phase != ListenPhase::Idle {
                let message =
                    to_message(SpeechRecognitionError::Internal("speech_recognition lost"));
                finish_listen(s, generation, Err(message));
            }
        },
    );
}

/// macOS/Windows/Android 以外向け: `SpeechRecognizer` トレイト経由の同期呼び出し
/// （`fandhe-cap-mic-record` の driver の `drive` と同型）。
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
)))]
fn drive(
    state: &SpeechRecognizeState,
    sender: &CompletionSender<SpeechRecognizeState>,
    recognizer: &dyn SpeechRecognizer,
) {
    if let Some(request) = take_start_request(state) {
        let _ = sender.send(Box::new(mark_listening));

        let max = std::time::Duration::from_millis(request.max_listen_ms);
        let result = to_outcome(recognizer.start(max).and_then(|()| recognizer.stop()));
        let generation = request.generation;
        let _ = sender.send(Box::new(move |s: &mut SpeechRecognizeState| {
            finish_listen(s, generation, result);
        }));
        return;
    }

    // macOS/Windows/Android 以外は同期呼び出しのため `Listening`/`Stopping` の中間
    // 状態が観測可能なフレームを持たない（`fandhe-cap-mic-record` の `driver.rs::drive` と同じ理由）。
    let _ = (state, sender, recognizer);
}

/// `registry.rs` の `effect` 区画から `speech_recognize` 画面用に配線される effect
/// ドライバ（macOS/iOS/Windows/Android 版）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
pub fn speech_recognize_effect(
    state: &SpeechRecognizeState,
    sender: &CompletionSender<SpeechRecognizeState>,
) {
    register_teardown();
    drive_callback(state, sender);
}

/// `registry.rs` の `effect` 区画から `speech_recognize` 画面用に配線される effect
/// ドライバ（macOS/iOS/Windows/Android 以外版。常に `Unsupported`）。
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
)))]
pub fn speech_recognize_effect(
    state: &SpeechRecognizeState,
    sender: &CompletionSender<SpeechRecognizeState>,
) {
    register_teardown();
    drive(state, sender, &crate::contract::UnsupportedSpeechRecognizer);
}

/// Web のエンジンが返した失敗 → 画面の表示（移す前の DOM 出力の画面と同じ文言）。`pagehide` の中断はキャンセル、
/// 開始の同期例外と文字列の上限超過は汎用の内部エラーにし、それ以外はネイティブと同じ（[`to_outcome`]）。
#[cfg(any(target_arch = "wasm32", test))]
fn web_screen_outcome(
    raw: Result<crate::contract::SpeechOutcome, SpeechRecognitionError>,
) -> Result<ListenOutcome, String> {
    use crate::web::{FAILED, INTERRUPTED, START};
    match raw {
        Err(SpeechRecognitionError::Internal(INTERRUPTED)) => Ok(ListenOutcome::Cancelled),
        Err(SpeechRecognitionError::Internal(START) | SpeechRecognitionError::InvalidInput(_)) => {
            Err(to_message(SpeechRecognitionError::Internal(FAILED)))
        }
        other => to_outcome(other),
    }
}

/// 画面の要求の結果を slot から受け取って書き戻す（Web は毎フレームの poll が無いため、エンジンの知らせで呼ぶ）。
/// マウントが破棄済みでも slot と印は空ける（書き戻しは `Applier` が捨てる）。
#[cfg(target_arch = "wasm32")]
fn settle_screen(
    applier: &fandhe_platform_web::Applier<SpeechRecognizeState>,
    request_id: u64,
    generation: u64,
) {
    let Some(Some(raw)) = bridge::SLOT.snapshot_of(request_id) else {
        return;
    };
    bridge::SLOT.clear(request_id);
    bridge::SCREEN_OWNER.release(request_id);
    let result = web_screen_outcome(raw);
    applier.apply(move |s| finish_listen(s, generation, result));
}

/// マウントの破棄（`fandhe_platform_web::on_mount_release`）。そのマウントの要求だけを止めて捨て、slot を空ける。
#[cfg(target_arch = "wasm32")]
fn release_screen_mount(mount: u64) {
    DISPATCHED.with(|d| d.borrow_mut().remove(&mount));
    if let Some(request_id) = crate::web::release_mount(mount) {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// マウントごとに最後に始めた画面の要求の世代。DOM の effect はマイクロタスクへ遅らせて走るため、同じ世代を観測し直しても
    /// 二度始めない。マウントの破棄で外す。
    static DISPATCHED: std::cell::RefCell<std::collections::HashMap<u64, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 公開入口と slot を共有し（`SCREEN_OWNER`）、結果はエンジンの知らせで受け取る。経過の表示はエンジンの 1 秒ごとの知らせで進める。
/// マウント破棄でそのマウントの要求を止める（`on_mount_release`）。
#[cfg(target_arch = "wasm32")]
pub fn speech_recognize_effect(
    state: &SpeechRecognizeState,
    applier: &fandhe_platform_web::Applier<SpeechRecognizeState>,
) {
    register_teardown();
    use crate::web::{self, Event, Owner};

    fandhe_platform_web::on_mount_release("speech-recognition", release_screen_mount);
    let mount = applier.mount_id();

    if let Some(request) = take_start_request(state) {
        let generation = request.generation;
        if DISPATCHED.with(|d| d.borrow_mut().insert(mount, generation)) == Some(generation) {
            return;
        }
        applier.apply(mark_listening);
        // 公開入口・別のマウントの進行中の要求は置き換えず、画面には処理中の失敗として返す（ネイティブの画面と同じ）。
        let Some(request_id) =
            bridge::SCREEN_OWNER.begin_excluding(&bridge::SLOT, &[&bridge::PUBLIC_OWNER])
        else {
            let message = to_message(SpeechRecognitionError::Internal(web::BUSY));
            applier.apply(move |s| finish_listen(s, generation, Err(message)));
            return;
        };
        let a = applier.clone();
        let notify = move |e: Event| match e {
            // 全再構築すると「停止」の click が成立しないため、文だけを書き換える（#844）。
            // 聞き取り中のままのときだけ。上限で止めの要求が立ったら全再構築し、effect に観測させる。
            Event::Elapsed(ms) => a.apply_in_place(
                move |s| {
                    let dt = ms.saturating_sub(s.elapsed_ms);
                    tick(s, dt);
                },
                |root, s| {
                    s.phase == fandhe_core::screens::speech_recognize::ListenPhase::Listening
                        && fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                },
            ),
            Event::Settled => settle_screen(&a, request_id, generation),
        };
        let max = std::time::Duration::from_millis(request.max_listen_ms);
        let owner = Owner::Mount { mount, generation };
        if let Err(e) = web::start(request_id, max, owner, std::rc::Rc::new(notify)) {
            // 依頼自体が失敗した（知らせは来ない）。
            bridge::deliver(request_id, Err(e));
            settle_screen(applier, request_id, generation);
        }
        return;
    }

    if let Some(request) = take_stop_request(state) {
        applier.apply(mark_stopping);
        let owner = Owner::Mount {
            mount,
            generation: request.generation,
        };
        if let Some(request_id) = web::current(owner) {
            web::stop(request_id);
        }
    }
}

/// 同期 `SpeechRecognizer` の入口。macOS・iOS・Android・Windows は結果が非同期に届く pull 型の bridge で受け、`SpeechRecognizer` トレイトを
/// 通らない（モジュール doc 参照）ため、成功を偽装せず `UnsupportedSpeechRecognizer`（常に `Unsupported`）を返す。
/// 画面の外のアプリが聞き取るなら [`begin_speech_recognition`] / [`request_stop_speech_recognition`] / [`poll_speech_recognition`] を使う。
/// 画面は effect（`speech_recognize_effect`）の経路を使う。それ以外の OS（Linux 等）も同じく `Unsupported` で、固定の案内（`UNAVAILABLE`）が画面へ出る。
/// Web（wasm32）は移した後も `Unsupported` で、begin / poll を使う（`contract` の「Web（wasm32）」）。
/// 同期実装が要る OS が出たら、ここで OS ごとの実装へ分岐する。
pub fn platform_speech_recognition() -> Box<dyn SpeechRecognizer> {
    register_teardown();
    Box::new(UnsupportedSpeechRecognizer)
}

/// 公開入口が受けた上限時間を検証し、全 OS へ渡す形（整数ミリ秒・上限 `MAX_LISTEN_MS` で丸め）へ揃える（変換と検証の唯一の場所）。
/// ミリ秒に直して 0 になる指定（0・1 ms 未満）は `InvalidInput`。0 は Android の `setMaxDuration` で「期限なし」、Windows の認識で
/// 無期限になりうるため、端数も OS へ渡さない。
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
pub(crate) fn clamp_max_listen(
    d: std::time::Duration,
) -> Result<std::time::Duration, SpeechRecognitionError> {
    let ms = d.as_millis().min(u128::from(
        fandhe_core::screens::speech_recognize::MAX_LISTEN_MS,
    )) as u64;
    if ms == 0 {
        return Err(SpeechRecognitionError::InvalidInput(
            "speech_recognition duration",
        ));
    }
    Ok(std::time::Duration::from_millis(ms))
}

/// 聞き取りを OS へ依頼し、結果を [`poll_speech_recognition`] で受け取るための要求 id を返す（macOS・iOS・Android・Windows）。
///
/// 画面の状態型に依存しない非同期の入口で、フレームワークの外のアプリも使える。`max` は 1 ms 未満（0 を含む）なら `InvalidInput`、端数は ms へ切り捨て、
/// 上限（30 秒）を超える分は上限へ丸める。1 プロセスに 1 要求で、画面 effect と slot を共有する。
///
/// - 進行中の要求は busy で断る。
/// - 画面側の届いた未取得の結果があっても断らない（画面が描かれず取り出されないままでも詰まらない）。結果は捨てずに画面の受け取り待ちへ移し、
///   画面はそのまま受け取る（結果が届いてから次フレームの poll までの間に始めても、画面の結果は失われない）。
///   受け取られない分は画面の次の開始か Android の reset で解放される
///   （残るのは最大 1 件で、結果の文字起こしは上限 `MAX_TRANSCRIPT_BYTES`（16 KiB）まで）。
/// - 自分の未取得の結果があるうちは `Internal`（busy）で断る。
/// - 画面 effect 側も、この入口の進行中・未取得の
///   要求があれば置き換えず処理中の失敗で終える。依頼自体の失敗は `Err`（結果は届かない）。権限の確認は OS が行い、拒否は結果に
///   `PermissionDenied` で届く。それ以外の OS は `Unsupported`。
///
/// 取り出さない自分の要求（id を捨てた・結果を使わない等）は [`discard_speech_recognition`] で捨てて slot を空ける。
/// 前の要求が失われた（reset 等）あと、その id を poll せずに開始すると、旧 id の喪失は通知されない（旧 id の poll は `None`）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
))]
pub fn begin_speech_recognition(max: std::time::Duration) -> Result<u64, SpeechRecognitionError> {
    register_teardown();
    let max = clamp_max_listen(max)?;
    let request_id = bridge::begin_public()
        .ok_or(SpeechRecognitionError::Internal("speech_recognition busy"))?;
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    let started = if present(request_id, max) {
        Ok(())
    } else {
        Err(SpeechRecognitionError::Internal(
            "speech_recognition present",
        ))
    };
    #[cfg(target_os = "windows")]
    let started = crate::windows::present(request_id, max);
    #[cfg(target_arch = "wasm32")]
    let started = crate::web::start_public(request_id, max);
    if let Err(e) = started {
        bridge::SLOT.clear(request_id);
        bridge::PUBLIC_OWNER.release(request_id);
        return Err(e);
    }
    Ok(request_id)
}

/// 非対応 OS では成功へ倒さず `Unsupported`。
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32"
)))]
pub fn begin_speech_recognition(max: std::time::Duration) -> Result<u64, SpeechRecognitionError> {
    register_teardown();
    let _ = max;
    Err(SpeechRecognitionError::Unsupported)
}

/// [`begin_speech_recognition`] の聞き取りの停止を依頼する。依頼を OS へ渡せたら `true`。`request_id` が自分の進行中の要求でない・
/// 既に終わっている場合は `false`（結果は自動停止か既存の配送で届く）。停止後の結果は [`poll_speech_recognition`] で取る。
pub fn request_stop_speech_recognition(request_id: u64) -> bool {
    register_teardown();
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    ))]
    {
        if request_id == 0 || bridge::PUBLIC_OWNER.current() != request_id {
            return false;
        }
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
        return request_stop(request_id);
        #[cfg(target_os = "windows")]
        return crate::windows::request_stop(request_id);
        #[cfg(target_arch = "wasm32")]
        return crate::web::stop(request_id);
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        let _ = request_id;
        false
    }
}

/// [`begin_speech_recognition`] の自分の要求を捨てて slot を空ける。`request_id` が公開入口の現在の要求のときだけ `true`
/// （他人の id・画面側の id・取り出し済み・0・非対応 OS は `false` で何もしない）。結果が未取得でも進行中でも捨てる。
///
/// 進行中なら、OS 側の停止（[`request_stop_speech_recognition`] と同じ依頼）も出してから捨てる（聞き取りが背景で続かないようにするため）。
/// 停止の依頼が OS へ渡らなかった（既に終了済み・OS 側に追跡が無い等）場合も Rust 側の要求は捨てて `true` を返す。
/// 権限の許可ダイアログが出ている間は、ダイアログが閉じるまで次の開始は busy で断られる（discard はダイアログを閉じない）。
/// OS 側の聞き取りは上限時間で自動停止し、後から届いた結果は id 不一致で捨てられる。OS 側の停止が済むまでの間に
/// 次の [`begin_speech_recognition`] をすると、OS 側の二重開始として `Internal`（busy）の失敗になりうる。捨てたあとは [`poll_speech_recognition`] が `None` になる。
pub fn discard_speech_recognition(request_id: u64) -> bool {
    register_teardown();
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    ))]
    {
        let Some(in_flight) = bridge::discard_public(request_id) else {
            return false;
        };
        // OS への停止依頼はロックの外で行う（OS 側のコールバックが同じ slot を触るため、ロックを握ったまま呼ばない）。
        if in_flight {
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
            let _ = request_stop(request_id);
            #[cfg(target_os = "windows")]
            let _ = crate::windows::request_stop(request_id);
            // Web は `stop()` ではなく `abort()`（取り消せる操作を取り消す。`onend` まで次の開始は busy）。
            #[cfg(target_arch = "wasm32")]
            crate::web::discard(request_id);
        }
        true
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        let _ = request_id;
        false
    }
}

/// [`begin_speech_recognition`] の結果を取り出す。届いていれば 1 度だけ `Some`、未着・旧 id・公開入口でない id・取り出し済みは `None`。
///
/// slot の要求が失われたとき（Android の reset 等）は、1 度だけ `Err(Internal("speech_recognition lost"))` を返し、以後は `None`。
/// 失われた後に poll せず別の [`begin_speech_recognition`] をすると持ち主が新しい id へ替わり、旧 id の喪失は通知されず `None` のまま。
/// 並行して同じ id を poll しても、結果と喪失が二重に返ることはない。
///
/// 結果は 3 値: 認識できた・無音（`Ok(Recognized / NoMatch)`）、利用者の停止や OS 側のキャンセル（`Ok(Cancelled)`。
/// `Err(Cancelled)` はこちらへ寄せる）、失敗（`Err`: 権限拒否・ライフサイクル中断を表す `Internal`・認識器なし・その他）。
pub fn poll_speech_recognition(
    request_id: u64,
) -> Option<Result<crate::contract::SpeechOutcome, SpeechRecognitionError>> {
    register_teardown();
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    ))]
    {
        // 照合から解放までを直列にする。後から来た poll は先の poll が持ち主を外した後に走り、照合で `None` になる。
        let _guard = bridge::PUBLIC_POLL_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if request_id == 0 || bridge::PUBLIC_OWNER.current() != request_id {
            return None;
        }
        if let Some(result) = bridge::SLOT.take_ready(request_id) {
            bridge::PUBLIC_OWNER.release(request_id);
            return Some(match result {
                Err(SpeechRecognitionError::Cancelled(_)) => {
                    Ok(crate::contract::SpeechOutcome::Cancelled)
                }
                other => other,
            });
        }
        // slot が空・別の要求に替わっていれば喪失（reset 等）。未着と区別して 1 度だけ失敗で返し、以後は `None`。
        if bridge::SLOT
            .snapshot()
            .is_some_and(|(id, _)| id == request_id)
        {
            return None;
        }
        bridge::PUBLIC_OWNER.release(request_id);
        Some(Err(SpeechRecognitionError::Internal(
            "speech_recognition lost",
        )))
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        let _ = request_id;
        None
    }
}

/// Rust 側の保留記録を捨て、Java 側の保留・実行中の要求も止める（`abortPending`、結果は届けない）。
/// 権限ダイアログの許可コールバックが先に来て開始済みでも、後から来ても、画面に反映されない録音・聞き取りは残らない。
/// 外部アプリ（呼ばない構成）では Java 側が再生成を引き継ぐ。
/// `android_main` で effect の駆動前に呼ぶ前提で、開始（`begin_speech_recognition`・画面 effect）と並走させない
/// （reset と Java 側 `abortPending` の間に別スレッドの開始が登録されると、その要求は pending のまま残りうる）。
/// 登録表（`fandhe_runtime::teardown`）から呼ばれる薄いエイリアス（[`bridge::reset`] 参照。
/// `fandhe-cap-biometric-auth` の `reset_pending_tracking` と同じ命名・位置づけ）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
    // Java 側の保留・実行中の要求も止める（残すと権限許可後に画面へ反映されない録音・聞き取りが走る）。
    crate::android::abort_pending();
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）で、画面が始めた聞き取りだけを止めて slot と持ち主を空ける。
/// 残すと、離れた後も上限まで聞き取りが続く。公開入口の聞き取りは持ち主が違うので触らない。
/// Web の画面はマウントの解放（`release_screen_mount`）が受け持つ。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn release_screen() {
    release_screen_with(|request_id| {
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
        let _ = request_stop(request_id);
        #[cfg(target_os = "windows")]
        let _ = crate::windows::request_stop(request_id);
    });
}

/// [`release_screen`] の本体（試験で停止の依頼先を差し替える）。進行中（権限確認中・聞き取り中）なら、slot を空ける前に
/// OS へ停止を依頼する。slot が画面の要求で埋まっている間は公開入口が始まらず、OS も id で照合するため、
/// 停止は画面の聞き取りにだけ届く。OS は同じ順で停止と次の開始を受ける。錠は握らずに OS を呼ぶ（OS が同期で結果を返しうる）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn release_screen_with(stop: impl FnOnce(u64)) {
    let request_id = bridge::SCREEN_OWNER.current();
    if request_id == 0 {
        return;
    }
    if bridge::SLOT.is_pending(request_id) {
        stop(request_id);
    }
    bridge::SLOT.clear(request_id);
    bridge::SCREEN_OWNER.release(request_id);
}

/// 画面の破棄・終了処理・Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t = fandhe_runtime::teardown::Teardown::new("speech-recognition");
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    ))]
    let t = t.on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

/// DOM 出力の画面の `p`（状態・失敗の 2 行）に出す文。聞き取り中の経過の反映は全再構築せずこれだけを書き換える（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::speech_recognize::SpeechRecognizeState) -> Vec<String> {
    use fandhe_core::screens::speech_recognize::{error_text, status_text};
    vec![status_text(s), error_text(s)]
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    struct NoopWaker;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    fn sender_with_channel() -> (
        CompletionSender<SpeechRecognizeState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<SpeechRecognizeState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    #[test]
    fn web_screen_outcome_keeps_dom_screen_texts() {
        use crate::web::{BUSY, FAILED, INTERRUPTED, START};
        type E = SpeechRecognitionError;
        let internal = Err(E::Internal(FAILED).to_string());
        assert_eq!(
            web_screen_outcome(Err(E::Internal(INTERRUPTED))),
            Ok(ListenOutcome::Cancelled)
        );
        assert_eq!(web_screen_outcome(Err(E::Internal(START))), internal);
        assert_eq!(
            web_screen_outcome(Err(E::InvalidInput("speech_recognition size"))),
            internal
        );
        assert_eq!(web_screen_outcome(Err(E::Internal(FAILED))), internal);
        assert_eq!(
            web_screen_outcome(Err(E::Internal(BUSY))),
            Err(E::Internal(BUSY).to_string())
        );
        assert_eq!(
            web_screen_outcome(Err(E::Unsupported)),
            Err(UNAVAILABLE.to_string())
        );
        assert_eq!(
            web_screen_outcome(Ok(crate::contract::SpeechOutcome::Recognized("あ".into()))),
            Ok(ListenOutcome::Recognized("あ".into()))
        );
    }

    #[test]
    fn to_message_maps_unsupported_to_fixed_message() {
        assert_eq!(to_message(SpeechRecognitionError::Unsupported), UNAVAILABLE);
    }

    #[test]
    fn error_from_code_maps_table() {
        use crate::contract::SpeechOutcome;
        assert_eq!(error_from_code(4).unwrap(), SpeechOutcome::Cancelled);
        assert_eq!(error_from_code(8).unwrap(), SpeechOutcome::NoMatch);
        assert!(matches!(
            error_from_code(1).unwrap_err(),
            SpeechRecognitionError::PermissionDenied
        ));
        assert!(matches!(
            error_from_code(3).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition busy")
        ));
        assert!(matches!(
            error_from_code(5).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition interrupted")
        ));
        assert!(matches!(
            error_from_code(6).unwrap_err(),
            SpeechRecognitionError::Unsupported
        ));
        assert!(matches!(
            error_from_code(7).unwrap_err(),
            SpeechRecognitionError::Disabled("speech_recognition")
        ));
        assert!(matches!(
            error_from_code(2).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition")
        ));
        assert!(matches!(
            error_from_code(999).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition")
        ));
    }

    #[test]
    fn outcome_from_android_error_maps_table() {
        use crate::contract::SpeechOutcome;
        // ERROR_SPEECH_TIMEOUT / ERROR_NO_MATCH → 聞き取れず。
        assert_eq!(
            outcome_from_android_error(6).unwrap(),
            SpeechOutcome::NoMatch
        );
        assert_eq!(
            outcome_from_android_error(7).unwrap(),
            SpeechOutcome::NoMatch
        );
        // ERROR_INSUFFICIENT_PERMISSIONS → 権限拒否。
        assert!(matches!(
            outcome_from_android_error(9).unwrap_err(),
            SpeechRecognitionError::PermissionDenied
        ));
        // ネットワーク・サーバー系は一時的に使えない扱い。
        for code in [1, 2, 4, 10, 11, 13] {
            assert!(
                matches!(
                    outcome_from_android_error(code).unwrap_err(),
                    SpeechRecognitionError::Disabled("speech_recognition")
                ),
                "code={code} は Disabled であるべき"
            );
        }
        // ERROR_LANGUAGE_NOT_SUPPORTED → 非対応。
        assert!(matches!(
            outcome_from_android_error(12).unwrap_err(),
            SpeechRecognitionError::Unsupported
        ));
        // ERROR_RECOGNIZER_BUSY → 二重開始。
        assert!(matches!(
            outcome_from_android_error(8).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition busy")
        ));
        // ERROR_AUDIO / ERROR_CLIENT → 内部エラー（段階別）。
        assert!(matches!(
            outcome_from_android_error(3).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition audio")
        ));
        assert!(matches!(
            outcome_from_android_error(5).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition client")
        ));
        // 未知の値（14・15・999）は内部エラーへ畳む既知の天井。
        for code in [14, 15, 999] {
            assert!(
                matches!(
                    outcome_from_android_error(code).unwrap_err(),
                    SpeechRecognitionError::Internal("speech_recognition")
                ),
                "code={code} は Internal であるべき"
            );
        }
    }

    #[test]
    fn error_from_hresult_maps_access_denied_to_permission_denied() {
        let code = 0x8007_0005_u32 as i32;
        assert!(matches!(
            error_from_hresult(code, "speech_recognition start"),
            SpeechRecognitionError::PermissionDenied
        ));
    }

    #[test]
    fn error_from_hresult_maps_privacy_declined_to_permission_denied() {
        let code = 0x8004_5509_u32 as i32;
        assert!(matches!(
            error_from_hresult(code, "speech_recognition init"),
            SpeechRecognitionError::PermissionDenied
        ));
    }

    #[test]
    fn error_from_hresult_maps_other_codes_to_internal_with_stage() {
        let code = 0x8000_4005_u32 as i32;
        assert!(matches!(
            error_from_hresult(code, "speech_recognition stop"),
            SpeechRecognitionError::Internal("speech_recognition stop")
        ));
    }

    #[test]
    fn outcome_from_status_success_delegates_to_transcript() {
        use crate::contract::SpeechOutcome;
        assert_eq!(
            outcome_from_status(0, "こんにちは".to_string()).unwrap(),
            SpeechOutcome::Recognized("こんにちは".to_string())
        );
        assert_eq!(
            outcome_from_status(0, "".to_string()).unwrap(),
            SpeechOutcome::NoMatch
        );
    }

    #[test]
    fn outcome_from_status_maps_timeout_and_quality_to_no_match() {
        use crate::contract::SpeechOutcome;
        // TimeoutExceeded = 7, PauseLimitExceeded = 8, AudioQualityFailure = 4
        // （実際の WinRT 値。cursor 指摘で修正済み）。
        assert_eq!(
            outcome_from_status(7, String::new()).unwrap(),
            SpeechOutcome::NoMatch
        );
        assert_eq!(
            outcome_from_status(8, String::new()).unwrap(),
            SpeechOutcome::NoMatch
        );
        assert_eq!(
            outcome_from_status(4, String::new()).unwrap(),
            SpeechOutcome::NoMatch
        );
    }

    #[test]
    fn outcome_from_status_maps_user_canceled_to_cancelled() {
        use crate::contract::SpeechOutcome;
        // UserCanceled = 5（実際の WinRT 値。cursor 指摘で修正済み）。
        assert_eq!(
            outcome_from_status(5, String::new()).unwrap(),
            SpeechOutcome::Cancelled
        );
    }

    #[test]
    fn outcome_from_status_maps_language_mismatch_to_unsupported() {
        assert!(matches!(
            outcome_from_status(1, String::new()).unwrap_err(),
            SpeechRecognitionError::Unsupported
        ));
        assert!(matches!(
            outcome_from_status(2, String::new()).unwrap_err(),
            SpeechRecognitionError::Unsupported
        ));
    }

    #[test]
    fn outcome_from_status_maps_microphone_and_network_to_internal() {
        // GrammarCompilationFailure = 3, NetworkFailure = 9,
        // MicrophoneUnavailable = 10（実際の WinRT 値。cursor 指摘で修正済み）。
        assert!(matches!(
            outcome_from_status(3, String::new()).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition grammar")
        ));
        assert!(matches!(
            outcome_from_status(9, String::new()).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition network")
        ));
        assert!(matches!(
            outcome_from_status(10, String::new()).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition microphone")
        ));
    }

    #[test]
    fn outcome_from_status_maps_unknown_variant_to_internal() {
        // Unknown = 6（実際の WinRT 値。旧実装は誤って Cancelled へ写していた、
        // cursor 指摘で修正済み）。
        assert!(matches!(
            outcome_from_status(6, String::new()).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition")
        ));
    }

    #[test]
    fn outcome_from_status_maps_unknown_to_internal() {
        assert!(matches!(
            outcome_from_status(999, String::new()).unwrap_err(),
            SpeechRecognitionError::Internal("speech_recognition")
        ));
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    #[test]
    fn drive_reports_unsupported_via_finish_listen() {
        use fandhe_core::screens::speech_recognize::start_listening;

        let mut state = SpeechRecognizeState::default();
        start_listening(&mut state);
        let (sender, rx) = sender_with_channel();
        drive(
            &state,
            &sender,
            &crate::contract::UnsupportedSpeechRecognizer,
        );

        // 1 通目は `mark_listening`、2 通目は `finish_listen`。
        let mark = rx.try_recv().expect("mark_listening が送られている");
        mark(&mut state);
        assert_eq!(state.phase, ListenPhase::Listening);

        let finish = rx.try_recv().expect("finish_listen が送られている");
        finish(&mut state);
        assert_eq!(state.phase, ListenPhase::Idle);
        assert!(state.error.contains(UNAVAILABLE));
    }

    /// reset 後に届いた古い id の結果は何も完了させず、reset 後に始めた要求だけが完了する
    /// （Java 側 `abortPending` が結果を届けない前提と、reset 後の旧結果の遅延到着の両方で安全）。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn result_for_pre_reset_request_is_ignored() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = bridge::begin();
        bridge::reset();
        assert!(!bridge::deliver(before, error_from_code(5)));
        assert!(bridge::current_request_id().is_none());
        let after = bridge::begin();
        assert!(!bridge::deliver(before, error_from_code(5)));
        assert!(bridge::deliver(after, error_from_code(5)));
    }

    /// 同じ static slot を触るテストを直列にする。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 公開入口の要求は 1 件だけで、結果は 1 度だけ取れ、画面側が置き換え・横取りしない。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn public_request_is_exclusive_and_polled_once() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let public = bridge::begin_public().unwrap();
        // 進行中は公開入口の 2 件目も画面側も断る（BUSY）。
        assert!(bridge::begin_public().is_none());
        assert!(bridge::begin_screen().is_none());
        assert!(poll_speech_recognition(public).is_none());
        // 結果は 3 値のまま届く（キャンセルは Ok(Cancelled)）。
        assert!(bridge::deliver(public, error_from_code(4)));
        // 未取得の公開入口の結果を画面側が落とさない。
        assert!(bridge::begin_screen().is_none());
        assert_eq!(
            poll_speech_recognition(public),
            Some(Ok(crate::contract::SpeechOutcome::Cancelled))
        );
        assert!(poll_speech_recognition(public).is_none());
        // 取り出したあとは画面側が使える。
        assert!(bridge::begin_screen().is_some());
        bridge::reset();
    }

    /// 起床を捨てるだけの waker（画面の poll を直接確かめるテスト用）。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    struct PollWaker;
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    impl fandhe_runtime::RepaintWaker for PollWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    /// 画面の開始 → 結果の到着 → 公開入口の開始 → 画面の poll の順でも、画面は届いた結果をそのまま受け取り（lost にならない）、
    /// 公開入口もその後に自分の結果を受け取れる。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn public_begin_parks_unpolled_screen_result_for_screen() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let screen = bridge::begin_screen().unwrap();
        assert!(bridge::deliver(
            screen,
            Ok(crate::contract::SpeechOutcome::Recognized("a".to_string()))
        ));
        let public = bridge::begin_public().expect("画面の未取得の結果で詰まらない");
        assert_ne!(public, screen);
        // 受け取り待ちへ移した画面の id へ重ねて配送しても捨てられる。
        assert!(!bridge::deliver(screen, error_from_code(4)));
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(PollWaker));
        fandhe_runtime::request_slot::poll_and_finish_owned(
            &bridge::SLOT,
            &bridge::SCREEN_OWNER,
            &sender,
            |_| panic!("待機にはならない"),
            |s: &mut u8, o| {
                assert!(
                    matches!(&o, Ok(crate::contract::SpeechOutcome::Recognized(t)) if t == "a")
                );
                *s = 7;
                true
            },
            |_s: &mut u8| panic!("lost にならない"),
        );
        let mut state = 0u8;
        rx.try_recv().expect("画面の結果が送られる")(&mut state);
        assert_eq!(state, 7);
        assert_eq!(bridge::SCREEN_OWNER.current(), 0);
        assert!(bridge::SLOT.snapshot_of(screen).is_none());
        // 公開入口の結果は画面へ渡らず、公開入口が受け取る。
        assert!(bridge::deliver(public, error_from_code(4)));
        assert!(poll_speech_recognition(public).is_some());
        bridge::reset();
    }

    /// 画面が受け取らないまま残った受け取り待ちの結果は、画面の次の開始で解放される。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn parked_screen_result_is_released_by_next_screen_begin() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let screen = bridge::begin_screen().unwrap();
        assert!(bridge::deliver(
            screen,
            Ok(crate::contract::SpeechOutcome::Recognized("a".to_string()))
        ));
        let public = bridge::begin_public().unwrap();
        assert!(bridge::deliver(public, error_from_code(4)));
        assert!(poll_speech_recognition(public).is_some());
        let next = bridge::begin_screen().expect("公開入口が受け取った後は開始できる");
        assert!(bridge::SLOT.snapshot_of(screen).is_none());
        assert_eq!(bridge::SCREEN_OWNER.current(), next);
        bridge::SLOT.clear(next);
        bridge::SCREEN_OWNER.release(next);
        bridge::reset();
    }

    /// 画面の要求が進行中なら公開入口は busy で、画面の持ち主は変わらない。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn public_begin_is_busy_while_screen_request_is_in_flight() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let screen = bridge::begin_screen().unwrap();
        assert!(bridge::begin_public().is_none());
        assert_eq!(bridge::SCREEN_OWNER.current(), screen);
        bridge::reset();
    }

    /// 公開入口の届いた未取得の結果は、公開入口も画面も置き換えない。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn public_begin_keeps_unpolled_public_result() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let public = bridge::begin_public().unwrap();
        assert!(bridge::deliver(public, error_from_code(4)));
        assert!(bridge::begin_public().is_none());
        assert!(bridge::begin_screen().is_none());
        assert!(poll_speech_recognition(public).is_some());
        assert!(poll_speech_recognition(public).is_none());
        bridge::reset();
    }

    /// 画面の破棄は画面の要求だけを外す。開始待ち（権限確認中）・聞き取り中は OS へ停止を依頼し、
    /// 届いた結果・受け取り待ちの結果は止めずに捨て、公開入口の聞き取りは止めずに残す（#1741）。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn screen_release_stops_only_screen_request() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let stopped = std::cell::RefCell::new(Vec::new());
        let stop = |id: u64| stopped.borrow_mut().push(id);
        let waiting = bridge::begin_screen().unwrap();
        release_screen_with(stop);
        let listening = bridge::begin_screen().expect("開き直した画面が始められる");
        bridge::mark_started(listening);
        release_screen_with(stop);
        assert_eq!(*stopped.borrow(), vec![waiting, listening]);
        assert!(!bridge::deliver(listening, error_from_code(4)));

        let done = bridge::begin_screen().unwrap();
        assert!(bridge::deliver(done, error_from_code(4)));
        let public = bridge::begin_public().expect("画面の結果は受け取り待ちへ移る");
        release_screen_with(stop);
        assert!(bridge::SLOT.snapshot_of(done).is_none());
        assert_eq!(bridge::SCREEN_OWNER.current(), 0);
        assert_eq!(stopped.borrow().len(), 2, "公開入口の聞き取りは止めない");
        assert!(bridge::deliver(public, error_from_code(4)));
        assert_eq!(
            poll_speech_recognition(public),
            Some(Ok(crate::contract::SpeechOutcome::Cancelled))
        );
        bridge::reset();
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が画面の分を空ける（#1741）。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn screen_drop_is_registered() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        register_teardown();
        let screen = bridge::begin_screen().unwrap();
        assert!(bridge::deliver(screen, error_from_code(4)));
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(bridge::SCREEN_OWNER.current(), 0);
        assert!(bridge::SLOT.snapshot().is_none());
    }

    /// 1 ms 未満（ミリ秒に直すと 0）の上限は `InvalidInput`、端数は切り捨て、上限は丸める。
    #[test]
    fn clamp_max_listen_rejects_sub_millisecond_and_truncates() {
        use std::time::Duration;
        assert!(matches!(
            clamp_max_listen(Duration::ZERO),
            Err(SpeechRecognitionError::InvalidInput(_))
        ));
        assert!(matches!(
            clamp_max_listen(Duration::from_nanos(1)),
            Err(SpeechRecognitionError::InvalidInput(_))
        ));
        assert!(matches!(
            clamp_max_listen(Duration::from_micros(999)),
            Err(SpeechRecognitionError::InvalidInput(_))
        ));
        assert_eq!(
            clamp_max_listen(Duration::from_micros(1_999)),
            Ok(Duration::from_millis(1))
        );
        assert_eq!(
            clamp_max_listen(Duration::from_secs(3600)),
            Ok(Duration::from_millis(
                fandhe_core::screens::speech_recognize::MAX_LISTEN_MS
            ))
        );
    }

    /// reset で要求を失ったら、公開側は 1 度だけ失敗を返し、以後 `None`、再び開始できる。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn public_request_lost_by_reset_fails_once() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let begin = || bridge::begin_public();
        let id = begin().unwrap();
        assert!(poll_speech_recognition(id).is_none());
        bridge::reset();
        assert!(matches!(
            poll_speech_recognition(id),
            Some(Err(SpeechRecognitionError::Internal(_)))
        ));
        assert!(poll_speech_recognition(id).is_none());
        assert!(begin().is_some());
        bridge::reset();
    }

    /// 公開入口の要求を捨てると、公開入口も画面も再び開始できる。他人の id では何もしない。進行中かどうかを返す。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn discard_frees_slot_for_public_and_screen() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let begin_public = || bridge::begin_public();
        let id = begin_public().unwrap();
        assert_eq!(bridge::discard_public(id + 1), None);
        assert_eq!(bridge::discard_public(0), None);
        assert!(bridge::begin_screen().is_none());
        // 進行中で捨てると true（呼び出し側が OS へ停止を依頼する）。
        assert_eq!(bridge::discard_public(id), Some(true));
        // 進行中に捨てた id へ後から結果を送っても捨てられる。
        assert!(!bridge::deliver(id, error_from_code(5)));
        assert!(poll_speech_recognition(id).is_none());
        assert_eq!(bridge::discard_public(id), None);
        // 結果が未取得で捨てると false（停止は不要）。遅れて届いた結果は捨てられる。
        let id2 = begin_public().unwrap();
        assert!(bridge::deliver(id2, error_from_code(5)));
        assert_eq!(bridge::discard_public(id2), Some(false));
        assert!(!bridge::deliver(id2, error_from_code(5)));
        // 画面の id は公開入口から捨てられない。捨てたあと画面も開始できる。
        let screen = bridge::begin_screen().unwrap();
        assert_eq!(bridge::discard_public(screen), None);
        bridge::SLOT.clear(screen);
        bridge::SCREEN_OWNER.release(screen);
        assert!(begin_public().is_some());
        bridge::reset();
    }

    /// 同じ id を 2 スレッドが同時に poll しても、`Some` は合計 1 件で、成功と喪失が混ざらない。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn concurrent_poll_delivers_once() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..500 {
            bridge::reset();
            let id = bridge::begin_public().unwrap();
            assert!(bridge::deliver(id, error_from_code(4)));
            let barrier = std::sync::Barrier::new(2);
            let results: Vec<_> = std::thread::scope(|s| {
                let hs: Vec<_> = (0..2)
                    .map(|_| {
                        s.spawn(|| {
                            barrier.wait();
                            poll_speech_recognition(id)
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap()).collect()
            });
            assert_eq!(results.iter().filter(|r| r.is_some()).count(), 1);
            assert!(!results.iter().flatten().any(
                |r| matches!(r, Err(SpeechRecognitionError::Internal(m)) if m.ends_with("lost"))
            ));
        }
        bridge::reset();
    }

    /// 旧 id・公開入口でない id・0 の poll は `None`。
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    #[test]
    fn poll_of_unknown_id_is_none() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::reset();
        let old = bridge::begin_public().unwrap();
        bridge::reset();
        let new = bridge::begin_public().unwrap();
        assert!(poll_speech_recognition(0).is_none());
        assert!(poll_speech_recognition(old).is_none());
        assert!(poll_speech_recognition(new + 1).is_none());
        bridge::reset();
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    #[test]
    fn public_entry_is_unsupported_on_other_os() {
        assert_eq!(
            begin_speech_recognition(std::time::Duration::from_secs(1)),
            Err(SpeechRecognitionError::Unsupported)
        );
        assert!(!request_stop_speech_recognition(1));
        assert!(poll_speech_recognition(1).is_none());
        assert!(!discard_speech_recognition(1));
    }

    /// 聞き取り中の経過の反映を `p` の書き換えだけで済ませても、全再構築と同じ表示になる（ボタンは反映の前のまま、#844）。
    #[test]
    fn elapsed_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::speech_recognize::{self as screen, current_screen};
        let mut before = screen::SpeechRecognizeState::default();
        screen::start_listening(&mut before);
        screen::mark_listening(&mut before);
        assert_eq!(before.phase, screen::ListenPhase::Listening);
        let mut after = before.clone();
        screen::tick(&mut after, 1_000);
        assert_eq!(after.phase, screen::ListenPhase::Listening);
        let texts = paragraphs(&after);
        assert_ne!(texts, paragraphs(&before));
        let shown = render_headless(&current_screen(&before), &before);
        let mut patched = vec![shown[0].clone()];
        patched.extend(texts.iter().cloned());
        patched.extend(shown.into_iter().skip(1 + texts.len()));
        assert_eq!(render_headless(&current_screen(&after), &after), patched);
    }
}

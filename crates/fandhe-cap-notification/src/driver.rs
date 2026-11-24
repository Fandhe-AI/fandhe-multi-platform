//! Phase 11（親 #1003）型サンプル「通知」（Issue #1004）の effect ドライバ。
//! `fandhe_core::screens::notification_send`（端末依存ゼロ）の `pending` 要求を観測し、
//! `crate::contract::Notifier` で OS へローカル通知の表示を依頼して
//! `CompletionSender` 経由で結果を返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`secure_credential` と同型）。
//!
//! # 別スレッドで OS を呼ぶ理由
//!
//! macOS の `osascript`（子プロセス起動、最大 `crate::macos` の
//! `SEND_TIMEOUT` だけブロック）・Windows の WinRT Toast はいずれも
//! `ProxyApp::update`（UI スレッド）から直接呼ぶと画面が固まるため、
//! `fandhe-cap-secure-credential` の `driver.rs::drive` と同型に別スレッドへ逃がす。`notification_send`
//! （`fandhe-core` 側）は `Requested`/`Sending` の間は二重要求を防ぐため、
//! 複数要求の順序保証キュー（`fandhe-cap-tts` の `driver.rs`）は不要（常に高々 1 件）。
//!
//! # macOS が `UNUserNotificationCenter` を使わない理由
//!
//! `UNUserNotificationCenter` はアプリバンドル外（署名済み `.app` を経ないプロセス）
//! から呼ぶと例外で落ちる。本フレームワークの desktop 実行体は `cargo run` で
//! バンドル無しのまま起動するため使えない。`osascript display notification` は
//! バンドル無しでも動く代替経路（`crate::contract` の設計判断参照）。
//!
//! # iOS/Android: pull 型 `bridge`（OS の許可ダイアログはコールバック型、Issue #1005・#1006）
//!
//! iOS はバンドル化されたプロセスから起動するため `UNUserNotificationCenter` を
//! 使える（上記「macOS が使わない理由」と対照）。`requestAuthorizationWithOptions:`
//! （権限ダイアログ）は利用者の操作を待つため時間に上限がなく、`Notifier` trait
//! （同期呼び出し）+ ワーカースレッドでブロックする形は採れない。`fandhe-cap-biometric-auth` の
//! `driver.rs` の Apple 経路と同型（[`bridge`] は `fandhe-runtime/src/request_slot.rs::
//! RequestSlot` の facade、[`drive_callback`] が毎フレーム観測する pull 型）にする。
//! Android は `ActivityResultContracts.RequestPermission`（`POST_NOTIFICATIONS`、
//! Android 13+ のみ）が同じくコールバック型のため、iOS と同じ [`bridge`]/
//! [`drive_callback`] へ相乗りする（`fandhe-cap-biometric-auth` の `driver.rs` が Apple/Android で
//! `bridge` を共有しているのと同型、Issue #1006）。iOS/Android の分岐だけをこの形に
//! し、macOS/Windows/その他の既存 [`drive`]（スレッド + `Notifier`）は変えない。
//!
//! 前面表示（`willPresent`）で Banner + List を返す（`ios/fandhe_ios_notification.m`
//! 参照）が、それでも `Shown` は返さない: `willPresent` で表示オプションを返しても、
//! 実際にバナーが出るかは利用者の OS 通知設定（バナーをオフにしている等）次第で
//! 確かめられないため。画面の文言は既存の [`fandhe_core::screens::notification_send::
//! SUBMITTED_STATUS`]（「送信しました（表示されるかは OS の通知設定次第です）」）の
//! ままで、「表示しました」とは言い切らない。通知タップへの応答
//! （`didReceiveNotificationResponse`）は実装しない（タップ時はアプリが開くだけ、
//! 実装計画のスコープ外節参照）。Android も同様に `contentIntent`（`PendingIntent`）を
//! 設定しない（スコープ外、security.md A01 の観点でも mutable な `PendingIntent` を
//! 作らずに済む）。
//!
//! # Android: `Cancelled`（コード 1）は返らない（既知の制約）
//!
//! `ActivityResultContracts.RequestPermission` は「拒否」と「ダイアログを閉じた
//! だけ」をどちらも `granted == false` で返し区別できない（Android の契約上の制約、
//! mic-record の Android 実装と同じ理由）。そのため Android は [`outcome_from_code`]
//! の `Cancelled`（1）を使わず、非許可はすべて `PermissionDenied`（2）に倒す
//! （`docs/device/capabilities/notification.json` の android note にも明記）。
//!
//! 期限は設けない: 権限ダイアログの応答時間は利用者次第で、OS は completion を
//! 必ず呼ぶ契約（iOS の生体認証経路と同じ判断）。Android も同じ理由で期限を掛けない。
//!
//! # Web（wasm32、#1509）
//!
//! [`begin_notification`] / [`poll_notification`] / [`discard_notification`] の wasm32 分岐と、DOM 出力の画面用の
//! 同名の wasm32 版 `notification_send_effect`（`fandhe_platform_web::Applier` を受け取る）が [`bridge`] の同じ slot を使う
//! （`contract` の「Web（wasm32）」）。`Notification` の呼び出しは `web.rs`。画面は slot を進行中の印にだけ使い、
//! 確定したら空けてから書き戻す（DOM 出力の画面は毎フレーム effect を呼ばないため pull できない）。

use std::sync::Arc;

use crate::contract::Notifier;
use crate::contract::NotifyOutcome;
use crate::error::NotificationError;
use fandhe_core::screens::notification_send::{
    NotificationSendState, NotifyOutcome as CoreOutcome, finish_notify, mark_sending, take_request,
};

#[cfg(any(not(target_arch = "wasm32"), test))]
use fandhe_runtime::CompletionSender;

/// `NotificationError` を画面へ渡す文言へ変換する。`Unsupported` は固定文言へ畳み、
/// それ以外は `Display` の文言のみを転送する（`NotificationError` の内部構造は漏らさない、
/// security.md A09。タイトル・本文は `NotificationError` のどのバリアントにも含まれない、
/// `NotificationRequest::new` はタイトル・本文をエラーへ含めない設計）。
fn to_message(e: NotificationError) -> String {
    match e {
        NotificationError::Unsupported(_) => "この環境では通知を使えません".to_string(),
        other => other.to_string(),
    }
}

/// `crate::contract::NotifyOutcome` を core 側の 3 腕へ写す
/// （`fandhe-core` は `fandhe-device` に依存しないため、写像は本クレート側の責務）。
fn to_outcome(outcome: NotifyOutcome) -> CoreOutcome {
    match outcome {
        NotifyOutcome::Shown => CoreOutcome::Shown,
        NotifyOutcome::Submitted => CoreOutcome::Submitted,
        NotifyOutcome::Cancelled => CoreOutcome::Cancelled,
    }
}

/// 現在のプラットフォームに応じた `Notifier` 実装を返す。
///
/// macOS は [`crate::macos::OsascriptNotifier`]（初期化失敗時は
/// `UnsupportedNotifier` へ、ダミーの成功実装へは倒さない。`device-bridge-contracts.md`
/// の「6. 嘘の成功」参照）、Windows は `crate::windows::WindowsToastNotifier`。
/// それ以外（Linux・Web）は `UnsupportedNotifier`（Web は権限の要求が Promise を返すため、非同期の [`begin_notification`] を使う）。iOS/Android は [`bridge`]/
/// [`drive_callback`] 経由の別経路（モジュール doc 参照）のため本関数の対象外にする
/// （cfg を揃える、`device-bridge-contracts.md`「7. 対応表・権限」の cfg 一致チェック）。
/// 画面の状態型に依存しないため、フレームワークの外のアプリも使える入口。iOS / Android は権限ダイアログの結果を
/// コールバックで受けるため、[`NativeNotifier`]（結果が届くまで呼び出しスレッドを塞ぐ。UI スレッドから呼ばない）を返す。
/// 待ちを打ち切りたいときは [`begin_notification`] / [`poll_notification`] / [`discard_notification`] を使う。
pub fn platform_notification() -> Arc<dyn Notifier> {
    register_teardown();
    implementation()
}

fn implementation() -> Arc<dyn Notifier> {
    // iOS / Android は権限確認を含む非同期経路を、結果が届くまで塞ぐ同期の [`Notifier`] に包む。
    #[cfg(any(target_os = "ios", target_os = "android"))]
    return Arc::new(NativeNotifier);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    implementation_desktop()
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn implementation_desktop() -> Arc<dyn Notifier> {
    #[cfg(target_os = "macos")]
    {
        use crate::macos::OsascriptNotifier;
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn Notifier>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| match OsascriptNotifier::new() {
                Ok(n) => Arc::new(n),
                Err(_) => Arc::new(crate::contract::UnsupportedNotifier),
            })
            .clone()
    }
    #[cfg(target_os = "windows")]
    {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn Notifier>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| Arc::new(crate::windows::WindowsToastNotifier))
            .clone()
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    )))]
    {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<dyn Notifier>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| Arc::new(crate::contract::UnsupportedNotifier))
            .clone()
    }
}

/// `.m` 側の結果コード（`crate::ios::fandhe_rust_notification_outcome`
/// から渡される）、および Android 側の `NotificationHelper.RESULT_*` 定数
/// （`nativeOnNotificationResult`）→ 画面へ反映する結果の写像（iOS/Android 共通の
/// SSOT。cfg は付けず全ターゲットでコンパイル・テスト対象にする
/// （`fandhe-cap-biometric-auth` の `driver.rs::outcome_from_verification` と同じ理由。呼び出し元
/// （[`bridge::deliver`] 経由）は iOS/Android 限定だが、host（macOS/Windows/Linux）上の
/// `cargo test`/clippy でも失敗系を検証できるようにする）。
///
/// | コード | 状況（iOS） | 状況（Android） | 写像 |
/// |---|---|---|---|
/// | 0 | `addNotificationRequest` が error 無しで完了 | `notify()` が例外無しで完了
///     | `Ok(Submitted)` |
/// | 1 | 許可が未決定のまま閉じた（`requestAuthorization` が granted=NO かつ
///     `getNotificationSettings` で `authorizationStatus == NotDetermined`） |
///     **Android では出ない**（`ActivityResultContracts.RequestPermission` は
///     「拒否」と「閉じただけ」を区別できず、Android は非許可をすべてコード 2 へ
///     倒す。モジュール doc「Android: `Cancelled` は返らない」参照） | `Ok(Cancelled)` |
/// | 2 | 許可されていない（`Denied`） | 権限拒否・通知オフ（`areNotificationsEnabled`
///     が false）・チャンネルが `IMPORTANCE_NONE`・`SecurityException` |
///     `Err(PermissionDenied("notification"))` |
/// | 3 | `requestAuthorization` の error が非 nil | 権限ダイアログの `launch()` 自体が
///     例外を送出、または非前景での要求 | `Err(Internal("notification
///     authorization"))` |
/// | 4 | `addNotificationRequest` の error が非 nil | `notify()` が
///     `SecurityException` 以外の `RuntimeException` を送出 | `Err(Internal("notification
///     add"))` |
/// | 5 | **出ない** | 権限ダイアログ待ちの Activity 破棄（利用者のキャンセルではない。
///     公開側の poll や同期の待ちを止めたままにしないため破棄時に 1 回だけ確定する） |
///     `Err(Internal("notification interrupted"))` |
/// | それ以外 | 未知のコード | 未知のコード | `Err(Internal("notification"))`（偽の成功・
///     偽のキャンセルを作らない、`outcome_from_reply` と同じ方針） |
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn outcome_from_code(code: i32) -> Result<NotifyOutcome, NotificationError> {
    match code {
        0 => Ok(NotifyOutcome::Submitted),
        1 => Ok(NotifyOutcome::Cancelled),
        2 => Err(NotificationError::PermissionDenied("notification")),
        3 => Err(NotificationError::Internal("notification authorization")),
        4 => Err(NotificationError::Internal("notification add")),
        5 => Err(NotificationError::Internal("notification interrupted")),
        _ => Err(NotificationError::Internal("notification")),
    }
}

/// iOS/Android 共通: OS 側コールバックとの橋渡し（pull 型、`fandhe-runtime/src/request_slot.rs::
/// RequestSlot` の facade。モジュール doc 参照、`biometric_auth::bridge` と同型）。
///
/// 本機能専用の [`SLOT`](bridge::SLOT) を、画面 effect（`SCREEN_OWNER`）と公開入口（[`begin_notification`]・同期の
/// [`NativeNotifier`]、`PUBLIC`）が持ち主の印で分けて共有する（`consumer-app-structure.md` §8.2）。
/// 結果は OS の生の値（[`outcome_from_code`] の戻り値）で置き、画面用への写像（`to_outcome`・`to_message`）は
/// 画面が取り出すときに行う。ホストのテストでも slot の扱いを確かめるため、`test` でもコンパイルする（OS 呼び出しは含まない）。
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32", test))]
#[cfg_attr(
    not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) mod bridge {
    use crate::contract::{NotificationRequest, NotifyOutcome};
    use crate::error::NotificationError;

    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    pub(crate) type Outcome = Result<NotifyOutcome, NotificationError>;

    /// busy で断るときの失敗の識別子（先行の要求が進行中、または公開側の結果が未取得）。
    pub(crate) const BUSY: &str = "notification busy";
    /// 要求が失われた（Activity 再生成の `reset`）ときの失敗の識別子。
    pub(crate) const RESET: &str = "notification reset";

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面 effect が追う自分の分の要求。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求と、公開側の未取得の結果は置き換えない。自分の未取得の結果は置き換える。
    /// OS 側（iOS の completion・Android の `RequestTracker`）は同時に 1 要求しか持てず、後続が先行を置き換えても
    /// 先行の通知は取り消せない（キャンセルと返したのに後から表示される）ため、置き換えない。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。進行中の要求と自分の未取得の結果があれば `Internal(BUSY)`。画面側の届いた未取得の結果は
    /// 捨てずに画面の受け取り待ちへ移す。登録できたら `start` で OS へ依頼し、依頼自体の失敗は slot と印を空けて返す
    /// （結果は届かない）。ホストのテストが `start` を差し替えるため、OS 呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        request: &NotificationRequest,
        start: impl FnOnce(u64, &NotificationRequest) -> Result<(), NotificationError>,
    ) -> Result<u64, NotificationError> {
        let request_id = PUBLIC
            .begin(&SLOT, &SCREEN_OWNER)
            .ok_or(NotificationError::Internal(BUSY))?;
        if let Err(e) = start(request_id, request) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// OS からの結果（[`super::outcome_from_code`] 経由の生の `Result`）を置く（任意スレッド。実際には `.m` 側は
    /// main queue、Android は UI スレッドから呼ぶ契約、`src/ios.rs`/`android.rs` の doc 参照）。`request_id`
    /// 不一致・未登録・既に結果ありは捨てて `false`（先に届いたものだけを採る）。打ち切られた要求の遅れた結果は
    /// 持ち主がいないため、次の開始が置き換えて捨てる。
    pub(crate) fn deliver(request_id: u64, result: Outcome) -> bool {
        SLOT.deliver(request_id, result)
    }

    /// 失われた要求を公開側へ知らせる値。
    pub(crate) fn lost() -> Outcome {
        Err(NotificationError::Internal(RESET))
    }

    /// Android 専用: Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ばれる（`biometric_auth::
    /// bridge::reset` と同じ位置づけ）。[`SLOT`] はプロセス static のため Activity 再生成をまたいで残るが、画面状態
    /// （`NotificationSendState`）は再生成のたびに `Default`（`Idle`）で作り直される。保留中の要求は復元せず破棄し、
    /// 以後届く旧 `request_id` の [`deliver`] を無視させる。持ち主の印は残し、画面は次の poll で失敗に、公開側
    /// （同期の待ちを含む）は次の poll で失われた要求を 1 度だけ通知される。公開側の届いた未取得の結果は残し、そのまま
    /// 取り出させる（表示済みの通知を失敗にしない。`PublicEntry::reset`）。そのため権限ダイアログ待ちで旧 Activity の
    /// `detach` が先に中断（`Internal("notification interrupted")`）を届けていれば、公開側はその値を受け取る。
    /// 届く前に reset が走ったときだけ、失われた要求（`Internal("notification reset")`）になる。
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn reset() {
        PUBLIC.reset(&SLOT);
    }
}

/// OS へ提示を依頼する（iOS は `ios::present`、Android は
/// `android::request_notification`）。戻り値は「提示依頼を受理できたか」（`false` は
/// 呼び出し元が `Err(Internal("notification present"))` として畳む、
/// `biometric_auth::present` と同型）。
#[cfg(target_os = "ios")]
fn present(request_id: u64, title: &str, body: &str) -> bool {
    crate::ios::present(request_id, title, body)
}

#[cfg(target_os = "android")]
fn present(request_id: u64, title: &str, body: &str) -> bool {
    crate::android::request_notification(request_id, title, body)
}

/// 公開入口の OS 呼び出し（[`bridge::begin_public`] の `start`）。iOS・Android は提示依頼が受理されなければ
/// `Internal("notification present")`、Web は `web::begin_notify`（失敗の写像は `contract` の「Web（wasm32）」）。
#[cfg(any(target_os = "ios", target_os = "android"))]
fn start(
    request_id: u64,
    request: &crate::contract::NotificationRequest,
) -> Result<(), NotificationError> {
    if present(request_id, request.title(), request.body()) {
        Ok(())
    } else {
        Err(NotificationError::Internal("notification present"))
    }
}

#[cfg(target_arch = "wasm32")]
fn start(
    request_id: u64,
    request: &crate::contract::NotificationRequest,
) -> Result<(), NotificationError> {
    crate::web::begin_notify(request_id, request)
}

/// 画面を介さない同期入口（iOS・Android）。[`begin_notification`] と同じ経路で始め、結果が届くか要求が失われるまで
/// 呼び出しスレッドを塞ぐ（権限ダイアログは利用者次第のため期限は設けない）。UI スレッドから呼ばない。
/// 待ちの終わり方と打ち切り方は [`Notifier::notify`] の doc。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub struct NativeNotifier;

#[cfg(any(target_os = "ios", target_os = "android"))]
impl Notifier for NativeNotifier {
    fn notify(
        &self,
        request: &crate::contract::NotificationRequest,
    ) -> Result<NotifyOutcome, NotificationError> {
        register_teardown();
        let request_id = begin_notification(request)?;
        bridge::PUBLIC.wait(&bridge::SLOT, request_id, bridge::lost)
    }
}

/// 公開入口（iOS / Android）: 検査済みの通知を OS へ渡し（初回は権限ダイアログ）、結果を受け取るための要求 id を返す。
/// 結果は [`poll_notification`] で 1 度だけ取り出す。待ちを打ち切るときは [`discard_notification`] で捨てる
/// （同期の [`NativeNotifier`] は OS の完了まで待つ。打ち切れるのはこちら）。塞がないので UI スレッドから呼んでもよい。
///
/// - 進行中の要求（画面経由を含む）・自分の結果が未取得の間・失われた要求をまだ poll / discard で回収していない間は
///   `Internal("notification busy")` で断る（先行は置き換えない）
/// - 画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移して始める（画面はそのまま受け取る）
/// - 依頼自体の失敗は `Err(Internal("notification present"))`（結果は届かない）
/// - Web（wasm32）は押下に続く同期区間で呼ぶ（`requestPermission()` を同期で呼んでから戻る。写像は `contract` の
///   「Web（wasm32）」）。API が無い・secure context でない・同期例外は `Err` で、結果は届かない
/// - iOS・Android・Web 以外は `Unsupported`。macOS・Windows は同期の `platform_notification().notify` が OS の結果まで
///   待って戻るため、そちらを使う（Linux はどちらも `Unsupported`）
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
pub fn begin_notification(
    request: &crate::contract::NotificationRequest,
) -> Result<u64, NotificationError> {
    register_teardown();
    bridge::begin_public(request, start)
}

/// iOS・Android・Web 以外では成功へ倒さず `Unsupported`。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
pub fn begin_notification(
    request: &crate::contract::NotificationRequest,
) -> Result<u64, NotificationError> {
    register_teardown();
    let _ = request;
    Err(NotificationError::Unsupported("notification"))
}

/// [`begin_notification`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着（`None` のまま）なら OS はまだ進行中で、
/// 待てないときは [`discard_notification`] で打ち切る。旧 id・公開入口でない id・取り出し済み・捨てた id・0・
/// 対象外の OS は `None`。要求が失われた（Android の Activity 再生成）ときは `Err(Internal("notification reset"))` を 1 度だけ返す。
///
/// 打ち切った（`discard` した）要求は、OS 側で後から通知が出されうる（未確定）。そのため結果は届かない。
/// 並行して同じ id を poll しても、結果が二重に返ることはない。
pub fn poll_notification(request_id: u64) -> Option<Result<NotifyOutcome, NotificationError>> {
    register_teardown();
    #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, bridge::lost)
    }
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_notification`] の自分の要求を捨てて待ちを打ち切る。`request_id` が公開入口の現在の要求のときだけ `true`
/// （他人の id・取り出し済み・0・対象外の OS は `false`）。以後 [`poll_notification`] は `None`。
///
/// 外すのは受け取りの印だけ（OS が進行中なら slot は残す）で、権限ダイアログは閉じず、通知の依頼も取り消せない。
/// 捨てた要求は OS 側で後から通知が出されうる（未確定）。後から届いた結果は id で照合して捨て、新しい要求へ結びつけない。
/// OS がまだ進行中の間は、次の開始（画面・公開とも）は `Internal("notification busy")` で断られる（先行を置き換えないため）。
pub fn discard_notification(request_id: u64) -> bool {
    register_teardown();
    #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
    {
        bridge::PUBLIC.discard(&bridge::SLOT, request_id)
    }
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    {
        let _ = request_id;
        false
    }
}

/// 公開入口などの先行が進行中で、画面の依頼を受けられないときの表示。
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32", test))]
#[cfg_attr(
    not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
const BUSY_MESSAGE: &str = "他の通知の送信が処理中です。完了後にもう一度お試しください";

/// 依頼が失われた（Activity 再生成）ときの表示。
#[cfg(any(target_os = "ios", target_os = "android", test))]
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
const LOST_MESSAGE: &str = "通知の送信が中断されました。もう一度お試しください";

/// iOS/Android 共通: `notification_send` の要求 1 件を処理する effect ドライバ本体
/// （`biometric_auth::drive_callback` と同型）。先行（公開入口の要求）が進行中・未取得なら置き換えず、
/// 画面には処理中の失敗を返す。ホストのテストが OS 呼び出しを差し替えるため、提示（`present`）を引数で受ける。
#[cfg(any(target_os = "ios", target_os = "android", test))]
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
fn drive_callback(
    state: &NotificationSendState,
    sender: &CompletionSender<NotificationSendState>,
    present: fn(u64, &str, &str) -> bool,
) {
    use crate::contract::NotificationRequest as DeviceRequest;
    use fandhe_core::screens::notification_send::NotificationPhase;

    if let Some(request) = take_request(state) {
        let _ = sender.send(Box::new(mark_sending));
        let generation = request.generation;
        let Some(request_id) = bridge::begin_screen() else {
            let _ = sender.send(Box::new(move |s: &mut NotificationSendState| {
                finish_notify(s, generation, Err(BUSY_MESSAGE.to_string()));
            }));
            return;
        };
        match DeviceRequest::new(&request.title, &request.body) {
            Ok(validated) => {
                if !present(request_id, validated.title(), validated.body()) {
                    // 提示依頼自体が同期的に失敗した（completion は二度と来ない）。
                    bridge::deliver(
                        request_id,
                        Err(NotificationError::Internal("notification present")),
                    );
                }
            }
            Err(e) => {
                // 入力検証で弾かれた（通知 UI は開かない）。
                bridge::deliver(request_id, Err(e));
            }
        }
        return;
    }

    if state.phase != NotificationPhase::Sending {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &bridge::SCREEN_OWNER,
        sender,
        |_request_id| {},
        move |s: &mut NotificationSendState, raw| {
            // 反映できる状態か（`Idle` へ既に戻っていないか）を確かめてから
            // `finish_notify` し、反映できたときだけ `true` を返す（`RequestSlot`
            // 側がそれを見て `clear` する）。
            if s.phase != NotificationPhase::Idle {
                finish_notify(s, generation, raw.map(to_outcome).map_err(to_message));
                true
            } else {
                false
            }
        },
        // Activity 再生成で自分の要求が失われた。処理中のまま止めず失敗で終える（利用者のキャンセルではない）。
        move |s: &mut NotificationSendState| {
            if s.phase != NotificationPhase::Idle {
                finish_notify(s, generation, Err(LOST_MESSAGE.to_string()));
            }
        },
    );
}

/// `notification_send` の要求 1 件を処理して別スレッドで OS を呼び、完了を送る
/// （テストから任意の実装を差し込めるよう `notification_send_effect` 本体から切り出す）。
/// iOS/Android は [`drive_callback`] 経由、Web は `Applier` を受け取る別の effect のため対象外にする。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
fn drive(
    state: &NotificationSendState,
    sender: &CompletionSender<NotificationSendState>,
    notifier: Arc<dyn Notifier>,
) {
    let Some(request) = take_request(state) else {
        return;
    };

    // 起動済みマーキング（二重起動防止、`fandhe-cap-secure-credential` の `driver.rs::drive` と同型）。
    let _ = sender.send(Box::new(mark_sending));

    let generation = request.generation;
    let sender = sender.clone();
    std::thread::spawn(move || {
        let result = crate::contract::NotificationRequest::new(&request.title, &request.body)
            .and_then(|r| notifier.notify(&r))
            .map(to_outcome)
            .map_err(to_message);
        let _ = sender.send(Box::new(move |s: &mut NotificationSendState| {
            finish_notify(s, generation, result);
        }));
    });
}

/// `registry.rs` の `effect` 区画から `notification_send` 画面用に配線される
/// effect ドライバ（iOS/Android 版、モジュール doc「pull 型」節参照）。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn notification_send_effect(
    state: &NotificationSendState,
    sender: &CompletionSender<NotificationSendState>,
) {
    register_teardown();
    drive_callback(state, sender, present);
}

/// `registry.rs` の `effect` 区画から `notification_send` 画面用に配線される
/// effect ドライバ（iOS/Android/Web 以外版: macOS/Windows/Linux）。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
pub fn notification_send_effect(
    state: &NotificationSendState,
    sender: &CompletionSender<NotificationSendState>,
) {
    register_teardown();
    drive(state, sender, implementation());
}

/// Web の失敗を画面の文言へ写す。`Unsupported` は secure context の要件を添え、ほかは [`to_message`] と同じ。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_message(e: NotificationError) -> String {
    match e {
        NotificationError::Unsupported(_) => {
            "この環境では通知を使えません（https か localhost が必要）".to_string()
        }
        other => to_message(other),
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// DOM 出力の画面のマウントごとの発送済み世代。`mark_sending` はマイクロタスクへ退避されるため、その前の再描画
    /// （連打）でも同じ要求を観測する。同じ世代を二重に発送しない（2 回目の busy が本物の結果を上書きする）。マウント破棄で消す。
    static DISPATCHED: std::cell::RefCell<std::collections::HashMap<u64, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ通知を依頼する
/// （発送済み世代を `DISPATCHED` で覚える）。押下に続く同期区間で呼ぶため、`requestPermission()` の前に await を挟まない。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない）、確定したら slot と印を空けてから画面へ書き戻す。
/// 権限ダイアログの間にマウントが破棄されたら、後から許可されても通知を作らない。破棄済みマウントへの書き戻しは
/// `Applier::apply` が捨て、`finish_notify` は世代で古い結果を捨てる。
#[cfg(target_arch = "wasm32")]
pub fn notification_send_effect(
    state: &NotificationSendState,
    applier: &fandhe_platform_web::Applier<NotificationSendState>,
) {
    register_teardown();
    fandhe_platform_web::on_mount_release("notification", |mount_id| {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
    });
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    let mount_id = applier.mount_id();
    if DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation)) == Some(generation) {
        return;
    }
    applier.apply(mark_sending);
    let finish = move |applier: &fandhe_platform_web::Applier<NotificationSendState>,
                       result: Result<CoreOutcome, String>| {
        applier.apply(move |s| finish_notify(s, generation, result));
    };
    let parsed = match crate::contract::NotificationRequest::new(&request.title, &request.body) {
        Ok(r) => r,
        Err(e) => return finish(applier, Err(to_message(e))),
    };
    let Some(request_id) = bridge::begin_screen() else {
        return finish(applier, Err(BUSY_MESSAGE.to_string()));
    };
    let release = move || {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    };
    let done = applier.clone();
    let started = crate::web::start(
        &parsed,
        move || fandhe_platform_web::is_live(mount_id),
        move |result| {
            release();
            finish(&done, result.map(to_outcome).map_err(web_message));
        },
    );
    if let Err(e) = started {
        release();
        finish(applier, Err(web_message(e)));
    }
}

/// 登録表（`fandhe_runtime::teardown`）から呼ばれる薄いエイリアス（[`bridge::reset`] 参照。
/// `fandhe_cap_biometric_auth::driver::reset_pending_tracking` と同じ命名・位置づけ）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
}

#[cfg(test)]
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
mod tests {
    use super::*;
    use fandhe_core::screens::notification_send::{notify, set_body, set_title};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<NotificationSendState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<NotificationSendState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 常に `Submitted` を返すモック（正常系の写像を確認する）。
    struct AlwaysSubmittedNotifier;

    impl Notifier for AlwaysSubmittedNotifier {
        fn notify(
            &self,
            _request: &crate::contract::NotificationRequest,
        ) -> Result<NotifyOutcome, NotificationError> {
            Ok(NotifyOutcome::Submitted)
        }
    }

    /// 常に `Unsupported` を返すモック（固定文言への畳み込みを確認する）。
    struct UnsupportedMockNotifier;

    impl Notifier for UnsupportedMockNotifier {
        fn notify(
            &self,
            _request: &crate::contract::NotificationRequest,
        ) -> Result<NotifyOutcome, NotificationError> {
            Err(NotificationError::Unsupported("notification"))
        }
    }

    /// 常に `PermissionDenied` を返すモック（成功文言へ化けないことを確認する）。
    struct DeniedMockNotifier;

    impl Notifier for DeniedMockNotifier {
        fn notify(
            &self,
            _request: &crate::contract::NotificationRequest,
        ) -> Result<NotifyOutcome, NotificationError> {
            Err(NotificationError::PermissionDenied("notification"))
        }
    }

    #[test]
    fn drive_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        let state = NotificationSendState::default();
        drive(&state, &sender, Arc::new(AlwaysSubmittedNotifier));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_reports_submitted_status() {
        let (sender, rx) = sender_with_channel();
        let mut state = NotificationSendState::default();
        set_title(&mut state, "title".to_string());
        set_body(&mut state, "body".to_string());
        notify(&mut state);

        drive(&state, &sender, Arc::new(AlwaysSubmittedNotifier));
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        assert!(
            fandhe_core::screens::notification_send::take_request(&state).is_none(),
            "起動済みマーク後は take_request が None を返す"
        );
        rx.recv().expect("完了が送られる")(&mut state);
        assert_eq!(
            fandhe_core::screens::notification_send::status_text(&state),
            fandhe_core::screens::notification_send::SUBMITTED_STATUS
        );
    }

    #[test]
    fn drive_reports_unsupported_as_fixed_message() {
        let (sender, rx) = sender_with_channel();
        let mut state = NotificationSendState::default();
        set_title(&mut state, "title".to_string());
        notify(&mut state);

        drive(&state, &sender, Arc::new(UnsupportedMockNotifier));
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        rx.recv().expect("完了が送られる")(&mut state);
        assert_eq!(
            fandhe_core::screens::notification_send::error_text(&state),
            "失敗しました: この環境では通知を使えません"
        );
    }

    #[test]
    fn drive_empty_title_is_rejected_by_request_new() {
        // 画面側は空タイトルで要求を立てないが、直接要求を注入した場合でも
        // `NotificationRequest::new` の検証で弾かれることを確認する
        // （SSOT 方針: 検証は effect ドライバ側の 1 箇所に集約する）。
        let (sender, rx) = sender_with_channel();
        let mut state = NotificationSendState {
            title: "hello".to_string(),
            ..Default::default()
        };
        notify(&mut state);
        // タイトルを Requested 後に空へ書き換えて要求だけ不正にする。
        state.title = "   ".to_string();

        drive(&state, &sender, Arc::new(AlwaysSubmittedNotifier));
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        rx.recv().expect("完了が送られる")(&mut state);
        assert!(
            fandhe_core::screens::notification_send::error_text(&state).contains("入力が不正です")
        );
    }

    #[test]
    fn drive_reports_permission_denied_without_success_wording() {
        let (sender, rx) = sender_with_channel();
        let mut state = NotificationSendState::default();
        set_title(&mut state, "title".to_string());
        notify(&mut state);

        drive(&state, &sender, Arc::new(DeniedMockNotifier));
        rx.recv().expect("起動済みマークが送られる")(&mut state);
        rx.recv().expect("完了が送られる")(&mut state);
        let error = fandhe_core::screens::notification_send::error_text(&state);
        assert!(error.starts_with("失敗しました: "));
        assert!(!error.contains("送信しました"));
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("notification")
            .on_android_recreate(crate::reset_pending_tracking),
    );
}

/// [`outcome_from_code`] の単体テスト（iOS 専用の写像表、モジュール doc 参照）。
/// `outcome_from_code` 自体に cfg を付けていないため host（macOS/Windows/Linux）上の
/// `cargo test` で回せる（`biometric_auth::outcome_from_verification` と同じ理由）。
#[cfg(test)]
mod outcome_from_code_tests {
    use super::*;

    #[test]
    fn maps_zero_to_submitted() {
        assert!(matches!(outcome_from_code(0), Ok(NotifyOutcome::Submitted)));
    }

    #[test]
    fn maps_one_to_cancelled() {
        assert!(matches!(outcome_from_code(1), Ok(NotifyOutcome::Cancelled)));
    }

    #[test]
    fn maps_two_to_permission_denied() {
        assert!(matches!(
            outcome_from_code(2),
            Err(NotificationError::PermissionDenied("notification"))
        ));
    }

    #[test]
    fn maps_three_to_internal_authorization_error() {
        assert!(matches!(
            outcome_from_code(3),
            Err(NotificationError::Internal("notification authorization"))
        ));
    }

    #[test]
    fn maps_four_to_internal_add_error() {
        assert!(matches!(
            outcome_from_code(4),
            Err(NotificationError::Internal("notification add"))
        ));
    }

    #[test]
    fn maps_five_to_internal_interrupted_not_cancelled() {
        assert!(matches!(
            outcome_from_code(5),
            Err(NotificationError::Internal("notification interrupted"))
        ));
    }

    #[test]
    fn maps_unknown_codes_to_internal_error() {
        for code in [-1, 6, 42, i32::MAX] {
            assert!(
                matches!(
                    outcome_from_code(code),
                    Err(NotificationError::Internal("notification"))
                ),
                "code={code}"
            );
        }
    }

    /// `PermissionDenied` が `to_message` を通っても成功の文言にならないことを
    /// 固定する（実装計画 §5「PermissionDenied が to_message を通っても成功の
    /// 文言にならないこと」）。
    #[test]
    fn permission_denied_message_does_not_contain_success_wording() {
        let Err(e) = outcome_from_code(2) else {
            panic!("code=2 は Err のはず");
        };
        let message = to_message(e);
        assert!(!message.contains("送信しました"));
        assert!(!message.contains("表示しました"));
    }
}

/// 公開入口（begin / poll / discard と同期の待ち）の slot の扱い。OS 呼び出しを含まないためホストで走る。
#[cfg(test)]
mod bridge_tests {
    use super::bridge;
    use super::*;
    use crate::contract::NotificationRequest;
    use fandhe_core::screens::notification_send::NotificationPhase;

    /// `bridge` のプロセス共有 static を触るテストを直列化し、始める前に空へ戻す。
    static BRIDGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let g = BRIDGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::SLOT.reset();
        bridge::SCREEN_OWNER.release(bridge::SCREEN_OWNER.current());
        bridge::PUBLIC
            .owner()
            .release(bridge::PUBLIC.owner().current());
        g
    }

    fn req() -> NotificationRequest {
        NotificationRequest::new("t", "b").unwrap()
    }

    fn begin() -> Result<u64, NotificationError> {
        bridge::begin_public(&req(), |_, _| Ok(()))
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    const BUSY: NotificationError = NotificationError::Internal(bridge::BUSY);

    #[test]
    fn stale_request_id_is_dropped_and_second_deliver_ignored() {
        let _g = fresh();
        let id = begin().unwrap();
        assert!(!bridge::deliver(id + 1000, Ok(NotifyOutcome::Submitted)));
        assert_eq!(poll(id), None);
        assert!(bridge::deliver(id, outcome_from_code(2)));
        assert!(!bridge::deliver(id, Ok(NotifyOutcome::Submitted)));
        assert_eq!(
            poll(id),
            Some(Err(NotificationError::PermissionDenied("notification")))
        );
        assert_eq!(poll(id), None);
    }

    /// 先行が進行中・未取得の間は busy（旧版のように置き換えて先行を `Cancelled` にしない）。
    /// 提示依頼の失敗は slot を空けて返し、次を受け付ける。
    #[test]
    fn busy_while_in_flight_and_failed_present_frees_the_slot() {
        let _g = fresh();
        let first = begin().unwrap();
        assert_eq!(begin(), Err(BUSY));
        assert!(bridge::deliver(first, Ok(NotifyOutcome::Submitted)));
        assert_eq!(begin(), Err(BUSY));
        assert_eq!(poll(first), Some(Ok(NotifyOutcome::Submitted)));

        assert_eq!(
            bridge::begin_public(&req(), |_, _| Err(NotificationError::Internal(
                "notification present"
            ))),
            Err(NotificationError::Internal("notification present"))
        );
        assert!(bridge::SLOT.snapshot().is_none());
        assert!(begin().is_ok(), "依頼の失敗の後は次を受け付ける");
    }

    /// 提示へ渡すのは検査済みの要求のタイトルと本文で、id は登録した要求のもの。
    #[test]
    fn present_receives_the_registered_id_and_request() {
        let _g = fresh();
        let mut seen = None;
        let id = bridge::begin_public(&req(), |id, r| {
            seen = Some((id, r.title().to_string(), r.body().to_string()));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, Some((id, "t".to_string(), "b".to_string())));
    }

    /// 打ち切り: poll は `None` のまま戻れ、OS が進行中の間は次の開始が busy。後から届いた結果は捨て、
    /// 次の要求へ結びつかない。
    #[test]
    fn discard_gives_up_waiting_and_drops_the_late_result() {
        let _g = fresh();
        let first = begin().unwrap();
        assert_eq!(poll(first), None);
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, first));
        assert!(!bridge::PUBLIC.discard(&bridge::SLOT, first));
        assert_eq!(poll(first), None);
        assert_eq!(begin(), Err(BUSY));
        assert!(bridge::begin_screen().is_none());
        assert!(bridge::deliver(first, Ok(NotifyOutcome::Submitted)));
        let second = begin().expect("OS の完了後は次を受け付ける");
        assert_ne!(first, second);
        assert_eq!(poll(first), None);
        assert_eq!(poll(second), None, "古い結果が新しい要求へ結びつかない");
        assert!(bridge::deliver(second, Ok(NotifyOutcome::Cancelled)));
        assert_eq!(poll(second), Some(Ok(NotifyOutcome::Cancelled)));
    }

    /// 同期の待ち（`NativeNotifier` が使う `wait`）は、結果が届けば戻り、再生成の `reset` でも
    /// `Internal("notification reset")` で戻る。戻らなければ期限で落とす（テストを止めない）。
    #[test]
    fn sync_wait_returns_on_result_and_on_reset() {
        let _g = fresh();
        let wait = |id: u64| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(bridge::PUBLIC.wait(&bridge::SLOT, id, bridge::lost));
            });
            std::thread::sleep(std::time::Duration::from_millis(60));
            rx
        };
        let limit = std::time::Duration::from_secs(5);

        let id = begin().unwrap();
        let rx = wait(id);
        assert!(bridge::deliver(id, Ok(NotifyOutcome::Submitted)));
        assert_eq!(rx.recv_timeout(limit), Ok(Ok(NotifyOutcome::Submitted)));

        let id = begin().unwrap();
        let rx = wait(id);
        bridge::reset();
        assert_eq!(
            rx.recv_timeout(limit),
            Ok(Err(NotificationError::Internal(bridge::RESET)))
        );
        assert!(begin().is_ok());
    }

    /// 再生成の reset は、公開側の届いた未取得の結果を消さない（表示済みの通知や、先に届いた中断を失われた要求にしない）。
    #[test]
    fn reset_keeps_public_ready_result() {
        let _g = fresh();
        let id = begin().unwrap();
        assert!(bridge::deliver(id, outcome_from_code(5)));
        bridge::reset();
        assert_eq!(
            poll(id),
            Some(Err(NotificationError::Internal("notification interrupted")))
        );
    }

    /// 画面と公開入口は互いの進行中の要求を置き換えない。画面側の届いた未取得の結果は、公開入口の開始が
    /// 捨てずに画面の受け取り待ちへ移す。
    #[test]
    fn screen_and_public_exclude_each_other() {
        let _g = fresh();
        let screen = bridge::begin_screen().unwrap();
        assert_eq!(begin(), Err(BUSY));
        assert!(bridge::deliver(screen, Ok(NotifyOutcome::Submitted)));
        let public = begin().expect("画面の結果は退避して始める");
        assert_eq!(
            bridge::SLOT.snapshot_of(screen),
            Some(Some(Ok(NotifyOutcome::Submitted)))
        );
        assert!(bridge::begin_screen().is_none());
        assert!(bridge::deliver(public, Ok(NotifyOutcome::Cancelled)));
        // 公開側の未取得の結果は画面から守る。
        assert!(bridge::begin_screen().is_none());
        assert_eq!(poll(public), Some(Ok(NotifyOutcome::Cancelled)));
        assert!(bridge::begin_screen().is_some());
    }

    /// 画面側の 1 フレーム（`drive_callback`）。送られた更新を状態へ適用する。
    fn frame(s: &mut NotificationSendState, present: fn(u64, &str, &str) -> bool) {
        struct NoopWaker;
        impl fandhe_runtime::RepaintWaker for NoopWaker {
            fn wake(&self) {}
            fn wake_after(&self, _delay: std::time::Duration) {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive_callback(&s.clone(), &sender, present);
        while let Ok(apply) = rx.try_recv() {
            apply(s);
        }
    }

    static PRESENTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn counting_present(_id: u64, _t: &str, _b: &str) -> bool {
        PRESENTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }

    /// 送信ボタンを押した状態。
    fn requested() -> NotificationSendState {
        let mut s = NotificationSendState::default();
        fandhe_core::screens::notification_send::set_title(&mut s, "t".into());
        fandhe_core::screens::notification_send::notify(&mut s);
        s
    }

    /// 公開入口の要求が進行中なら、画面は OS を呼ばず処理中の失敗で終える（先行を置き換えない）。
    #[test]
    fn screen_request_is_busy_while_public_is_in_flight() {
        let _g = fresh();
        let public = begin().unwrap();
        let before = PRESENTED.load(std::sync::atomic::Ordering::SeqCst);
        let mut s = requested();
        frame(&mut s, counting_present);
        assert_eq!(PRESENTED.load(std::sync::atomic::Ordering::SeqCst), before);
        assert_eq!(s.phase, NotificationPhase::Idle);
        assert!(s.error.contains(BUSY_MESSAGE));
        assert!(bridge::SLOT.is_pending(public), "公開側の要求は残る");
    }

    /// 画面の要求が `reset` で失われたら、処理中のまま止まらず失敗で終え、持ち主の印も外す（キャンセルにはしない）。
    #[test]
    fn screen_request_fails_instead_of_hanging_when_slot_is_reset() {
        let _g = fresh();
        let mut s = requested();
        frame(&mut s, |_, _, _| true);
        assert_eq!(s.phase, NotificationPhase::Sending);
        bridge::reset();
        frame(&mut s, |_, _, _| true);
        assert_eq!(s.phase, NotificationPhase::Idle);
        assert!(s.error.contains(LOST_MESSAGE));
        assert!(s.status.is_empty());
        assert_eq!(bridge::SCREEN_OWNER.current(), 0);
    }

    /// 画面は取り出すときに生の結果を写す（成功は送信の文言、拒否は失敗の文言）。
    #[test]
    fn screen_maps_raw_result_when_taking_it() {
        let _g = fresh();
        let mut s = requested();
        frame(&mut s, |_, _, _| true);
        assert!(bridge::deliver(
            bridge::SCREEN_OWNER.current(),
            Ok(NotifyOutcome::Submitted)
        ));
        frame(&mut s, |_, _, _| true);
        assert_eq!(
            s.status,
            fandhe_core::screens::notification_send::SUBMITTED_STATUS
        );

        let mut s = requested();
        frame(&mut s, |_, _, _| true);
        assert!(bridge::deliver(
            bridge::SCREEN_OWNER.current(),
            outcome_from_code(2)
        ));
        frame(&mut s, |_, _, _| true);
        assert!(s.status.is_empty());
        assert!(
            s.error
                .contains(&to_message(NotificationError::PermissionDenied(
                    "notification"
                )))
        );
    }

    /// iOS・Android・Web 以外の公開入口は成功へ倒さない。
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    #[test]
    fn public_entry_is_unsupported_off_mobile() {
        assert_eq!(
            begin_notification(&req()),
            Err(NotificationError::Unsupported("notification"))
        );
        assert_eq!(poll_notification(1), None);
        assert!(!discard_notification(1));
    }
}

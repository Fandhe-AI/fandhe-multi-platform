//! Phase 11（端末機能の拡充ループ、親 #1117）型サンプル「連絡先選択」（Issue #1220 macOS）の
//! effect ドライバ。`fandhe_core::screens::contact_pick`（端末依存ゼロ）の要求を観測し、
//! 結果を `CompletionSender` 経由で返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。契約本体は
//! `crate::contract` のモジュール doc。
//!
//! # macOS / iOS: pull 型 `bridge`
//!
//! `CNContactPicker`（macOS）/ `CNContactPickerViewController`（iOS、Issue #1221）のデリゲートは非同期に届くため、`ContactPicker` トレイトを通さず
//! `biometric_auth` と同じ `fandhe-runtime/src/request_slot.rs::RequestSlot` の facade で受ける。
//! 画面への反映は毎フレーム [`drive_callback`] が行う。
//!
//! # Android（Issue #1222）
//!
//! `bridge` は macOS / iOS と共有。提示は `crate::android::request_contact_pick`、結果は
//! `nativeOnContactPickerResult` が Java のコード 0（選択）/ 1（キャンセル）/ 3（提示・
//! 読み取り失敗）で届ける（インテント経由なので 2 = 権限拒否は送られない）。Activity 再生成では
//! Java 側が要求 id を引き継いで結果を 1 度だけ届ける。再生成を伴わない破棄は Java 側が中断（3）を 1 度だけ届ける。
//! どちらも待ち手は機能 crate 自身で確定する。登録表（`fandhe_runtime::teardown`）が [`reset_pending_tracking`] を呼ぶ構成では、
//! 待ち手を先に `Internal` で戻し、引き継いだ結果は旧 id として捨てる。
//!
//! # macOS / iOS / Android 以外
//!
//! `UnsupportedContactPicker` 経由で `Unsupported` を画面へ出す（成功にしない）。
//!
//! # Web（wasm32）
//!
//! [`begin_contacts`] / [`poll_contacts`] / [`discard_contacts`] と、DOM 出力の画面用の同名の wasm32 版 `contact_pick_effect`
//! （`fandhe_platform_web::Applier` を受け取る）が同じ [`bridge`] を使う（`contract` の「Web（wasm32）」）。
//! Contact Picker API の呼び出しは本 crate の `web.rs`（#1511 で `fandhe-web-dom` から移した）。

use fandhe_core::screens::contact_pick::{ContactPickOutcome, ContactPickState};

use crate::contract::{PickedContact, validate_contact_name};
use crate::error::ContactsError;

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use crate::contract::ContactPicker;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
use fandhe_core::screens::contact_pick::{finish_pick, mark_picking, take_request};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `Result<PickedContact, ContactsError>` を画面用の結果へ畳む。表示文字列に名前は入らない
/// （`ContactsError` のメッセージは内部識別子のみ）。
fn to_outcome(result: Result<PickedContact, ContactsError>) -> ContactPickOutcome {
    match result {
        Ok(c) => ContactPickOutcome::Picked(c.display_name),
        Err(ContactsError::Cancelled) => ContactPickOutcome::Cancelled,
        Err(ContactsError::PermissionDenied) => ContactPickOutcome::PermissionDenied,
        Err(ContactsError::Unsupported) => ContactPickOutcome::Unsupported,
        Err(e) => ContactPickOutcome::Failed(e.to_string()),
    }
}

/// `.m` 側の生コード → 結果の写像（SSOT）。0 = 選択（名前なしは `Internal`、空名は
/// [`validate_contact_name`] が `Internal`）、1 = キャンセル、2 = 権限拒否、
/// 3（提示失敗）・4（iOS で提示先のシーンが切断された）と未知コード = `Internal`（偽のキャンセル・偽の成功を作らない）。
/// 呼び出し元は macOS / iOS / Android 限定のため、ホストでのテスト用に `cfg` は割らない。
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    allow(dead_code)
)]
pub(crate) fn outcome_from_code(
    code: i32,
    name: Option<String>,
) -> Result<PickedContact, ContactsError> {
    match code {
        0 => match name {
            Some(n) => validate_contact_name(n),
            None => Err(ContactsError::Internal("contact_picker name")),
        },
        1 => Err(ContactsError::Cancelled),
        2 => Err(ContactsError::PermissionDenied),
        3 => Err(ContactsError::Internal("contact_picker present")),
        4 => Err(ContactsError::Internal("contact_picker scene disconnected")),
        _ => Err(ContactsError::Internal("contact_picker outcome")),
    }
}

/// Web の画面へ出す案内（`SecurityError`・名前が取れない・呼び出しの失敗は移す前の `fandhe-web-dom` と同じ文言）。
#[cfg(any(target_arch = "wasm32", test))]
const WEB_SECURITY_TEXT: &str =
    "連絡先の呼び出しが許可されませんでした（ボタン操作・https が必要です）";
#[cfg(any(target_arch = "wasm32", test))]
const WEB_FAILED_TEXT: &str = "連絡先の呼び出しに失敗しました";
#[cfg(any(target_arch = "wasm32", test))]
const WEB_NAME_TEXT: &str = "連絡先の名前を取得できませんでした";
/// 公開入口・別の画面の要求が処理中のときの画面の案内。
#[cfg(any(target_arch = "wasm32", test))]
const WEB_BUSY_TEXT: &str = "他の連絡先の選択が処理中です。完了後にもう一度お試しください";

/// Web（`web.rs`）の確定・開始の失敗を画面の表示へ写す（画面の型を参照するのは `driver` だけ、
/// `consumer-app-structure.md` §8.1）。キャンセル・非対応はネイティブと共通の [`to_outcome`]、それ以外の失敗は固定の案内。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_screen_outcome(result: Result<PickedContact, ContactsError>) -> ContactPickOutcome {
    let text = match result {
        Err(e) if e == crate::web::SECURITY_FAILED => WEB_SECURITY_TEXT,
        Err(e) if e == bridge::BUSY => WEB_BUSY_TEXT,
        Err(ContactsError::Internal("contact_picker name" | "contact_picker empty name")) => {
            WEB_NAME_TEXT
        }
        Err(ContactsError::Internal(_)) => WEB_FAILED_TEXT,
        other => return to_outcome(other),
    };
    ContactPickOutcome::Failed(text.to_string())
}

/// OS コールバック・ブラウザの Promise との橋渡し（pull 型、`RequestSlot` の facade）。
///
/// Web では、画面 effect（`SCREEN`）と公開入口（[`begin_contacts`]、`PUBLIC`）が持ち主の印で分けて共有する
/// （`consumer-app-structure.md` §8.2）。Web の画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
/// ホストのテストでも Web の slot の扱いを確かめるため、`test` でもコンパイルする。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32",
    test
))]
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
pub(crate) mod bridge {
    #[cfg(not(target_arch = "wasm32"))]
    use crate::contract::PickedContact;
    use crate::error::ContactsError;
    #[cfg(not(target_arch = "wasm32"))]
    use fandhe_core::screens::contact_pick::ContactPickOutcome;

    #[cfg(any(target_arch = "wasm32", test))]
    use fandhe_runtime::request_slot::PublicEntry;
    use fandhe_runtime::request_slot::{RequestSlot, SlotOwner};

    /// macOS / iOS / Android: 画面へ反映する完了結果（`super::to_outcome` 後の形。移す前と同じ）。
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) type Outcome = ContactPickOutcome;
    /// Web: ブラウザの結果。公開入口 `poll_contacts` がそのまま返す（画面 effect は slot の結果を使わず、
    /// 確定をクロージャで受けて `web_screen_outcome` で写す）。
    #[cfg(target_arch = "wasm32")]
    pub(crate) type Outcome = Result<crate::contract::PickedContact, ContactsError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    /// 画面の effect が登録した要求の印。公開入口（`platform_contacts`・Web の `begin_contacts`）の完了を画面が取り込まないために使う。
    pub(crate) static SCREEN: SlotOwner = SlotOwner::new();
    /// Web の公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 進行中・公開側の未取得の結果があるときの失敗（`contract` の「Web（wasm32）」）。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) const BUSY: ContactsError = ContactsError::Internal("contact_picker busy");

    /// Web の画面側の開始。進行中の要求と公開側の未取得の結果は置き換えない（`None` は busy）。ピッカーはページから
    /// 閉じられず、置き換えても先行のピッカーは残るため。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// Web の公開入口の開始。進行中の要求と自分の未取得の結果があれば `Err(BUSY)`。登録できたら `start` でブラウザへ
    /// 依頼し、依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), ContactsError>,
    ) -> Result<u64, ContactsError> {
        let request_id = PUBLIC.begin(&SLOT, &SCREEN).ok_or(BUSY)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// Web の公開入口の要求が確定したときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済み（印が外れた）なら
    /// 結果を置かずに slot を空ける（名前を保持しない。`contract` の「Web（wasm32）」）。照合と置き場の操作は単一スレッドの
    /// wasm32 で poll・discard と交互に走らない。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }

    /// 画面用の提示直前に呼ぶ。戻り値の `request_id` を OS へ渡す（先行の要求は置き換える）。
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn begin() -> u64 {
        let id = SLOT.begin();
        SCREEN.adopt(id);
        id
    }

    /// OS からの結果を画面用へ変換して置く（main queue から届く契約）。`request_id` 不一致・
    /// 未登録・既に結果ありは捨てて `false`（古い世代・二重通知が成功へ化けない）。
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn deliver(request_id: u64, result: Result<PickedContact, ContactsError>) -> bool {
        SLOT.deliver(request_id, super::to_outcome(result))
    }

    /// Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ばれる。保留中の要求を捨て、以後届く旧
    /// `request_id` の [`deliver`] を不一致で無視させる（再生成前の待ち手は `Internal` で戻る）。
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn reset() {
        SLOT.reset()
    }
}

/// 登録表（`fandhe_runtime::teardown`）から呼ばれる薄いエイリアス（[`bridge::reset`] 参照）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn present(request_id: u64) -> bool {
    crate::apple::present(request_id)
}

#[cfg(target_os = "android")]
fn present(request_id: u64) -> bool {
    crate::android::request_contact_pick(request_id)
}

/// macOS / iOS / Android の effect ドライバ本体（`biometric_auth::drive_callback` と同型）。
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
fn drive_callback(state: &ContactPickState, sender: &CompletionSender<ContactPickState>) {
    use fandhe_core::screens::contact_pick::{PickPhase, finish_pick, mark_picking, take_request};

    if take_request(state).is_some() {
        let _ = sender.send(Box::new(mark_picking));
        let request_id = bridge::begin();
        if !present(request_id) {
            // 提示依頼自体が同期的に失敗した（コールバックは二度と来ない）。
            bridge::deliver(
                request_id,
                Err(ContactsError::Internal("contact_picker present")),
            );
        }
        return;
    }

    if state.phase != PickPhase::Picking {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &bridge::SCREEN,
        sender,
        |_request_id| {},
        move |s: &mut ContactPickState, outcome| {
            // `Idle` へ既に戻っていたら反映せず、`RequestSlot` を残す（clear しない）。
            if s.phase != PickPhase::Idle {
                finish_pick(s, generation, outcome);
                true
            } else {
                false
            }
        },
        // 自分の要求が公開入口に置き換えられた・破棄された。失敗を確定して画面を処理中のまま残さない。
        move |s: &mut ContactPickState| {
            finish_pick(
                s,
                generation,
                to_outcome(Err(ContactsError::Internal("contact_picker superseded"))),
            );
        },
    );
}

/// macOS / iOS / Android・Web 以外: `ContactPicker` トレイト経由の同期呼び出し。
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
fn drive(
    state: &ContactPickState,
    sender: &CompletionSender<ContactPickState>,
    picker: &dyn ContactPicker,
) {
    let Some(generation) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_picking));
    let outcome = to_outcome(picker.pick());
    let _ = sender.send(Box::new(move |s: &mut ContactPickState| {
        finish_pick(s, generation, outcome);
    }));
}

/// 入口。現在の OS の [`crate::contract::ContactPicker`] 実装を返す（画面の状態型に依存しないため、
/// フレームワークの外のアプリも使える）。macOS・iOS・Android は OS のピッカーがコールバック型のため、
/// 実装は pull 型 `bridge` へ要求を出して結果が届くまで呼び出しスレッドで待つ。
/// UI を駆動するスレッド（メインスレッド・Android の UI スレッド）から呼ばない（結果がそこへ届くため待ちが解けない）。
/// 画面の effect ドライバ（[`contact_pick_effect`]）と同じ `bridge` を共有するため、同時には使わない
/// （後から始めた要求が先の要求を置き換え、先の呼び出しは `Internal` で返る）。それ以外の OS は `Unsupported` 固定
/// （Web は同期で待てないため、[`begin_contacts`] / [`poll_contacts`] / [`discard_contacts`] を使う）。
pub fn platform_contacts() -> Box<dyn crate::contract::ContactPicker> {
    register_teardown();
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    return Box::new(BridgeContactPicker);
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
    Box::new(crate::contract::UnsupportedContactPicker)
}

/// `bridge` 経由でピッカーを出し、結果を同期で返す実装（[`platform_contacts`] 参照）。
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
struct BridgeContactPicker;

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
impl crate::contract::ContactPicker for BridgeContactPicker {
    fn pick(&self) -> Result<PickedContact, ContactsError> {
        // 画面の印は付けない（画面は自分の分だけを取り込む）。
        let request_id = bridge::SLOT.begin();
        if !present(request_id) {
            bridge::SLOT.clear(request_id);
            return Err(ContactsError::Internal("contact_picker present"));
        }
        loop {
            if let Some(outcome) = bridge::SLOT.take_ready(request_id) {
                return match outcome {
                    ContactPickOutcome::Picked(display_name) => Ok(PickedContact { display_name }),
                    ContactPickOutcome::Cancelled => Err(ContactsError::Cancelled),
                    ContactPickOutcome::PermissionDenied => Err(ContactsError::PermissionDenied),
                    ContactPickOutcome::Unsupported => Err(ContactsError::Unsupported),
                    ContactPickOutcome::Failed(_) => {
                        Err(ContactsError::Internal("contact_picker outcome"))
                    }
                };
            }
            // 置き換え・`reset`（Activity 再生成）で要求が消えたら待たない。
            if bridge::SLOT
                .snapshot()
                .is_none_or(|(id, _)| id != request_id)
            {
                return Err(ContactsError::Internal("contact_picker superseded"));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Web の公開入口。ピッカーを出し、要求 id を返す（`contract` の「Web（wasm32）」）。押下から続く同期区間で
/// `navigator.contacts.select()` を呼んでから戻る。結果は [`poll_contacts`] で 1 度だけ受け取る。画面 effect と同じ slot を
/// 共有し、どちらかが進行中・公開側の結果が未取得なら `Err(Internal("contact_picker busy"))`。非対応・secure context の外は
/// `Err(Unsupported)`、要求の組み立て・同期例外は `Err(Internal("contact_picker start"))`（どちらも結果は届かない）。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_contacts`] を使う）。
pub fn begin_contacts() -> Result<u64, ContactsError> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(crate::web::begin_public)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(ContactsError::Unsupported)
    }
}

/// [`begin_contacts`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// キャンセルは `Err(Cancelled)`、失敗は `Err(Internal)`（0 件の成功には畳まない）。wasm32 以外は常に `None`。
pub fn poll_contacts(request_id: u64) -> Option<Result<PickedContact, ContactsError>> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || {
            Err(ContactsError::Internal("contact_picker superseded"))
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_contacts`] の要求を捨てる。捨てたら `true`。ピッカーは閉じられないため記録を捨てるだけで、Promise が確定するまで
/// 次の [`begin_contacts`] は busy のまま（確定した結果は id で照合して捨て、名前を保持しない）。wasm32 以外は常に `false`。
pub fn discard_contacts(request_id: u64) -> bool {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.discard(&bridge::SLOT, request_id)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// `registry.rs` の `effect` 区画から `contact_pick` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn contact_pick_effect(state: &ContactPickState, sender: &CompletionSender<ContactPickState>) {
    register_teardown();
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    drive_callback(state, sender);
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
    drive(state, sender, &crate::contract::UnsupportedContactPicker);
}

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// マウントごとの発送済み世代で二重に発送しない（effect はマイクロタスクへ退避された書き戻しの後にも同じ世代を観測する）。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない。先行があれば「処理中」の失敗を表示する）、確定したら slot と印を
/// 空けてから画面へ書き戻す。破棄済みマウントへの書き戻しは `Applier::apply` が捨て、`finish_pick` は世代で古い結果を捨てる。
#[cfg(target_arch = "wasm32")]
pub fn contact_pick_effect(
    state: &ContactPickState,
    applier: &fandhe_platform_web::Applier<ContactPickState>,
) {
    register_teardown();
    crate::web::register_release();
    let Some(generation) = take_request(state) else {
        return;
    };
    if !crate::web::mark_dispatched(applier.mount_id(), generation) {
        return;
    }
    applier.apply(mark_picking);
    let Some(request_id) = bridge::begin_screen() else {
        let outcome = web_screen_outcome(Err(bridge::BUSY));
        applier.apply(move |s| finish_pick(s, generation, outcome));
        return;
    };
    let finish_with = move |applier: &fandhe_platform_web::Applier<ContactPickState>,
                            result: bridge::Outcome| {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN.release(request_id);
        let outcome = web_screen_outcome(result);
        applier.apply(move |s| finish_pick(s, generation, outcome));
    };
    let done = applier.clone();
    if let Err(e) = crate::web::start(move |r| finish_with(&done, r)) {
        finish_with(applier, Err(e));
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("contacts")
            .on_android_recreate(crate::reset_pending_tracking),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(name: &str) -> PickedContact {
        PickedContact {
            display_name: name.to_string(),
        }
    }

    #[test]
    fn to_outcome_maps_all_branches() {
        assert_eq!(
            to_outcome(Ok(picked("A"))),
            ContactPickOutcome::Picked("A".into())
        );
        assert_eq!(
            to_outcome(Err(ContactsError::Cancelled)),
            ContactPickOutcome::Cancelled
        );
        assert_eq!(
            to_outcome(Err(ContactsError::PermissionDenied)),
            ContactPickOutcome::PermissionDenied
        );
        assert_eq!(
            to_outcome(Err(ContactsError::Unsupported)),
            ContactPickOutcome::Unsupported
        );
        assert!(matches!(
            to_outcome(Err(ContactsError::Internal("x"))),
            ContactPickOutcome::Failed(_)
        ));
    }

    #[test]
    fn outcome_from_code_table() {
        assert_eq!(outcome_from_code(0, Some("A".into())).unwrap(), picked("A"));
        for bad in [
            outcome_from_code(0, None),
            outcome_from_code(0, Some(" ".into())),
        ] {
            assert!(matches!(bad, Err(ContactsError::Internal(_))));
        }
        assert!(matches!(
            outcome_from_code(1, None),
            Err(ContactsError::Cancelled)
        ));
        assert!(matches!(
            outcome_from_code(2, None),
            Err(ContactsError::PermissionDenied)
        ));
        for code in [3, -1, 99] {
            assert!(matches!(
                outcome_from_code(code, Some("A".into())),
                Err(ContactsError::Internal(_))
            ));
        }
        assert!(matches!(
            outcome_from_code(4, None),
            Err(ContactsError::Internal("contact_picker scene disconnected"))
        ));
    }

    /// 本物の `bridge` の static を触るテストを直列化し、slot と画面・公開側の印を空へ戻す。
    #[cfg(not(target_arch = "wasm32"))]
    fn fresh_bridge() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::SLOT.reset();
        bridge::SCREEN.release(bridge::SCREEN.current());
        bridge::PUBLIC
            .owner()
            .release(bridge::PUBLIC.owner().current());
        g
    }

    #[test]
    fn web_screen_texts_match_before_move() {
        use crate::web::{FAILED, SECURITY_FAILED, START_FAILED};
        let failed = |t: &str| ContactPickOutcome::Failed(t.to_string());
        assert_eq!(
            web_screen_outcome(Ok(picked("A"))),
            ContactPickOutcome::Picked("A".into())
        );
        assert_eq!(
            web_screen_outcome(Err(ContactsError::Cancelled)),
            ContactPickOutcome::Cancelled
        );
        assert_eq!(
            web_screen_outcome(Err(ContactsError::Unsupported)),
            ContactPickOutcome::Unsupported
        );
        assert_eq!(
            web_screen_outcome(Err(SECURITY_FAILED)),
            failed(WEB_SECURITY_TEXT)
        );
        assert_eq!(web_screen_outcome(Err(bridge::BUSY)), failed(WEB_BUSY_TEXT));
        for e in ["contact_picker name", "contact_picker empty name"] {
            assert_eq!(
                web_screen_outcome(Err(ContactsError::Internal(e))),
                failed(WEB_NAME_TEXT)
            );
        }
        for e in [
            FAILED,
            START_FAILED,
            ContactsError::Internal("contact_picker outcome"),
        ] {
            assert_eq!(web_screen_outcome(Err(e)), failed(WEB_FAILED_TEXT));
        }
    }

    // slot の値はホストでは画面用の形（wasm32 はブラウザの結果）。排他と照合は値の形に依らない。
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn web_public_and_screen_exclude_each_other() {
        let _g = fresh_bridge();
        let lost = || ContactPickOutcome::Failed("lost".into());
        // 開始の失敗は slot と印を空けて返す（結果は届かない）。
        assert_eq!(
            bridge::begin_public(|_| Err(ContactsError::Unsupported)),
            Err(ContactsError::Unsupported)
        );
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        assert_eq!(bridge::begin_public(|_| Ok(())), Err(bridge::BUSY));
        assert_eq!(bridge::begin_screen(), None);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        bridge::settle_public(id, ContactPickOutcome::Cancelled);
        // 未取得の結果がある間も busy。結果は 1 度だけ。
        assert_eq!(bridge::begin_screen(), None);
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, lost),
            Some(ContactPickOutcome::Cancelled)
        );
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);

        // 画面の進行中は公開側が busy。
        let screen = bridge::begin_screen().unwrap();
        assert_eq!(bridge::begin_public(|_| Ok(())), Err(bridge::BUSY));
        assert_eq!(bridge::begin_screen(), None);
        bridge::SLOT.clear(screen);
        bridge::SCREEN.release(screen);
    }

    // slot の値はホストでは画面用の形（wasm32 はブラウザの結果）。排他と照合は値の形に依らない。
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn web_discard_keeps_busy_until_settled() {
        let _g = fresh_bridge();
        let lost = || ContactPickOutcome::Failed("lost".into());
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert!(!bridge::PUBLIC.discard(&bridge::SLOT, id));
        // ピッカーは閉じられないため、確定までは次の開始を断る。
        assert_eq!(bridge::begin_public(|_| Ok(())), Err(bridge::BUSY));
        assert_eq!(bridge::begin_screen(), None);
        // 捨てた要求の確定は結果を置かずに slot を空ける（名前を保持しない）。誰にも返らない。
        bridge::settle_public(id, ContactPickOutcome::Picked("A".into()));
        assert_eq!(bridge::SLOT.snapshot(), None);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        let next = bridge::begin_public(|_| Ok(())).unwrap();
        assert_ne!(next, id);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, next, lost), None);
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, next));
    }

    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    #[test]
    fn stale_and_duplicate_delivery_never_becomes_success() {
        let _g = fresh_bridge();
        let id = bridge::begin();
        assert!(!bridge::deliver(id.wrapping_add(1), Ok(picked("A"))));
        assert!(bridge::deliver(id, Err(ContactsError::Cancelled)));
        // 二重通知は first-wins で、成功へ化けない。
        assert!(!bridge::deliver(id, Ok(picked("A"))));
        assert_eq!(
            bridge::SLOT.snapshot(),
            Some((id, Some(ContactPickOutcome::Cancelled)))
        );
        // 再生成後の遅延完了（reset 後の同じ id）も成功へ化けない。
        let id = bridge::begin();
        bridge::reset();
        assert!(!bridge::deliver(id, Ok(picked("A"))));
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    #[test]
    fn unsupported_is_reflected_not_success() {
        use fandhe_core::screens::contact_pick::{PickPhase, request_pick};
        use fandhe_runtime::RepaintWaker;
        use std::sync::Arc;
        struct NoopWaker;
        impl RepaintWaker for NoopWaker {
            fn wake(&self) {}
            fn wake_after(&self, _delay: std::time::Duration) {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, Arc::new(NoopWaker));
        let mut state = ContactPickState::default();
        request_pick(&mut state);
        contact_pick_effect(&state, &sender);
        while let Ok(apply) = rx.try_recv() {
            apply(&mut state);
        }
        assert_eq!(state.phase, PickPhase::Idle);
        assert!(state.picked.is_none());
        assert_eq!(
            state.error,
            fandhe_core::screens::contact_pick::UNSUPPORTED_TEXT
        );
    }
}

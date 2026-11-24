//! Phase 11（親 #114）型サンプル「物・サービスの決済」（Issue #541）の effect ドライバ。
//! `fandhe_core::screens::payment_request`（端末依存ゼロ）の要求を観測し、`contract.rs`
//! の [`PaymentSheet`] を呼んで結果を `CompletionSender` 経由で返す
//! （`screens/registry.rs` の `effect` 区画から呼ばれる契約）。契約と守る範囲は
//! `contract.rs` のモジュール doc を参照。
//!
//! - Android（Issue #1130 で骨格、#1131 で実装）: コールバック型のため pull 型 [`bridge`]
//!   （`RequestSlot` の facade）で毎フレーム [`drive_callback`] が結果を反映する。
//!   `android_payment_request::begin` が Google Pay API（TEST）を JNI で呼ぶ
//! - それ以外のネイティブ（macOS・Linux・Windows・iOS）は対応表で保留または非対応のため、同期で
//!   [`UnsupportedPaymentSheet`] を呼び「使えない」を表示する
//!
//! - Web（wasm32、#1510）: Payment Request API は Promise を返すため [`PaymentSheet`] は通らず、[`start_payment_check`] /
//!   [`start_payment`] / [`poll_payment`] の wasm32 分岐・[`discard_payment`] と、DOM 出力の画面用の同名の wasm32 版
//!   `payment_request_effect`（`fandhe_platform_web::Applier` を受け取る）が同じ `bridge` を共有する
//!   （`contract` の「Web（wasm32）」）。要求の発行は `web.rs`
//!
//! **dispatch はこれが最終形**で、後続の子は触らない。

use crate::contract::{PaymentOutcome, PaymentSheet, UnsupportedPaymentSheet};
use crate::error::PaymentRequestError;
use fandhe_core::screens::payment_request::{
    CoreOutcome, PaymentAction, PaymentRequestState, finish, mark_running, take_request,
};

#[cfg(any(not(target_arch = "wasm32"), test))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた `PaymentSheet` 実装を返す。
///
/// Android は Google Pay API がコールバック型のため `PaymentSheet` を実装せず、iOS・macOS は対応表で保留、
/// Windows は非対応のため、どの OS でもこの trait 経由は `Unsupported` 固定を返す。
/// 実際の確認・決済シートは [`start_payment_check`] / [`start_payment`] と [`poll_payment`] の組で行う（Android・Web）。
/// Web（wasm32）も Promise を返すためこの trait は通らず `Unsupported` を返す。
/// 画面の状態型に依存しない入口（`docs/architecture/consumer-app-structure.md` §8.2）。
pub fn platform_payment_request() -> std::sync::Arc<dyn PaymentSheet> {
    register_teardown();
    std::sync::Arc::new(UnsupportedPaymentSheet)
}

/// 公開入口 [`poll_payment`] が返す結果（画面の状態型に依存しない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentPoll {
    /// 支払いに使える。
    Available,
    /// テスト環境で承認された（決済の成立ではない）。
    TestAuthorized,
    /// キャンセル・中断。
    Cancelled,
    /// この環境では非対応（Google Pay が使えない Android・`canMakePayment()` が false か使えない Web・それ以外の OS）。
    Unsupported,
}

/// フレームワークの外のアプリ用: 「使えるか」の確認を OS へ依頼し、要求 id を返す。
/// 進行中、または結果が未取得の要求があれば `None`（置き換えない）。同期で失敗した場合も id を返し、失敗は [`poll_payment`] で受け取る。
/// 画面用の effect（[`payment_request_effect`]）と同じ slot を使うが、持ち主（`SlotOwner`）で分け、互いの要求を置き換えも横取りもしない（先行があれば後からの側が失敗または `None`）。
///
/// Web（wasm32）は `canMakePayment()` / `show()` を呼び出しの同期区間で呼ぶ（`show()` は transient activation が要るため、
/// 利用者の操作に続けて呼ぶ）。secure context でない・`PaymentRequest` が無い・構築や呼び出しの同期例外も id を返し、
/// 結果は [`poll_payment`] で 1 度だけ返る。[`discard_payment`] で捨てた要求の Promise が確定するまでも `None`。
pub fn start_payment_check() -> Option<u64> {
    register_teardown();
    start(PaymentAction::Check)
}

/// フレームワークの外のアプリ用: 決済シートの表示を OS へ依頼し、要求 id を返す。規則は [`start_payment_check`] と同じ。
pub fn start_payment() -> Option<u64> {
    register_teardown();
    start(PaymentAction::Pay)
}

#[cfg(target_arch = "wasm32")]
fn start(action: PaymentAction) -> Option<u64> {
    bridge::begin_public(
        matches!(action, PaymentAction::Pay),
        crate::web::begin_request,
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn start(action: PaymentAction) -> Option<u64> {
    let request_id = bridge::SLOT.try_begin_unless(|_| true)?;
    #[cfg(target_os = "android")]
    let started = crate::android::begin(request_id, matches!(action, PaymentAction::Pay));
    #[cfg(not(target_os = "android"))]
    let started: Result<(), PaymentRequestError> = Err(PaymentRequestError::Unsupported);
    if let Err(e) = started {
        let outcome = match action {
            PaymentAction::Check => check_outcome(Err(e)),
            PaymentAction::Pay => pay_outcome(Err(e)),
        };
        bridge::SLOT.deliver(request_id, outcome);
    }
    Some(request_id)
}

/// [`start_payment_check`] / [`start_payment`] の結果を取り出す。未着・別の id・取り出し済みは `None`。
/// 取り出すと要求は終わり、次の `start_*` を受け付ける。失敗は固定文言（内部名を出さない）。
/// Web（wasm32）は公開入口の要求の id だけを受け付け（画面の要求の id・捨てた id・0 は `None`）、`pagehide` で取り消された
/// 決済シートは `Ok(Cancelled)` を返す。`TestAuthorized` は承認後に `complete("success")` が解決したときだけで、決済の成立ではない。
pub fn poll_payment(request_id: u64) -> Option<Result<PaymentPoll, String>> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    let outcome = bridge::PUBLIC.poll(&bridge::SLOT, request_id, bridge::lost)?;
    #[cfg(not(target_arch = "wasm32"))]
    let outcome = bridge::SLOT.take_ready(request_id)?;
    Some(outcome.map(|o| match o {
        CoreOutcome::Available => PaymentPoll::Available,
        CoreOutcome::TestAuthorized => PaymentPoll::TestAuthorized,
        CoreOutcome::Cancelled => PaymentPoll::Cancelled,
        CoreOutcome::Unsupported => PaymentPoll::Unsupported,
    }))
}

/// [`start_payment_check`] / [`start_payment`] の自分の要求を捨てる（Web）。公開入口の現在の要求のときだけ `true` で、
/// 決済シートなら `abort()` で取り消しも依頼する（確認は取り消さない）。以後 [`poll_payment`] は `None`。
/// Promise が確定するまで次の開始（画面・公開とも）は `None` / 失敗のまま。確定した結果は id で照合して捨てる。
/// 取り消しが間に合わず承認された要求も `complete("success")` でシートを閉じてから捨てる（未確定。トークンは読まないので課金は起きない）。
/// wasm32 以外は `false`（Android は記録を捨てる手段を持たず、OS の結果が届くまで待つ）。
pub fn discard_payment(request_id: u64) -> bool {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::discard_public(request_id, crate::web::abort_public)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

/// 内部名を出さない固定文言（security.md A09）。
const FAILED_TEXT: &str = "決済シートを完了できませんでした";

fn check_outcome(result: Result<bool, PaymentRequestError>) -> Result<CoreOutcome, String> {
    match result {
        Ok(true) => Ok(CoreOutcome::Available),
        Ok(false) | Err(PaymentRequestError::Unsupported) => Ok(CoreOutcome::Unsupported),
        Err(_) => Err(FAILED_TEXT.to_string()),
    }
}

fn pay_outcome(result: Result<PaymentOutcome, PaymentRequestError>) -> Result<CoreOutcome, String> {
    match result {
        Ok(PaymentOutcome::TestAuthorized) => Ok(CoreOutcome::TestAuthorized),
        Ok(PaymentOutcome::Cancelled) => Ok(CoreOutcome::Cancelled),
        Err(PaymentRequestError::Unsupported) => Ok(CoreOutcome::Unsupported),
        Ok(PaymentOutcome::Failed) | Err(_) => Err(FAILED_TEXT.to_string()),
    }
}

/// OS 側コールバック・Promise の確定との橋渡し（Android・Web、pull 型、`RequestSlot` の facade）。
/// `deliver_*` は `android_payment_request` の JNI 受け口と `web.rs` が呼ぶ。
///
/// Web では画面 effect（`SCREEN_OWNER`）と公開入口（`PUBLIC`）が持ち主の印で分けて共有する（`consumer-app-structure.md` §8.2）。
/// 画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
#[cfg_attr(
    not(any(target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) mod bridge {
    use super::{CoreOutcome, PaymentOutcome, check_outcome, pay_outcome};
    use crate::error::PaymentRequestError;
    use fandhe_runtime::request_slot::RequestSlot;

    pub(crate) type Outcome = Result<CoreOutcome, String>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    /// 公開入口が追う自分の分の要求（Web。poll・discard の直列化を含む）。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) static PUBLIC: fandhe_runtime::request_slot::PublicEntry =
        fandhe_runtime::request_slot::PublicEntry::new();

    /// 画面側の開始（Web）。進行中の要求と公開側の未取得の結果は置き換えない。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn begin_screen() -> Option<u64> {
        super::SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始（Web）。進行中の要求と自分の未取得の結果があれば `None`（busy）。`start` が開始で失敗したら、
    /// その結果をこの id の結果として置く（poll で 1 度だけ返る。今の Android の start と同じ規則）。
    /// ホストのテストが `start` を差し替えるため、ブラウザ呼び出しを引数で受ける。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn begin_public(
        pay: bool,
        start: impl FnOnce(u64, bool) -> Result<(), crate::web::Settled>,
    ) -> Option<u64> {
        let request_id = PUBLIC.begin(&SLOT, &super::SCREEN_OWNER)?;
        if let Err(settled) = start(request_id, pay) {
            deliver_settled(request_id, settled);
        }
        Some(request_id)
    }

    /// Web の確定（または開始の失敗）を置き、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    /// 不一致・未登録・既に結果ありは捨てて `false`。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn deliver_settled(request_id: u64, settled: crate::web::Settled) -> bool {
        let delivered = match settled {
            crate::web::Settled::Check(r) => deliver_check(request_id, r),
            crate::web::Settled::Pay(r) => deliver_pay(request_id, r),
        };
        fandhe_runtime::request_repaint();
        delivered
    }

    /// Web の公開入口の discard。自分の要求を捨てたとき（自分の現在の要求のとき）だけ `abort` で取り消しを依頼する。
    /// 確定が届くまで slot は残り、次の開始は busy のまま。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn discard_public(request_id: u64, abort: impl FnOnce(u64)) -> bool {
        let discarded = PUBLIC.discard(&SLOT, request_id);
        if discarded {
            abort(request_id);
        }
        discarded
    }

    /// slot から要求が消えたときに公開側へ返す値（Web には再生成の reset が無く、通常は起きない）。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn lost() -> Outcome {
        Err(super::FAILED_TEXT.to_string())
    }

    /// 「使えるか」の結果を置く。不一致・未登録・既に結果ありは捨てて `false`。
    pub(crate) fn deliver_check(
        request_id: u64,
        result: Result<bool, PaymentRequestError>,
    ) -> bool {
        SLOT.deliver(request_id, check_outcome(result))
    }

    /// 「決済シート」の結果を置く。規則は [`deliver_check`] と同じ。
    pub(crate) fn deliver_pay(
        request_id: u64,
        result: Result<PaymentOutcome, PaymentRequestError>,
    ) -> bool {
        SLOT.deliver(request_id, pay_outcome(result))
    }

    /// Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ばれる。保留中の要求は復元せず破棄し、旧 `request_id`
    /// の完了を無視させる。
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

/// Web の確定を画面用の結果へ写す（公開入口・画面 effect の両方が使う）。
#[cfg(any(target_arch = "wasm32", test))]
fn settled_outcome(settled: crate::web::Settled) -> bridge::Outcome {
    match settled {
        crate::web::Settled::Check(r) => check_outcome(r),
        crate::web::Settled::Pay(r) => pay_outcome(r),
    }
}

/// 画面側の要求の持ち主印（公開入口の要求と同じ [`bridge::SLOT`] を共有するため、自分の分だけを追う）。
#[cfg(any(target_os = "android", target_arch = "wasm32", test))]
#[cfg_attr(
    not(any(target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
static SCREEN_OWNER: fandhe_runtime::request_slot::SlotOwner =
    fandhe_runtime::request_slot::SlotOwner::new();

/// Android 版の effect ドライバ本体。`begin` が `Err` なら依頼自体の失敗としてその場で結果を置く。
/// 公開入口の要求が進行中・未取得なら置き換えず、画面へ失敗を返す。
/// `begin` へ渡す第 2 引数は決済シートなら `true`（画面の型は OS 実装へ渡さない）。
#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn drive_callback(
    state: &PaymentRequestState,
    sender: &CompletionSender<PaymentRequestState>,
    slot: &'static fandhe_runtime::request_slot::RequestSlot<bridge::Outcome>,
    owner: &'static fandhe_runtime::request_slot::SlotOwner,
    begin: fn(u64, bool) -> Result<(), PaymentRequestError>,
) {
    use fandhe_core::screens::payment_request::PaymentPhase;

    if let Some(view) = take_request(state) {
        let _ = sender.send(Box::new(mark_running));
        let Some(request_id) = owner.begin_keeping_foreign(slot) else {
            let generation = view.generation;
            let _ = sender.send(Box::new(move |s: &mut PaymentRequestState| {
                finish(s, generation, Err(FAILED_TEXT.to_string()));
            }));
            return;
        };
        if let Err(e) = begin(request_id, matches!(view.action, PaymentAction::Pay)) {
            let outcome = match view.action {
                PaymentAction::Check => check_outcome(Err(e)),
                PaymentAction::Pay => pay_outcome(Err(e)),
            };
            slot.deliver(request_id, outcome);
        }
        return;
    }
    if state.phase != PaymentPhase::Running {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        slot,
        owner,
        sender,
        |_request_id| {},
        move |s: &mut PaymentRequestState, outcome| {
            if s.phase != PaymentPhase::Idle {
                finish(s, generation, outcome);
                true
            } else {
                false
            }
        },
        // Activity 再生成・公開入口で自分の要求が失われた。処理中のまま止めない。
        move |s: &mut PaymentRequestState| {
            finish(s, generation, Err(FAILED_TEXT.to_string()));
        },
    );
}

#[cfg(any(not(any(target_os = "android", target_arch = "wasm32")), test))]
fn drive_sync(
    state: &PaymentRequestState,
    sender: &CompletionSender<PaymentRequestState>,
    sheet: &dyn PaymentSheet,
) {
    let Some(view) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_running));
    let outcome = match view.action {
        PaymentAction::Check => check_outcome(sheet.can_make_payments()),
        PaymentAction::Pay => pay_outcome(sheet.request()),
    };
    let generation = view.generation;
    let _ = sender.send(Box::new(move |s: &mut PaymentRequestState| {
        finish(s, generation, outcome);
    }));
}

/// `registry.rs` から配線される effect ドライバ（Android: pull 型 bridge）。
#[cfg(target_os = "android")]
pub fn payment_request_effect(
    state: &PaymentRequestState,
    sender: &CompletionSender<PaymentRequestState>,
) {
    register_teardown();
    drive_callback(
        state,
        sender,
        &bridge::SLOT,
        &SCREEN_OWNER,
        crate::android::begin,
    );
}

/// `registry.rs` から配線される effect ドライバ（Android・Web 以外。常に「使えない」を表示する）。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
pub fn payment_request_effect(
    state: &PaymentRequestState,
    sender: &CompletionSender<PaymentRequestState>,
) {
    register_teardown();
    drive_sync(state, sender, platform_payment_request().as_ref());
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ `canMakePayment()` /
/// `show()` を呼ぶ（押下に続く同期区間の中で。`show()` は transient activation が要る）。effect はマイクロタスクへ退避されて
/// 同じ世代を再観測するため、マウントごとの発送済み世代で二重に発送しない。slot は進行中の印にだけ使い（公開入口と互いに
/// 置き換えない。先行があれば失敗を表示する）、確定したら slot と印を空けてから画面へ書き戻す。
/// 破棄済みマウントへの書き戻しは `Applier::apply` が捨てる。
#[cfg(target_arch = "wasm32")]
pub fn payment_request_effect(
    state: &PaymentRequestState,
    applier: &fandhe_platform_web::Applier<PaymentRequestState>,
) {
    register_teardown();
    crate::web::register_release();
    let Some(view) = take_request(state) else {
        return;
    };
    let generation = view.generation;
    let mount_id = applier.mount_id();
    if !crate::web::mark_dispatched(mount_id, generation) {
        return;
    }
    applier.apply(mark_running);
    let Some(request_id) = bridge::begin_screen() else {
        applier.apply(move |s| finish(s, generation, Err(FAILED_TEXT.to_string())));
        return;
    };
    let finish_with = move |applier: &fandhe_platform_web::Applier<PaymentRequestState>,
                            settled: crate::web::Settled| {
        bridge::SLOT.clear(request_id);
        SCREEN_OWNER.release(request_id);
        let outcome = settled_outcome(settled);
        applier.apply(move |s| finish(s, generation, outcome));
    };
    let done = applier.clone();
    let pay = matches!(view.action, PaymentAction::Pay);
    let started = crate::web::start_screen(mount_id, generation, pay, move |settled| {
        finish_with(&done, settled)
    });
    if let Err(settled) = started {
        finish_with(applier, settled);
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("payment-request")
            .on_android_recreate(crate::reset_pending_tracking),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe_core::screens::payment_request as screen;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    #[test]
    fn outcomes_cover_all_arms() {
        assert_eq!(check_outcome(Ok(true)), Ok(CoreOutcome::Available));
        assert_eq!(check_outcome(Ok(false)), Ok(CoreOutcome::Unsupported));
        assert_eq!(
            check_outcome(Err(PaymentRequestError::Unsupported)),
            Ok(CoreOutcome::Unsupported)
        );
        assert_eq!(
            check_outcome(Err(PaymentRequestError::Internal("payment_request failed"))),
            Err(FAILED_TEXT.to_string())
        );
        assert_eq!(
            pay_outcome(Ok(PaymentOutcome::TestAuthorized)),
            Ok(CoreOutcome::TestAuthorized)
        );
        assert_eq!(
            pay_outcome(Ok(PaymentOutcome::Cancelled)),
            Ok(CoreOutcome::Cancelled)
        );
        assert_eq!(
            pay_outcome(Ok(PaymentOutcome::Failed)),
            Err(FAILED_TEXT.to_string())
        );
        assert_eq!(
            pay_outcome(Err(PaymentRequestError::Unsupported)),
            Ok(CoreOutcome::Unsupported)
        );
        assert!(!FAILED_TEXT.contains("payment"));
    }

    fn run(sheet: &dyn PaymentSheet, press: fn(&mut PaymentRequestState)) -> PaymentRequestState {
        let mut s = PaymentRequestState::default();
        press(&mut s);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive_sync(&s, &sender, sheet);
        while let Ok(apply) = rx.try_recv() {
            apply(&mut s);
        }
        s
    }

    struct Stub(fn() -> Result<PaymentOutcome, PaymentRequestError>);
    impl PaymentSheet for Stub {
        fn can_make_payments(&self) -> Result<bool, PaymentRequestError> {
            (self.0)().map(|_| true)
        }
        fn request(&self) -> Result<PaymentOutcome, PaymentRequestError> {
            (self.0)()
        }
    }

    #[test]
    fn unsupported_host_never_succeeds() {
        for press in [screen::check, screen::pay] {
            let s = run(&UnsupportedPaymentSheet, press);
            assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
            assert!(s.error.is_empty());
        }
    }

    #[test]
    fn failure_goes_to_error() {
        let stub = Stub(|| Err(PaymentRequestError::Internal("payment_request failed")));
        for press in [screen::check, screen::pay] {
            let s = run(&stub, press);
            assert!(s.status.is_empty() && s.error.starts_with(screen::FAILED_PREFIX));
        }
    }

    #[test]
    fn cancelled_is_not_error() {
        let s = run(&Stub(|| Ok(PaymentOutcome::Cancelled)), screen::pay);
        assert_eq!(s.status, screen::CANCELLED_STATUS);
        assert!(s.error.is_empty());
    }

    /// フェイク begin を使い、独立 slot で bridge 経路を 1 フレームずつ進める。
    fn frame(
        s: &mut PaymentRequestState,
        slot: &'static fandhe_runtime::request_slot::RequestSlot<bridge::Outcome>,
        owner: &'static fandhe_runtime::request_slot::SlotOwner,
        begin: fn(u64, bool) -> Result<(), PaymentRequestError>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive_callback(s, &sender, slot, owner, begin);
        while let Ok(apply) = rx.try_recv() {
            apply(s);
        }
    }

    fn accept(_: u64, _: bool) -> Result<(), PaymentRequestError> {
        Ok(())
    }

    #[test]
    fn host_begin_shows_unsupported_never_success() {
        use crate::android::begin;
        for press in [screen::check, screen::pay] {
            static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
                fandhe_runtime::request_slot::RequestSlot::new();
            static OWNER: fandhe_runtime::request_slot::SlotOwner =
                fandhe_runtime::request_slot::SlotOwner::new();
            let mut s = PaymentRequestState::default();
            press(&mut s);
            frame(&mut s, &SLOT, &OWNER, begin);
            frame(&mut s, &SLOT, &OWNER, begin);
            assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
            assert!(s.error.is_empty());
            SLOT.reset();
        }
    }

    #[test]
    fn cancelled_via_bridge_is_not_error() {
        static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
            fandhe_runtime::request_slot::RequestSlot::new();
        static OWNER: fandhe_runtime::request_slot::SlotOwner =
            fandhe_runtime::request_slot::SlotOwner::new();
        let mut s = PaymentRequestState::default();
        screen::pay(&mut s);
        frame(&mut s, &SLOT, &OWNER, accept);
        let (id, _) = SLOT.snapshot().unwrap();
        assert!(SLOT.deliver(id, pay_outcome(Ok(PaymentOutcome::Cancelled))));
        frame(&mut s, &SLOT, &OWNER, accept);
        assert_eq!(s.status, screen::CANCELLED_STATUS);
        assert!(s.error.is_empty());
    }

    #[test]
    fn failure_permission_invalid_input_never_success() {
        type Case = (PaymentAction, Result<CoreOutcome, String>);
        let cases: [Case; 4] = [
            (PaymentAction::Pay, pay_outcome(Ok(PaymentOutcome::Failed))),
            (
                PaymentAction::Check,
                check_outcome(Err(PaymentRequestError::PermissionDenied)),
            ),
            (
                PaymentAction::Pay,
                pay_outcome(Err(PaymentRequestError::InvalidInput)),
            ),
            (
                PaymentAction::Check,
                check_outcome(Err(PaymentRequestError::Internal("payment_request failed"))),
            ),
        ];
        for (action, outcome) in cases {
            static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
                fandhe_runtime::request_slot::RequestSlot::new();
            static OWNER: fandhe_runtime::request_slot::SlotOwner =
                fandhe_runtime::request_slot::SlotOwner::new();
            let mut s = PaymentRequestState::default();
            match action {
                PaymentAction::Check => screen::check(&mut s),
                PaymentAction::Pay => screen::pay(&mut s),
            }
            frame(&mut s, &SLOT, &OWNER, accept);
            let (id, _) = SLOT.snapshot().unwrap();
            assert!(SLOT.deliver(id, outcome));
            frame(&mut s, &SLOT, &OWNER, accept);
            assert!(s.status.is_empty());
            assert!(s.error.starts_with(screen::FAILED_PREFIX));
            SLOT.reset();
        }
    }

    #[test]
    fn screen_does_not_replace_or_take_public_request() {
        static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
            fandhe_runtime::request_slot::RequestSlot::new();
        static OWNER: fandhe_runtime::request_slot::SlotOwner =
            fandhe_runtime::request_slot::SlotOwner::new();
        let public = SLOT.try_begin().expect("空き");
        let mut s = PaymentRequestState::default();
        screen::pay(&mut s);
        frame(&mut s, &SLOT, &OWNER, accept);
        // 画面は失敗で確定し、公開入口の要求はそのまま残る。
        assert!(s.error.starts_with(screen::FAILED_PREFIX));
        assert_eq!(SLOT.snapshot().map(|(id, _)| id), Some(public));
        assert!(SLOT.deliver(public, pay_outcome(Ok(PaymentOutcome::Cancelled))));
        frame(&mut s, &SLOT, &OWNER, accept);
        assert_eq!(SLOT.take_ready(public), Some(Ok(CoreOutcome::Cancelled)));
    }

    #[test]
    fn stale_request_id_is_dropped() {
        static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
            fandhe_runtime::request_slot::RequestSlot::new();
        static OWNER: fandhe_runtime::request_slot::SlotOwner =
            fandhe_runtime::request_slot::SlotOwner::new();
        let mut s = PaymentRequestState::default();
        screen::pay(&mut s);
        frame(&mut s, &SLOT, &OWNER, accept);
        let (id, _) = SLOT.snapshot().unwrap();
        let stale = id.wrapping_add(1);
        assert!(!SLOT.deliver(stale, pay_outcome(Ok(PaymentOutcome::TestAuthorized))));
        frame(&mut s, &SLOT, &OWNER, accept);
        assert_eq!(s.phase, screen::PaymentPhase::Running);
        assert!(s.status.is_empty() && s.error.is_empty());
        // first-wins: 2 回目の deliver は捨てる
        assert!(SLOT.deliver(id, pay_outcome(Ok(PaymentOutcome::Cancelled))));
        assert!(!SLOT.deliver(id, pay_outcome(Ok(PaymentOutcome::TestAuthorized))));
        frame(&mut s, &SLOT, &OWNER, accept);
        assert_eq!(s.status, screen::CANCELLED_STATUS);
    }

    #[test]
    fn reset_drops_pending_and_old_completion() {
        static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
            fandhe_runtime::request_slot::RequestSlot::new();
        static OWNER: fandhe_runtime::request_slot::SlotOwner =
            fandhe_runtime::request_slot::SlotOwner::new();
        let mut s = PaymentRequestState::default();
        screen::pay(&mut s);
        frame(&mut s, &SLOT, &OWNER, accept);
        let (id, _) = SLOT.snapshot().unwrap();
        SLOT.reset();
        assert!(!SLOT.deliver(id, pay_outcome(Ok(PaymentOutcome::TestAuthorized))));
        let mut fresh = PaymentRequestState::default();
        frame(&mut fresh, &SLOT, &OWNER, accept);
        assert!(fresh.status.is_empty() && fresh.error.is_empty());
    }

    #[test]
    fn ready_false_is_unsupported_not_available() {
        static SLOT: fandhe_runtime::request_slot::RequestSlot<bridge::Outcome> =
            fandhe_runtime::request_slot::RequestSlot::new();
        static OWNER: fandhe_runtime::request_slot::SlotOwner =
            fandhe_runtime::request_slot::SlotOwner::new();
        let mut s = PaymentRequestState::default();
        screen::check(&mut s);
        frame(&mut s, &SLOT, &OWNER, accept);
        let (id, _) = SLOT.snapshot().unwrap();
        assert!(SLOT.deliver(id, check_outcome(Ok(false))));
        frame(&mut s, &SLOT, &OWNER, accept);
        assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn public_entry_reports_unsupported_and_blocks_until_polled() {
        let _g = bridge_tests::fresh();
        let id = start_payment_check().expect("空きがあれば登録できる");
        assert!(start_payment().is_none(), "未取得の結果を置き換えない");
        assert_eq!(poll_payment(id.wrapping_add(1)), None);
        assert_eq!(poll_payment(id), Some(Ok(PaymentPoll::Unsupported)));
        assert_eq!(poll_payment(id), None);
        let id2 = start_payment().expect("取り出し後は受け付ける");
        assert_eq!(poll_payment(id2), Some(Ok(PaymentPoll::Unsupported)));
    }

    #[test]
    fn no_request_never_calls_os() {
        let s = PaymentRequestState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive_sync(&s, &sender, &Stub(|| Ok(PaymentOutcome::TestAuthorized)));
        assert!(rx.try_recv().is_err());
    }
}

/// Web の公開入口と画面が共有する `bridge` の規則（ホストで `start` / `abort` を差し替えて確かめる）。
#[cfg(test)]
mod bridge_tests {
    use super::*;
    use crate::web::Settled;

    /// プロセス static の `SLOT`・持ち主の印を触るテストを直列化し、始める前に空へ戻す。
    static BRIDGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(super) fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let g = BRIDGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        bridge::SLOT.reset();
        SCREEN_OWNER.release(SCREEN_OWNER.current());
        bridge::PUBLIC
            .owner()
            .release(bridge::PUBLIC.owner().current());
        g
    }

    fn accepted(_id: u64, _pay: bool) -> Result<(), Settled> {
        Ok(())
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    fn settle(id: u64, s: Settled) -> bool {
        bridge::deliver_settled(id, s)
    }

    #[test]
    fn public_result_is_taken_once_and_stale_id_is_dropped() {
        let _g = fresh();
        let id = bridge::begin_public(true, accepted).unwrap();
        assert_eq!(poll(id), None, "未着");
        assert!(
            !settle(id + 1, Settled::Pay(Ok(PaymentOutcome::TestAuthorized))),
            "旧・他の id は捨てる"
        );
        assert!(settle(id, Settled::Pay(Ok(PaymentOutcome::Cancelled))));
        assert_eq!(poll(id), Some(Ok(CoreOutcome::Cancelled)));
        assert_eq!(poll(id), None, "取り出しは 1 度だけ");
    }

    #[test]
    fn start_failure_is_returned_once_by_poll() {
        let _g = fresh();
        let id = bridge::begin_public(false, |_, _| {
            Err(Settled::Check(Err(PaymentRequestError::Unsupported)))
        })
        .expect("開始の失敗も id を返す");
        assert_eq!(poll(id), Some(Ok(CoreOutcome::Unsupported)));
        assert_eq!(poll(id), None);
        let id = bridge::begin_public(true, |_, _| Err(Settled::Pay(Ok(PaymentOutcome::Failed))))
            .unwrap();
        assert_eq!(poll(id), Some(Err(FAILED_TEXT.to_string())));
        assert!(
            bridge::begin_public(true, accepted).is_some(),
            "取り出し後は受け付ける"
        );
    }

    #[test]
    fn busy_while_pending_or_unfetched_including_screen() {
        let _g = fresh();
        let id = bridge::begin_public(true, accepted).unwrap();
        assert_eq!(bridge::begin_public(false, accepted), None);
        assert_eq!(bridge::begin_screen(), None, "公開側の進行中は画面も断る");
        settle(id, Settled::Check(Ok(true)));
        assert_eq!(
            bridge::begin_public(true, accepted),
            None,
            "未取得の結果を置き換えない"
        );
        assert_eq!(bridge::begin_screen(), None, "公開側の未取得の結果も守る");
        assert_eq!(poll(id), Some(Ok(CoreOutcome::Available)));

        let screen = bridge::begin_screen().expect("空けば画面が始められる");
        assert_eq!(
            bridge::begin_public(true, accepted),
            None,
            "画面の進行中は公開側を断る"
        );
        assert_eq!(
            poll(screen),
            None,
            "画面の要求の id は公開側の poll で取れない"
        );
        bridge::SLOT.clear(screen);
        SCREEN_OWNER.release(screen);
        assert!(bridge::begin_public(true, accepted).is_some());
    }

    #[test]
    fn discard_aborts_keeps_busy_until_settled_and_drops_late_result() {
        let _g = fresh();
        let id = bridge::begin_public(true, accepted).unwrap();
        let mut aborted = Vec::new();
        assert!(bridge::discard_public(id, |i| aborted.push(i)));
        assert_eq!(aborted, [id], "進行中の要求の取り消しを依頼する");
        assert_eq!(poll(id), None, "捨てた id は None");
        assert!(
            !bridge::discard_public(id, |i| aborted.push(i)),
            "2 度目は捨てない"
        );
        assert_eq!(aborted, [id], "捨てていない要求は取り消さない");
        assert_eq!(
            bridge::begin_public(true, accepted),
            None,
            "Promise の確定までは断る"
        );
        assert_eq!(bridge::begin_screen(), None, "画面も断る");
        // 取り消しが間に合わず承認された結果も、持ち主がいないので次の要求へ結びつけない。
        settle(id, Settled::Pay(Ok(PaymentOutcome::TestAuthorized)));
        let next = bridge::begin_public(true, accepted).unwrap();
        assert_ne!(next, id);
        assert_eq!(poll(next), None, "遅れた結果を新しい要求へ結びつけない");
    }

    #[test]
    fn discard_of_other_or_zero_id_does_nothing() {
        let _g = fresh();
        let id = bridge::begin_public(true, accepted).unwrap();
        let mut aborted = Vec::new();
        for other in [0, id + 1] {
            assert!(!bridge::discard_public(other, |i| aborted.push(i)));
        }
        assert!(aborted.is_empty());
        assert_eq!(poll(id), None, "自分の要求は残る");
    }

    #[test]
    fn settled_never_turns_failure_into_success() {
        assert_eq!(
            settled_outcome(Settled::Check(Ok(true))),
            Ok(CoreOutcome::Available)
        );
        assert_eq!(
            settled_outcome(Settled::Check(Ok(false))),
            Ok(CoreOutcome::Unsupported)
        );
        assert_eq!(
            settled_outcome(Settled::Pay(Ok(PaymentOutcome::TestAuthorized))),
            Ok(CoreOutcome::TestAuthorized)
        );
        for s in [
            Settled::Check(Err(PaymentRequestError::Internal("payment_request failed"))),
            Settled::Pay(Ok(PaymentOutcome::Failed)),
            Settled::Pay(Err(PaymentRequestError::Internal("payment_request failed"))),
        ] {
            assert_eq!(settled_outcome(s), Err(FAILED_TEXT.to_string()));
        }
        assert!(bridge::lost().is_err());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn discard_is_false_off_web() {
        assert!(!discard_payment(1));
        assert!(!discard_payment(0));
    }
}

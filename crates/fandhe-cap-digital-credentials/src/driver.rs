//! Phase 11（親 #186）型サンプル「デジタル身分証の提示要求」（Issue #958）の effect ドライバ。
//! `fandhe_core::screens::digital_credentials`（端末依存ゼロ）の要求を観測し、結果を
//! `CompletionSender` 経由で返す（`screens/registry.rs` の `effect` 区画から呼ばれる契約）。
//! 契約と守る範囲は `crate::contract` のモジュール doc を参照。
//!
//! 全ネイティブ OS（macOS・Linux・Windows・iOS・Android）は同期で `Unsupported` を返す。
//! **dispatch はこれが最終形**で、後続の子は触らない。ネイティブはワーカーを持たないため `RequestSlot` は使わない。
//! Web（wasm32、#1510）は `navigator.credentials.get()` が Promise を返すため本経路を通らず、wasm32 にだけ置く
//! `bridge`（`RequestSlot`）を [`begin_digital_credentials`] / [`poll_digital_credentials`] / [`discard_digital_credentials`] と、
//! DOM 出力の画面用の同名の wasm32 版 `digital_credentials_effect`（`fandhe_platform_web::Applier` を受け取る）が共有する
//! （`contract` の「Web（wasm32）」）。要求の発行は `web.rs`。

use crate::contract::{CredentialOutcome, FEATURE};
use crate::error::DigitalCredentialsError;
use fandhe_core::screens::digital_credentials::{
    CoreOutcome, DigitalCredentialsState, finish, mark_running, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// Web の要求の追跡（公開入口と DOM 出力の画面 effect が共有する 1 本の `RequestSlot`）。
/// 画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::CredentialOutcome;
    use crate::error::DigitalCredentialsError;

    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 確定した結果。
    pub(crate) type Outcome = Result<CredentialOutcome, DigitalCredentialsError>;

    /// busy のときに返す失敗。
    pub(crate) const BUSY: DigitalCredentialsError =
        DigitalCredentialsError::Internal("digital_credentials busy");

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面 effect が追う自分の分の要求。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求と公開側の未取得の結果は置き換えない。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。busy なら `Err(BUSY)`。`start` が要求を出す前に失敗したら slot と印を空けて返す（結果は届かない）。
    /// ホストのテストが `start` を差し替えるため、ブラウザ呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), DigitalCredentialsError>,
    ) -> Result<u64, DigitalCredentialsError> {
        let request_id = PUBLIC.begin(&SLOT, &SCREEN_OWNER).ok_or(BUSY)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 自分の要求を捨てる。捨てたとき（自分の現在の要求のとき）だけ `abort` で取り消しを依頼する。
    /// 取り消しの確定（`Cancelled`）が届くまで slot は残り、次の開始は busy のまま。
    pub(crate) fn discard_public(request_id: u64, abort: impl FnOnce(u64)) -> bool {
        let discarded = PUBLIC.discard(&SLOT, request_id);
        if discarded {
            abort(request_id);
        }
        discarded
    }

    /// slot から要求が消えたときに公開側へ返す値（Web には再生成の reset が無く、通常は起きない）。
    pub(crate) fn lost() -> Outcome {
        Err(DigitalCredentialsError::Internal(
            "digital_credentials failed",
        ))
    }
}

/// 内部名を出さない固定文言（security.md A09）。
const FAILED_TEXT: &str = "身分証の提示要求を完了できませんでした";

fn core_outcome(
    result: Result<CredentialOutcome, DigitalCredentialsError>,
) -> Result<CoreOutcome, String> {
    match result {
        Ok(CredentialOutcome::Responded) => Ok(CoreOutcome::Responded),
        Ok(CredentialOutcome::NotShared) => Ok(CoreOutcome::NotShared),
        Ok(CredentialOutcome::Cancelled) => Ok(CoreOutcome::Cancelled),
        Err(DigitalCredentialsError::Unsupported(_)) => Ok(CoreOutcome::Unsupported),
        Err(_) => Err(FAILED_TEXT.to_string()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn drive_sync(
    state: &DigitalCredentialsState,
    sender: &CompletionSender<DigitalCredentialsState>,
    result: fn() -> Result<CredentialOutcome, DigitalCredentialsError>,
) {
    let Some(view) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_running));
    let outcome = core_outcome(result());
    let generation = view.generation;
    let _ = sender.send(Box::new(move |s: &mut DigitalCredentialsState| {
        finish(s, generation, outcome);
    }));
}

/// ネイティブ OS での身分証の提示要求の結果。全ネイティブ OS は同期で `Unsupported`（Android は対応表で `possible`
/// のまま実装が無く、成功へは倒さない）。wasm32 も `Unsupported`（Promise のため [`begin_digital_credentials`] を使う）。
/// 画面の状態型に依存しない入口で、フレームワークの外のアプリも同じ結果を直接読める。
pub fn platform_digital_credentials() -> Result<CredentialOutcome, DigitalCredentialsError> {
    Err(DigitalCredentialsError::Unsupported(FEATURE))
}

/// 公開入口（Web）: 身分証の提示要求を出し、結果を受け取る要求 id を返す。結果は [`poll_digital_credentials`] で
/// 1 度だけ取り出す。`get()` は transient activation が要るため、利用者の操作（押下）に続く同期区間で呼ぶ。
/// 進行中（画面経由を含む）・自分の結果が未取得の間は `Err(Internal("digital_credentials busy"))`、事前判定で使えない・
/// `window` が無いときは `Err(Unsupported)`、判定自体の例外・乱数や `AbortController` を作れない・`get()` の同期例外は
/// `Err(Internal("digital_credentials failed"))`（いずれも結果は届かない）。`Ok(Responded)` は応答があったことだけで、
/// 中身は検証していない。wasm32 以外は `Unsupported`（全ネイティブ OS が非対応）。
pub fn begin_digital_credentials() -> Result<u64, DigitalCredentialsError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(crate::web::begin_request)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(DigitalCredentialsError::Unsupported(FEATURE))
    }
}

/// [`begin_digital_credentials`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着・旧 id・取り出し済み・捨てた id・0・
/// wasm32 以外は `None`。`pagehide` で取り消された要求は `Ok(Cancelled)` を返す。
pub fn poll_digital_credentials(
    request_id: u64,
) -> Option<Result<CredentialOutcome, DigitalCredentialsError>> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, bridge::lost)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_digital_credentials`] の自分の要求を捨て、進行中なら `abort()` で取り消しも依頼する。公開入口の現在の要求のときだけ
/// `true`。Promise が確定するまで次の開始は busy のまま（確定した結果は id で照合して捨てる）。wasm32 以外は `false`。
pub fn discard_digital_credentials(request_id: u64) -> bool {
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

/// `fandhe-gallery` の `screens/registry.rs` から配線される effect ドライバ。全ネイティブで常に「使えない」を表示する。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn digital_credentials_effect(
    state: &DigitalCredentialsState,
    sender: &CompletionSender<DigitalCredentialsState>,
) {
    drive_sync(state, sender, platform_digital_credentials);
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ `get()` を呼ぶ
/// （押下に続く同期区間の中で。transient activation が要る）。effect はマイクロタスクへ退避されて同じ世代を再観測するため、
/// マウントごとの発送済み世代で二重に発送しない。slot は進行中の印にだけ使い（公開入口と互いに置き換えない）、
/// 確定したら slot と印を空けてから画面へ書き戻す。破棄済みマウントへの書き戻しは `Applier::apply` が捨てる。
#[cfg(target_arch = "wasm32")]
pub fn digital_credentials_effect(
    state: &DigitalCredentialsState,
    applier: &fandhe_platform_web::Applier<DigitalCredentialsState>,
) {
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
    let finish_with = move |applier: &fandhe_platform_web::Applier<DigitalCredentialsState>,
                            result: bridge::Outcome| {
        let outcome = core_outcome(result);
        applier.apply(move |s| finish(s, generation, outcome));
    };
    let Some(request_id) = bridge::begin_screen() else {
        return finish_with(applier, Err(bridge::BUSY));
    };
    let release = move || {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    };
    let done = applier.clone();
    let started = crate::web::start_screen(mount_id, generation, move |result| {
        release();
        finish_with(&done, result);
    });
    if let Err(e) = started {
        release();
        finish_with(applier, e.for_screen());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    /// 起床しないだけの口（受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use fandhe_core::screens::digital_credentials as screen;

    #[test]
    fn outcomes_cover_all_arms() {
        assert_eq!(
            core_outcome(Ok(CredentialOutcome::Responded)),
            Ok(CoreOutcome::Responded)
        );
        assert_eq!(
            core_outcome(Ok(CredentialOutcome::NotShared)),
            Ok(CoreOutcome::NotShared)
        );
        assert_eq!(
            core_outcome(Ok(CredentialOutcome::Cancelled)),
            Ok(CoreOutcome::Cancelled)
        );
        assert_eq!(
            core_outcome(Err(DigitalCredentialsError::Unsupported(FEATURE))),
            Ok(CoreOutcome::Unsupported)
        );
        assert_eq!(
            core_outcome(Err(DigitalCredentialsError::Internal(
                "digital_credentials failed"
            ))),
            Err(FAILED_TEXT.to_string())
        );
        assert!(!FAILED_TEXT.contains("digital") && !FAILED_TEXT.contains("credential"));
    }

    fn run(
        result: fn() -> Result<CredentialOutcome, DigitalCredentialsError>,
    ) -> DigitalCredentialsState {
        let mut s = DigitalCredentialsState::default();
        screen::request(&mut s);
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive_sync(&s, &sender, result);
        while let Ok(apply) = rx.try_recv() {
            apply(&mut s);
        }
        s
    }

    #[test]
    fn unsupported_host_never_succeeds() {
        let s = run(|| Err(DigitalCredentialsError::Unsupported(FEATURE)));
        assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
        assert!(s.error.is_empty());
    }

    #[test]
    fn failure_goes_to_error_and_not_shared_does_not() {
        let s = run(|| {
            Err(DigitalCredentialsError::Internal(
                "digital_credentials failed",
            ))
        });
        assert!(s.status.is_empty() && s.error.starts_with(screen::FAILED_PREFIX));
        let s = run(|| Ok(CredentialOutcome::NotShared));
        assert_eq!(s.status, screen::NOT_SHARED_STATUS);
        assert!(s.error.is_empty());
    }

    #[test]
    fn no_request_sends_nothing() {
        let s = DigitalCredentialsState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
        drive_sync(&s, &sender, || Ok(CredentialOutcome::Responded));
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::*;

    /// プロセス static の `SLOT`・持ち主の印を触るテストを直列化し、始める前に空へ戻す。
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

    fn accepted(_id: u64) -> Result<(), DigitalCredentialsError> {
        Ok(())
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    #[test]
    fn public_result_is_taken_once_and_stale_id_is_dropped() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert_eq!(poll(id), None, "未着");
        assert!(
            !bridge::SLOT.deliver(id + 1, Ok(CredentialOutcome::Responded)),
            "旧・他の id は捨てる"
        );
        assert!(bridge::SLOT.deliver(id, Ok(CredentialOutcome::NotShared)));
        assert_eq!(poll(id), Some(Ok(CredentialOutcome::NotShared)));
        assert_eq!(poll(id), None, "取り出しは 1 度だけ");
    }

    #[test]
    fn busy_while_pending_or_unfetched_including_screen() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert_eq!(bridge::begin_public(accepted), Err(bridge::BUSY));
        assert_eq!(bridge::begin_screen(), None, "公開側の進行中は画面も断る");
        bridge::SLOT.deliver(id, Ok(CredentialOutcome::Cancelled));
        assert_eq!(bridge::begin_screen(), None, "公開側の未取得の結果も守る");
        assert_eq!(poll(id), Some(Ok(CredentialOutcome::Cancelled)));

        let screen = bridge::begin_screen().expect("空けば画面が始められる");
        assert_eq!(
            bridge::begin_public(accepted),
            Err(bridge::BUSY),
            "画面の進行中は公開側を断る"
        );
        bridge::SLOT.clear(screen);
        bridge::SCREEN_OWNER.release(screen);
        assert!(bridge::begin_public(accepted).is_ok());
    }

    #[test]
    fn discard_aborts_keeps_busy_until_settled_and_drops_late_result() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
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
            bridge::begin_public(accepted),
            Err(bridge::BUSY),
            "Promise の確定までは断る"
        );
        bridge::SLOT.deliver(id, Ok(CredentialOutcome::Responded));
        let next = bridge::begin_public(accepted).unwrap();
        assert_ne!(next, id);
        assert_eq!(poll(next), None, "遅れた結果を新しい要求へ結びつけない");
    }

    #[test]
    fn discard_of_other_or_zero_id_does_nothing() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        let mut aborted = Vec::new();
        for other in [0, id + 1] {
            assert!(!bridge::discard_public(other, |i| aborted.push(i)));
        }
        assert!(aborted.is_empty());
        assert_eq!(poll(id), None, "自分の要求は残る");
    }

    #[test]
    fn start_failure_frees_slot() {
        let _g = fresh();
        let unsupported = DigitalCredentialsError::Unsupported(FEATURE);
        assert_eq!(bridge::begin_public(|_| Err(unsupported)), Err(unsupported));
        assert!(bridge::begin_public(accepted).is_ok());
    }

    #[test]
    fn busy_on_screen_is_a_failure_not_a_success() {
        assert_eq!(
            core_outcome(Err(bridge::BUSY)),
            Err(FAILED_TEXT.to_string())
        );
        assert!(bridge::lost().is_err());
    }

    #[test]
    fn public_entries_are_unsupported_off_web() {
        assert_eq!(
            begin_digital_credentials(),
            Err(DigitalCredentialsError::Unsupported(FEATURE))
        );
        assert_eq!(poll_digital_credentials(1), None);
        assert!(!discard_digital_credentials(1));
    }
}

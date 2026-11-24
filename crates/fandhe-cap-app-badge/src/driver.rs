//! Phase 11（親 #1141）型サンプル「バッジの設定」（Issue #1360）の effect ドライバ。
//! `fandhe_core::screens::app_badge_set`（端末依存ゼロ）の要求を観測し、値を
//! `crate::contract::BadgeValue` で検査してから OS へ渡し、結果を `CompletionSender`
//! 経由で返す（`screens/registry.rs` の `effect` 区画から呼ばれる契約、`fandhe-cap-photo-library` の `driver.rs`
//! と同型）。契約と守る範囲は `fandhe_cap_app_badge` のモジュール doc を参照。
//!
//! - iOS（#1361）/ Android（#1362）: コールバック型のため pull 型 [`bridge`]（`RequestSlot`
//!   の facade）で毎フレーム `drive_callback` が結果を反映する。画面の外の入口（同期の [`platform_app_badge`] と
//!   打ち切れる [`begin_app_badge`] / [`poll_app_badge`] / [`discard_app_badge`]）も同じ slot を使う。各 OS モジュールが実装済み。
//!   **dispatch はここで最終形にしてあり、
//!   後続 issue は OS 別モジュールだけを埋める**
//! - Web（wasm32、#1509）: [`begin_app_badge`] 系の wasm32 分岐と DOM 出力の画面用の同名の wasm32 版 `app_badge_set_effect`
//!   （`fandhe_platform_web::Applier` を受け取る）が同じ `bridge` を使う。`setAppBadge` の呼び出しは `web.rs`
//! - macOS / Windows / それ以外: [`AppBadge`] を UI スレッドで同期に呼ぶ。Linux は
//!   `UnsupportedAppBadge` で「非対応」を表示する

use crate::contract::{BadgeOutcome, BadgeValue};
use crate::error::AppBadgeError;
use fandhe_core::screens::app_badge_set::{
    AppBadgeSetState, CoreOutcome, OUT_OF_RANGE_MESSAGE, finish_set, mark_setting, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// `AppBadgeError` を画面用の結果へ写像する。内部構造は出さず固定文言だけにする
/// （security.md A09）。`value` は 0 の成功を「消去」の文言に分けるために使う。
fn to_outcome(
    value: u32,
    result: Result<BadgeOutcome, AppBadgeError>,
) -> Result<CoreOutcome, String> {
    match result {
        Ok(BadgeOutcome::Submitted) if value == 0 => Ok(CoreOutcome::Cleared),
        Ok(BadgeOutcome::Submitted) => Ok(CoreOutcome::Submitted),
        Ok(BadgeOutcome::Cancelled) => Ok(CoreOutcome::Cancelled),
        Err(AppBadgeError::PermissionDenied) => Ok(CoreOutcome::Denied),
        Err(AppBadgeError::Unsupported) => Ok(CoreOutcome::Unsupported),
        Err(AppBadgeError::InvalidInput) => Err(OUT_OF_RANGE_MESSAGE.to_string()),
        Err(_) => Err("OS のバッジ設定に失敗しました".to_string()),
    }
}

/// OS 側コールバックとの橋渡し（iOS / Android、pull 型、`RequestSlot` の facade）。notification とは共有しない本機能専用。
///
/// 本機能専用の [`SLOT`](bridge::SLOT) を、画面 effect（`SCREEN_OWNER`）と公開入口（[`begin_app_badge`]・同期の
/// [`platform_app_badge`]、`PUBLIC`）が持ち主の印で分けて共有する（`consumer-app-structure.md` §8.2）。
/// 結果は依頼した値と OS の生の結果で置き、画面用への写像（`to_outcome`）は画面が取り出すときに行う。
/// Web は画面 effect が slot を進行中の印にだけ使い、結果は slot に置かず画面へ直接返す（DOM 出力の画面は毎フレーム
/// effect を呼ばないため pull できない）。
/// ホストのテストでも slot の扱いを確かめるため、`test` でもコンパイルする（OS 呼び出しは含まない）。
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32", test))]
#[cfg_attr(
    not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) mod bridge {
    use crate::contract::{BadgeOutcome, BadgeValue};
    use crate::error::AppBadgeError;

    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 依頼した値と OS の生の結果。画面用への写像は取り出す側が行う。
    pub(crate) type Outcome = (u32, Result<BadgeOutcome, AppBadgeError>);

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面 effect が追う自分の分の要求。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求と、公開側の未取得の結果は置き換えない。自分の未取得の結果は置き換える。
    /// OS 側（iOS の completion・Android の `RequestTracker`）は同時に 1 要求しか持てず、後続が先行を置き換えても
    /// 先行の設定は取り消せない（失敗を返したのに後から効く）ため、置き換えない。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。進行中の要求と自分の未取得の結果があれば `None`（busy）。画面側の届いた未取得の結果は
    /// 捨てずに画面の受け取り待ちへ移す。登録できたら `start` で OS へ依頼し、依頼自体の失敗は slot と印を空けて返す
    /// （結果は届かない）。ホストのテストが `start` を差し替えるため、OS 呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        value: BadgeValue,
        start: impl FnOnce(u64, BadgeValue) -> Result<(), AppBadgeError>,
    ) -> Result<u64, AppBadgeError> {
        let request_id = PUBLIC
            .begin(&SLOT, &SCREEN_OWNER)
            .ok_or(AppBadgeError::Internal)?;
        if let Err(e) = start(request_id, value) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// OS からの結果を置く。`request_id` 不一致・未登録・既に結果ありは捨てて `false`（先に届いたものだけを採る）。
    /// 打ち切られた要求の遅れた結果は持ち主がいないため、次の開始が置き換えて捨てる。
    pub(crate) fn deliver(
        request_id: u64,
        value: u32,
        result: Result<BadgeOutcome, AppBadgeError>,
    ) -> bool {
        SLOT.deliver(request_id, (value, result))
    }

    /// 失われた要求を公開側へ知らせる値。
    pub(crate) fn lost() -> Outcome {
        (0, Err(AppBadgeError::Internal))
    }

    /// Android: Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ばれる。保留中の要求は復元せず破棄し、
    /// 以後届く旧 `request_id` の [`deliver`] を無視させる。持ち主の印は残し、画面は次の poll で失敗に、
    /// 公開側（同期の待ちを含む）は次の poll で失われた要求を 1 度だけ通知される。公開側の届いた未取得の結果は残し、
    /// そのまま取り出させる（設定済みのバッジを失敗にしない。`PublicEntry::reset`）。
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn reset() {
        PUBLIC.reset(&SLOT);
    }
}

/// モバイル版の [`AppBadge`]（[`platform_app_badge`]）。[`begin_app_badge`] と同じ経路で始め、
/// 結果が届くか要求が失われるまで待つ。
#[cfg(any(target_os = "ios", target_os = "android"))]
struct CallbackAppBadge;

#[cfg(any(target_os = "ios", target_os = "android"))]
impl crate::contract::AppBadge for CallbackAppBadge {
    fn set(&self, value: BadgeValue) -> Result<BadgeOutcome, AppBadgeError> {
        let request_id = begin_app_badge(value)?;
        bridge::PUBLIC
            .wait(&bridge::SLOT, request_id, bridge::lost)
            .1
    }
}

/// 公開入口（iOS / Android）: 検査済みの値の設定を OS へ依頼し、結果を受け取るための要求 id を返す。
/// 結果は [`poll_app_badge`] で 1 度だけ取り出す。待ちを打ち切るときは [`discard_app_badge`] で捨てる
/// （同期の [`platform_app_badge`] は OS の完了まで待つ。打ち切れるのはこちら）。塞がないので UI スレッドから呼んでもよい。
///
/// - 進行中の要求（画面経由を含む）・自分の結果が未取得の間・失われた要求をまだ poll / discard で回収していない間は
///   `Internal` で断る（busy）
/// - 画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移して始める（画面はそのまま受け取る）
/// - 依頼自体の失敗は `Err`（結果は届かない）
/// - Web（wasm32）は `setAppBadge` を同期で呼んでから戻る（写像は `contract.rs` の「Web（wasm32）」節）
/// - iOS・Android・Web 以外は `Unsupported`。macOS・Windows は同期の `platform_app_badge().set` が OS への 1 回の呼び出しで
///   戻るため、そちらを使う（Linux はどちらも `Unsupported`）
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
pub fn begin_app_badge(value: BadgeValue) -> Result<u64, AppBadgeError> {
    register_teardown();
    bridge::begin_public(value, begin_set)
}

/// iOS・Android・Web 以外では成功へ倒さず `Unsupported`。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
pub fn begin_app_badge(value: BadgeValue) -> Result<u64, AppBadgeError> {
    register_teardown();
    let _ = value;
    Err(AppBadgeError::Unsupported)
}

/// [`begin_app_badge`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着（`None` のまま）なら OS はまだ進行中で、
/// 待てないときは [`discard_app_badge`] で打ち切る。旧 id・公開入口でない id・取り出し済み・捨てた id・0・
/// 対象外の OS は `None`。要求が失われた（Android の Activity 再生成）ときは `Err(Internal)` を 1 度だけ返す。
///
/// 打ち切った（`discard` した）要求は、OS 側で後から設定されうる（未確定）。そのため結果は届かない。
/// 並行して同じ id を poll しても、結果が二重に返ることはない。
pub fn poll_app_badge(request_id: u64) -> Option<Result<BadgeOutcome, AppBadgeError>> {
    register_teardown();
    #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
    {
        bridge::PUBLIC
            .poll(&bridge::SLOT, request_id, bridge::lost)
            .map(|(_, result)| result)
    }
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_app_badge`] の自分の要求を捨てて待ちを打ち切る。`request_id` が公開入口の現在の要求のときだけ `true`
/// （他人の id・取り出し済み・0・対象外の OS は `false`）。以後 [`poll_app_badge`] は `None`。
///
/// 外すのは受け取りの印だけ（OS が進行中なら slot は残す）で、OS の操作は取り消せない。捨てた要求は OS 側で後から設定されうる（未確定）。
/// 後から届いた結果は id で照合して捨て、新しい要求へ結びつけない。OS がまだ進行中の間は、次の開始
/// （画面・公開とも）は busy で断られる（先行の設定を置き換えないため）。
pub fn discard_app_badge(request_id: u64) -> bool {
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

/// 登録表（`fandhe_runtime::teardown`）から呼ばれる薄いエイリアス（[`bridge::reset`] 参照）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
}

/// OS へ設定を依頼する。`Ok` は受理済みで結果は後から [`bridge::deliver`] で届く。
/// `Err` は依頼自体の失敗（呼び出し元がその場で `deliver` する）。
#[cfg(target_os = "ios")]
fn begin_set(request_id: u64, value: BadgeValue) -> Result<(), AppBadgeError> {
    crate::ios::begin_set(request_id, value)
}

#[cfg(target_os = "android")]
fn begin_set(request_id: u64, value: BadgeValue) -> Result<(), AppBadgeError> {
    crate::android::begin_set(request_id, value)
}

#[cfg(target_arch = "wasm32")]
fn begin_set(request_id: u64, value: BadgeValue) -> Result<(), AppBadgeError> {
    crate::web::begin_set(request_id, value)
}

/// 公開入口などの先行が進行中で、画面の依頼を受けられないときの表示。
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32", test))]
#[cfg_attr(
    not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
const BUSY_MESSAGE: &str = "他のバッジ設定が処理中です。完了後にもう一度お試しください";

/// 依頼が失われた（再生成・別の依頼への置き換え）ときの表示。
#[cfg(any(target_os = "ios", target_os = "android", test))]
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
const LOST_MESSAGE: &str = "バッジ設定が中断されました。もう一度お試しください";

/// iOS / Android 版の effect ドライバ本体。
#[cfg(any(target_os = "ios", target_os = "android"))]
fn drive_callback(state: &AppBadgeSetState, sender: &CompletionSender<AppBadgeSetState>) {
    use fandhe_core::screens::app_badge_set::BadgePhase;

    if let Some(request) = take_request(state) {
        let _ = sender.send(Box::new(mark_setting));
        let generation = request.generation;
        // 先行（公開入口の待ちなど）を置き換えず、画面には失敗として返す（黙って捨てない）。
        let Some(request_id) = bridge::begin_screen() else {
            let _ = sender.send(Box::new(move |s: &mut AppBadgeSetState| {
                finish_set(s, generation, Err(BUSY_MESSAGE.to_string()));
            }));
            return;
        };
        // 範囲外の値は OS へ渡さずその場で画面へ返す。
        let accepted = BadgeValue::new(request.value).and_then(|v| begin_set(request_id, v));
        if let Err(e) = accepted {
            bridge::deliver(request_id, request.value, Err(e));
        }
        return;
    }

    if state.phase != BadgePhase::Setting {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        &bridge::SLOT,
        &bridge::SCREEN_OWNER,
        sender,
        |_request_id| {},
        move |s: &mut AppBadgeSetState, (value, result)| {
            // 反映できたとき（`Idle` へ戻っていないとき）だけ `true` を返す。
            if s.phase != BadgePhase::Idle {
                finish_set(s, generation, to_outcome(value, result));
                true
            } else {
                false
            }
        },
        move |s: &mut AppBadgeSetState| {
            finish_set(s, generation, Err(LOST_MESSAGE.to_string()));
        },
    );
}

/// `registry.rs` から `app_badge_set` 画面用に配線される effect ドライバ（iOS / Android）。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn app_badge_set_effect(state: &AppBadgeSetState, sender: &CompletionSender<AppBadgeSetState>) {
    register_teardown();
    drive_callback(state, sender);
}

/// 同期経路（macOS・Windows・Linux）: 検査してから [`AppBadge`] を呼ぶ。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
fn drive(
    state: &AppBadgeSetState,
    sender: &CompletionSender<AppBadgeSetState>,
    badge: &dyn crate::contract::AppBadge,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_setting));
    let value = request.value;
    let result = BadgeValue::new(value).and_then(|v| badge.set(v));
    let outcome = to_outcome(value, result);
    let generation = request.generation;
    let _ = sender.send(Box::new(move |s: &mut AppBadgeSetState| {
        finish_set(s, generation, outcome);
    }));
}

/// OS 別の [`AppBadge`] 実装を返す（画面の状態型に依存しない入口、`docs/architecture/consumer-app-structure.md` §8.2）。
/// iOS / Android はコールバック型のため、`set` は OS の完了（許可ダイアログの応答を含む）まで待つ（期限は置かない。
/// 推測の期限で失敗にすると、後から設定が効くため）。UI スレッド（iOS / Android のメイン）から呼ばない。
/// 待ちを打ち切りたいときは [`begin_app_badge`] / [`poll_app_badge`] / [`discard_app_badge`] を使う。
/// 同時に 1 件だけで、先行が終わるまで後から呼ぶと `Internal` で即座に戻る（先行は置き換えない）。
/// Activity 再生成で待っている呼び出しは `Internal` で戻る。Linux は常に `Unsupported`。
pub fn platform_app_badge() -> Box<dyn crate::contract::AppBadge> {
    register_teardown();
    #[cfg(any(target_os = "ios", target_os = "android"))]
    return Box::new(CallbackAppBadge);
    #[cfg(target_os = "macos")]
    return crate::macos::implementation();
    #[cfg(target_os = "windows")]
    return crate::windows::implementation();
    #[cfg(not(any(
        target_os = "ios",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    )))]
    return Box::new(crate::contract::UnsupportedAppBadge);
}

/// `registry.rs` から配線される effect ドライバ（macOS・Windows・Linux）。
///
/// ponytail: バッジ設定は OS への 1 回の軽い呼び出しなので UI スレッドで同期に呼ぶ。
/// 戻らない OS 呼び出しが見つかったら、作業スレッド + bridge へ移す。
#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
pub fn app_badge_set_effect(state: &AppBadgeSetState, sender: &CompletionSender<AppBadgeSetState>) {
    register_teardown();
    if take_request(state).is_none() {
        return;
    }
    drive(state, sender, platform_app_badge().as_ref());
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// DOM 出力の画面のマウントごとの発送済み世代（同じ世代を二重に発送しない）。マウント破棄で消す。
    static DISPATCHED: std::cell::RefCell<std::collections::HashMap<u64, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ `setAppBadge` を呼ぶ。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない）、確定したら slot と印を空けてから画面へ書き戻す。
/// 破棄済みマウントへの書き戻しは `Applier::apply` が捨てる。
#[cfg(target_arch = "wasm32")]
pub fn app_badge_set_effect(
    state: &AppBadgeSetState,
    applier: &fandhe_platform_web::Applier<AppBadgeSetState>,
) {
    register_teardown();
    fandhe_platform_web::on_mount_release("app_badge", |mount_id| {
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
    applier.apply(mark_setting);
    let finish = |applier: &fandhe_platform_web::Applier<AppBadgeSetState>, r| {
        applier.apply(move |s| finish_set(s, generation, r));
    };
    let value = match BadgeValue::new(request.value) {
        Ok(v) => v,
        Err(e) => return finish(applier, to_outcome(request.value, Err(e))),
    };
    let Some(request_id) = bridge::begin_screen() else {
        return finish(applier, Err(BUSY_MESSAGE.to_string()));
    };
    let release = move || {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    };
    let done = applier.clone();
    let started = crate::web::start(value, move |result| {
        release();
        done.apply(move |s| finish_set(s, generation, to_outcome(value.get(), result)));
    });
    if let Err(e) = started {
        release();
        finish(applier, to_outcome(value.get(), Err(e)));
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("app-badge")
            .on_android_recreate(crate::reset_pending_tracking),
    );
}

#[cfg(test)]
mod tests {
    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    #[cfg_attr(
        any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
        allow(dead_code)
    )]
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use super::*;

    #[test]
    fn to_outcome_covers_all_paths() {
        assert_eq!(
            to_outcome(3, Ok(BadgeOutcome::Submitted)),
            Ok(CoreOutcome::Submitted)
        );
        assert_eq!(
            to_outcome(0, Ok(BadgeOutcome::Submitted)),
            Ok(CoreOutcome::Cleared)
        );
        assert_eq!(
            to_outcome(3, Ok(BadgeOutcome::Cancelled)),
            Ok(CoreOutcome::Cancelled)
        );
        assert_eq!(
            to_outcome(3, Err(AppBadgeError::PermissionDenied)),
            Ok(CoreOutcome::Denied)
        );
        assert_eq!(
            to_outcome(0, Err(AppBadgeError::PermissionDenied)),
            Ok(CoreOutcome::Denied)
        );
        assert_eq!(
            to_outcome(3, Err(AppBadgeError::Unsupported)),
            Ok(CoreOutcome::Unsupported)
        );
        assert_eq!(
            to_outcome(30000, Err(AppBadgeError::InvalidInput)),
            Err(OUT_OF_RANGE_MESSAGE.to_string())
        );
        assert!(to_outcome(3, Err(AppBadgeError::Internal)).is_err());
    }

    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    mod sync_path {
        use super::*;
        use crate::contract::{AppBadge, UnsupportedAppBadge};
        use fandhe_core::screens::app_badge_set::{BadgePhase, clear, set};
        use std::sync::atomic::{AtomicU32, Ordering};

        /// 呼び出し回数を数え、決めた結果を返す偽実装。
        struct Fake {
            calls: AtomicU32,
            result: fn() -> Result<BadgeOutcome, AppBadgeError>,
        }

        impl AppBadge for Fake {
            fn set(&self, _v: BadgeValue) -> Result<BadgeOutcome, AppBadgeError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                (self.result)()
            }
        }

        fn fake(result: fn() -> Result<BadgeOutcome, AppBadgeError>) -> Fake {
            Fake {
                calls: AtomicU32::new(0),
                result,
            }
        }

        /// 入力を押下して 1 回ドライバを回し、反映後の状態を返す。
        fn run(input: &str, clear_btn: bool, badge: &dyn AppBadge) -> AppBadgeSetState {
            let mut s = AppBadgeSetState {
                input: input.into(),
                ..Default::default()
            };
            if clear_btn {
                clear(&mut s);
            } else {
                set(&mut s);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive(&s, &sender, badge);
            while let Ok(apply) = rx.try_recv() {
                apply(&mut s);
            }
            s
        }

        #[test]
        fn no_request_never_calls_os() {
            let f = fake(|| Ok(BadgeOutcome::Submitted));
            let s = AppBadgeSetState::default();
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive(&s, &sender, &f);
            assert!(rx.try_recv().is_err());
            assert_eq!(f.calls.load(Ordering::SeqCst), 0);
        }

        #[test]
        fn submitted_and_cleared_are_shown() {
            let f = fake(|| Ok(BadgeOutcome::Submitted));
            let s = run("5", false, &f);
            assert_eq!(s.phase, BadgePhase::Idle);
            assert_eq!(
                s.status,
                fandhe_core::screens::app_badge_set::SUBMITTED_STATUS
            );
            let s = run("", true, &f);
            assert_eq!(
                s.status,
                fandhe_core::screens::app_badge_set::CLEARED_STATUS
            );
        }

        #[test]
        fn cancelled_is_not_a_success_text() {
            let f = fake(|| Ok(BadgeOutcome::Cancelled));
            let s = run("5", false, &f);
            assert_eq!(
                s.status,
                fandhe_core::screens::app_badge_set::CANCELLED_STATUS
            );
            assert!(s.error.is_empty());
        }

        #[test]
        fn denied_and_unsupported_go_to_error() {
            let f = fake(|| Err(AppBadgeError::PermissionDenied));
            let s = run("5", false, &f);
            assert_eq!(s.error, fandhe_core::screens::app_badge_set::DENIED_STATUS);
            assert!(s.status.is_empty());
            let s = run("5", false, &UnsupportedAppBadge);
            assert_eq!(
                s.error,
                fandhe_core::screens::app_badge_set::UNSUPPORTED_STATUS
            );
            assert!(s.status.is_empty());
        }

        #[test]
        fn out_of_range_never_reaches_os() {
            let f = fake(|| Ok(BadgeOutcome::Submitted));
            let s = run("10000", false, &f);
            assert_eq!(f.calls.load(Ordering::SeqCst), 0);
            assert!(s.error.contains(OUT_OF_RANGE_MESSAGE));
            assert!(s.status.is_empty());
        }

        #[test]
        fn stale_generation_completion_is_dropped() {
            let mut s = AppBadgeSetState {
                input: "5".into(),
                ..Default::default()
            };
            set(&mut s);
            mark_setting(&mut s);
            let stale = s.generation.wrapping_sub(1);
            finish_set(&mut s, stale, Ok(CoreOutcome::Submitted));
            assert_eq!(s.phase, BadgePhase::Setting);
            assert!(s.status.is_empty());
        }
    }
}

/// 公開入口（begin / poll / discard と同期の待ち）の slot の扱い。OS 呼び出しを含まないためホストで走る。
#[cfg(test)]
mod bridge_tests {
    use super::bridge;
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

    fn v(n: u32) -> BadgeValue {
        BadgeValue::new(n).unwrap()
    }

    /// OS へ渡したことにする（結果はテストが `deliver` する）。
    fn accepted(_id: u64, _v: BadgeValue) -> Result<(), AppBadgeError> {
        Ok(())
    }

    fn begin() -> Result<u64, AppBadgeError> {
        bridge::begin_public(v(5), accepted)
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    #[test]
    fn stale_request_id_is_dropped_and_second_deliver_ignored() {
        let _g = fresh();
        let id = begin().unwrap();
        assert!(!bridge::deliver(id + 1000, 1, Ok(BadgeOutcome::Submitted)));
        assert_eq!(poll(id), None);
        assert!(bridge::deliver(id, 1, Err(AppBadgeError::PermissionDenied)));
        assert!(!bridge::deliver(id, 1, Ok(BadgeOutcome::Submitted)));
        assert_eq!(poll(id), Some((1, Err(AppBadgeError::PermissionDenied))));
        assert_eq!(poll(id), None);
    }

    /// 先行が進行中・未取得の間は busy。依頼自体の失敗は slot を空けて返し、次を受け付ける。
    #[test]
    fn busy_while_in_flight_and_failed_start_frees_the_slot() {
        let _g = fresh();
        let first = begin().unwrap();
        assert_eq!(begin().err(), Some(AppBadgeError::Internal));
        assert!(bridge::deliver(first, 5, Ok(BadgeOutcome::Submitted)));
        // 未取得の結果も守る。
        assert_eq!(begin().err(), Some(AppBadgeError::Internal));
        assert_eq!(poll(first), Some((5, Ok(BadgeOutcome::Submitted))));

        let failed = bridge::begin_public(v(5), |_, _| Err(AppBadgeError::Unsupported));
        assert_eq!(failed, Err(AppBadgeError::Unsupported));
        assert!(bridge::SLOT.snapshot().is_none());
        assert!(begin().is_ok(), "依頼の失敗の後は次を受け付ける");
    }

    /// 打ち切り: poll は `None` のまま戻れ、OS が進行中の間は次の開始が busy。後から届いた結果は捨て、
    /// 次の要求へ結びつかない（先行の設定を置き換えない）。
    #[test]
    fn discard_gives_up_waiting_and_drops_the_late_result() {
        let _g = fresh();
        let first = begin().unwrap();
        assert_eq!(poll(first), None);
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, first));
        assert!(!bridge::PUBLIC.discard(&bridge::SLOT, first));
        assert_eq!(poll(first), None);
        // OS はまだ進行中: 画面も公開も始められない。
        assert!(begin().is_err());
        assert!(bridge::begin_screen().is_none());
        // 遅れて完了。結果は持ち主がいない。
        assert!(bridge::deliver(first, 5, Ok(BadgeOutcome::Submitted)));
        let second = begin().expect("OS の完了後は次を受け付ける");
        assert_ne!(first, second);
        assert_eq!(poll(first), None);
        assert_eq!(poll(second), None, "古い結果が新しい要求へ結びつかない");
        assert!(bridge::deliver(second, 5, Ok(BadgeOutcome::Cancelled)));
        assert_eq!(poll(second), Some((5, Ok(BadgeOutcome::Cancelled))));
    }

    /// 同期の待ち（`platform_app_badge` が使う `wait`）は、結果が届けば戻り、再生成の `reset` でも
    /// `Internal` で戻る（止まったままにならない）。戻らなければ期限で落とす（テストを止めない）。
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
        assert!(bridge::deliver(id, 5, Ok(BadgeOutcome::Submitted)));
        assert_eq!(rx.recv_timeout(limit), Ok((5, Ok(BadgeOutcome::Submitted))));

        let id = begin().unwrap();
        let rx = wait(id);
        bridge::reset();
        assert_eq!(rx.recv_timeout(limit), Ok(bridge::lost()));
        assert_eq!(bridge::lost(), (0, Err(AppBadgeError::Internal)));
        assert!(begin().is_ok());
    }

    /// 再生成の reset は、公開側の届いた未取得の結果を消さない（設定済みを失敗にしない）。
    #[test]
    fn reset_keeps_public_ready_result() {
        let _g = fresh();
        let id = begin().unwrap();
        assert!(bridge::deliver(id, 5, Ok(BadgeOutcome::Submitted)));
        bridge::reset();
        assert_eq!(poll(id), Some((5, Ok(BadgeOutcome::Submitted))));
    }

    /// 許可待ちの間に Activity が破棄され、Java が中断(4)を届けたら、公開側は成功ではなく `Internal` を受け取る。
    #[test]
    fn interrupted_result_reaches_public_as_internal() {
        let _g = fresh();
        let id = begin().unwrap();
        let (value, result) = crate::android::decode(5, 4);
        assert!(bridge::deliver(id, value, result));
        assert_eq!(poll(id), Some((5, Err(AppBadgeError::Internal))));
        // 二重に届いても（Java は first-wins だが）何も起きない。
        assert!(!bridge::deliver(id, 5, Ok(BadgeOutcome::Submitted)));
    }

    /// 画面と公開入口は互いの進行中の要求を置き換えない。画面側の届いた未取得の結果は、公開入口の開始が
    /// 捨てずに画面の受け取り待ちへ移す。
    #[test]
    fn screen_and_public_exclude_each_other() {
        let _g = fresh();
        let screen = bridge::begin_screen().unwrap();
        assert!(begin().is_err());
        assert!(bridge::deliver(screen, 3, Ok(BadgeOutcome::Submitted)));
        let public = begin().expect("画面の結果は退避して始める");
        assert_eq!(
            bridge::SLOT.snapshot_of(screen),
            Some(Some((3, Ok(BadgeOutcome::Submitted))))
        );
        assert!(bridge::begin_screen().is_none());
        assert!(bridge::deliver(public, 5, Ok(BadgeOutcome::Submitted)));
        // 公開側の未取得の結果は画面から守る。
        assert!(bridge::begin_screen().is_none());
        assert_eq!(poll(public), Some((5, Ok(BadgeOutcome::Submitted))));
        assert!(bridge::begin_screen().is_some());
    }

    #[test]
    fn screen_request_fails_instead_of_hanging_when_slot_is_reset() {
        use fandhe_core::screens::app_badge_set::BadgePhase;
        struct Waker;
        impl fandhe_runtime::RepaintWaker for Waker {
            fn wake(&self) {}
            fn wake_after(&self, _delay: std::time::Duration) {}
        }
        let _g = fresh();
        bridge::begin_screen().expect("空き");
        // Activity 再生成で slot が空になった後の 1 フレーム（Setting のまま）。
        bridge::reset();
        let mut s = AppBadgeSetState {
            phase: BadgePhase::Setting,
            ..Default::default()
        };
        let generation = s.generation;
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = fandhe_runtime::CompletionSender::new(tx, std::sync::Arc::new(Waker));
        fandhe_runtime::request_slot::poll_and_finish_owned(
            &bridge::SLOT,
            &bridge::SCREEN_OWNER,
            &sender,
            |_| {},
            |_s: &mut AppBadgeSetState, _o| true,
            move |s: &mut AppBadgeSetState| {
                finish_set(s, generation, Err(LOST_MESSAGE.to_string()));
            },
        );
        while let Ok(apply) = rx.try_recv() {
            apply(&mut s);
        }
        assert_eq!(s.phase, BadgePhase::Idle);
        assert!(s.error.contains(LOST_MESSAGE));
        assert_eq!(bridge::SCREEN_OWNER.current(), 0);
    }

    /// iOS・Android・Web 以外の公開入口は成功へ倒さない。
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    #[test]
    fn public_entry_is_unsupported_off_mobile() {
        assert_eq!(begin_app_badge(v(1)), Err(AppBadgeError::Unsupported));
        assert_eq!(poll_app_badge(1), None);
        assert!(!discard_app_badge(1));
    }
}

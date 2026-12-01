//! Phase 11 型サンプル「アプリ内ブラウザ」（親 #135、Issue #701）の effect ドライバ。
//! `fandhe_core::screens::in_app_browser_show`（端末依存ゼロ）の要求を観測し、
//! `crate::contract::InAppBrowser` に URL の表示を依頼して、OS 層から届く結果を
//! `CompletionSender` 経由で画面へ返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。契約（結果の三値・
//! 期限・守る範囲）の SSOT は `crate::contract`。
//!
//! # OS 別の分担（dispatch・bridge・本ファイルは #701 で最終形。後続の子はここを触らない）
//!
//! - iOS: `crate::ios`（#702。`SFSafariViewController`）
//! - Android: `crate::android`（#703。Custom Tabs）
//! - macOS・Windows・Linux: 対応する API を使わない（対応表で `no`）ため
//!   `UnsupportedInAppBrowser` 固定（ダミーの成功実装へは倒さない）。Web は対象外
//!
//! # OS 層が呼ぶ受け口 2 つ
//!
//! - [`try_begin_present`]: 表示を始める直前に UI スレッドから呼ぶ。`false` なら表示しない
//!   （期限切れ・古い要求・中断済み）。`true` を返した要求だけが「閉じた」を成功にできる
//! - [`complete_from_os`]: 結果を 1 回だけ送る唯一の受け口。表示前の失敗は `Err`、利用者が閉じたら
//!   `Ok(Closed)`。古い要求 id・重複は捨てられる
//!
//! # 期限（契約表 3）
//!
//! 開くまでの [`OPEN_DEADLINE`] だけを持つ。起点は要求を観測した時の `Instant`（単調時計）。
//! 期限切れの確定（`expire_if_due` と `try_begin_present` 内）は表示開始の記録と同じロックで
//! 行うため、期限切れを確定した後に OS が表示を始めることはない。表示開始後は期限を持たない。
//!
//! # スレッド
//!
//! drive は UI スレッド（毎フレーム）、`try_begin_present` と `complete_from_os` は OS 層の
//! スレッド（iOS は main queue、Android は JNI 経由の任意スレッド）から呼ばれる。判定・
//! `RequestSlot::deliver`・`active` の更新は同じロックの内側で行う。
//!
//! # 秘密値（契約表 8）
//!
//! URL と OS のエラー文はスロットにも画面にもログにも出さない。結果は理由の種別だけを持つ。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::contract::{
    BrowserUrl, InAppBrowser, InAppBrowserFailure, InAppBrowserOutcome, OPEN_DEADLINE, validate_url,
};
use fandhe_core::screens::in_app_browser_show::{
    CoreFailure, InAppBrowserShowState, Phase, finish_open, mark_running, take_request,
};

use fandhe_runtime::CompletionSender;
use fandhe_runtime::request_slot::{POLL_INTERVAL, RequestSlot, SlotOwner, poll_and_finish_owned};

/// OS 層から届く結果。
type Outcome = Result<InAppBrowserOutcome, InAppBrowserFailure>;

/// 現在のプラットフォームに応じた `InAppBrowser` 実装を返す（dispatch の最終形）。
/// 要求の登録・期限・結果の取得は行わない素の OS 実装。内部（drive・[`open_url`]）専用。
fn os_implementation() -> Arc<dyn InAppBrowser> {
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        Arc::new(crate::contract::UnsupportedInAppBrowser)
    }
}

/// 公開 platform 入口の実体。呼び出し側の `request_id` で bridge へ登録してから OS 実装へ渡す。
/// iOS・Android の OS 層は `try_begin_present(request_id)` で bridge の登録を要るため、素の実装を
/// 直接呼ぶと表示できない。結果は [`poll_open_result`]（同じ `request_id`）で取得する。
struct Registered(Arc<dyn InAppBrowser>);

impl InAppBrowser for Registered {
    fn open(&self, request_id: u64, url: &BrowserUrl) -> Result<(), InAppBrowserFailure> {
        let b = bridge();
        b.begin_with_id(request_id)?;
        if let Err(f) = self.0.open(request_id, url) {
            b.complete_from_os(request_id, Err(f));
        }
        Ok(())
    }
}

/// 公開 platform 入口。`open(id, &validate_url(..)?)` の直接呼びだけで要求が bridge に登録され、
/// 結果は [`poll_open_result`]`(id)` で取れる（`open` の `Ok` は受理のみ。失敗の結果も同じ経路）。
/// 先行の要求が進行中か、公開側の結果が未取得なら置き換えず `Busy`（画面側の未取得の結果は画面の受け取り待ちへ移して始める）。
/// `request_id` は 1 以上。
pub fn platform_in_app_browser() -> Arc<dyn InAppBrowser> {
    register_teardown();
    Arc::new(Registered(os_implementation()))
}

/// 進行中の要求。
struct Active {
    request_id: u64,
    /// 要求を観測した時刻（単調時計）。期限の起点。
    started: Instant,
    /// OS が表示を始めたことを `try_begin_present` で記録済みか。
    presenting: bool,
}

/// 要求の追跡と期限・表示開始の排他。テストが並列で干渉しないよう static から切り出して
/// 引数で渡す（`poll_and_finish` が `'static` を要るためスロットは leak）。
struct Bridge {
    slot: &'static RequestSlot<Outcome>,
    /// 公開入口 [`open_url`]・[`platform_in_app_browser`] が追う要求。画面側はこの要求・未取得の結果を置き換えない。
    public: &'static SlotOwner,
    /// 画面 effect が追う要求。公開入口はこの進行中の要求を置き換えず、届いた未取得の結果は画面の受け取り待ちへ移す。
    screen: &'static SlotOwner,
    active: Mutex<Option<Active>>,
    /// Activity 再生成（[`Bridge::reset`]）で失われた公開入口の要求 id と、呼び出し元へ届ける結果。
    /// 取り出されるまで保持し、新しい要求（画面・公開とも）は `Busy`。`active` のロックの内側でだけ触る。
    lost_public: Mutex<Option<(u64, Outcome)>>,
    /// これまでに登録した最大の要求 id。`active` のロック内で更新する。
    high_water: AtomicU64,
    /// `mark_running` を画面へ適用し終えた画面側の要求 id。`Requested` の画面が自分の要求の適用待ちか、
    /// 作り直された画面の新しい要求かを見分ける（[`Bridge::screen_dispatched`]）。
    screen_confirmed: AtomicU64,
    deadline: Duration,
}

impl Bridge {
    fn new(deadline: Duration) -> Self {
        Self {
            slot: Box::leak(Box::new(RequestSlot::new())),
            public: Box::leak(Box::new(SlotOwner::new())),
            screen: Box::leak(Box::new(SlotOwner::new())),
            active: Mutex::new(None),
            lost_public: Mutex::new(None),
            high_water: AtomicU64::new(0),
            screen_confirmed: AtomicU64::new(0),
            deadline,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Active>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `active` のロックを持つ側から呼ぶ。`lost_public` を触る唯一の入口。
    fn lost(&self) -> std::sync::MutexGuard<'_, Option<(u64, Outcome)>> {
        self.lost_public.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `Requested` の画面について、画面側の前の要求のために発送を見送るか（見送らないときは前の結果を捨てる副作用あり）。
    /// 公開入口が受け取り待ちへ移した分も見る。
    ///
    /// - OS で進行中: 見送る（`mark_running` の適用待ちか、作り直す前の画面の要求。完了か期限で結果が届くのを待つ）
    /// - 結果が届いていて `mark_running` が未適用: 見送る（同じ要求の適用待ち。次のフレームで受け取る）
    /// - 結果が届いていて `mark_running` が適用済み: 画面が作り直された新しい要求。前の結果は受け取り手が
    ///   いないので捨て、見送らない（`consumer-app-structure.md` §8.2「画面の次の開始で解放」）
    ///
    /// 発送から `mark_running` の適用までの 1 フレームの間に画面状態を作り直すと、未適用の `mark_running` が捨てられ、
    /// 前の要求の結果が届いた後も見送り続ける。画面の破棄は [`Bridge::release_screen`]、Android の再生成は
    /// [`reset_pending_tracking`] がこれを解く（登録表 `fandhe_runtime::teardown` から呼ばれる）。
    fn screen_dispatched(&self) -> bool {
        let mine = self.screen.current();
        if mine == 0 {
            return false;
        }
        match self.slot.snapshot_of(mine) {
            None => false,
            Some(None) => true,
            Some(Some(_)) if self.screen_confirmed.load(Ordering::Acquire) != mine => true,
            Some(Some(_)) => {
                self.slot.clear(mine);
                self.screen.release(mine);
                false
            }
        }
    }

    /// 進行中の要求と未取得の結果が無いときだけ、`owner` の分として登録して id を返す。先行を置き換えず `None`。
    /// OS へ渡す前に呼び、即時の完了も照合できるようにする。
    ///
    /// 公開入口（`owner` が `public`）は、画面側の届いた未取得の結果を捨てずに画面の受け取り待ちへ移して始める
    /// （`SlotOwner::begin_parking`、`consumer-app-structure.md` §8.2）。画面は `poll_and_finish_owned` でそのまま受け取り、
    /// 受け取られない分は画面の次の開始（[`Bridge::screen_dispatched`]。`mark_running` の適用後に限る）か [`Bridge::reset`] で
    /// 解放する（残るのは最大 1 件）。公開側の未取得の結果は、
    /// どちらの開始も置き換えない。
    fn begin(&self, owner: &SlotOwner) -> Option<u64> {
        let mut active = self.lock();
        if self.lost().is_some() {
            return None;
        }
        let request_id = if std::ptr::eq(owner, self.public) {
            owner.begin_parking(self.slot, self.screen)
        } else {
            owner.begin_excluding(self.slot, &[self.public, self.screen])
        }?;
        self.high_water.fetch_max(request_id, Ordering::Relaxed);
        *active = Some(Active {
            request_id,
            started: Instant::now(),
            presenting: false,
        });
        Some(request_id)
    }

    /// 呼び出し側が決めた `request_id` を公開入口の分として登録する（公開 platform 入口用）。
    /// `request_id` は `1..=i64::MAX` かつ、これまでに登録したどの id よりも大きいこと（使用済み id の再利用を
    /// 許すと、期限切れ要求の遅延した OS 呼び出しが新しい要求として受理されるため）。違反は `Internal`、
    /// 登録の判定は [`Bridge::begin`] の公開入口と同じ（`SlotOwner::begin_parking_with`）。進行中の要求・公開側の未取得の結果が
    /// あれば `Busy`、画面側の届いた未取得の結果は画面の受け取り待ちへ移して始める。失敗時は採番状態を変えない。
    fn begin_with_id(&self, request_id: u64) -> Result<(), InAppBrowserFailure> {
        let mut active = self.lock();
        if request_id == 0
            || request_id > i64::MAX as u64
            || request_id <= self.high_water.load(Ordering::Relaxed)
        {
            return Err(InAppBrowserFailure::Internal);
        }
        if self.lost().is_some()
            || !self
                .public
                .begin_parking_with(self.slot, self.screen, request_id)
        {
            return Err(InAppBrowserFailure::Busy);
        }
        self.high_water.store(request_id, Ordering::Relaxed);
        *active = Some(Active {
            request_id,
            started: Instant::now(),
            presenting: false,
        });
        Ok(())
    }

    #[allow(dead_code)] // 呼び出し元は OS 層（#702・#703）と単体テスト。
    /// 表示開始の記録。現在の要求で、未確定で、期限前のときだけ `true`。
    /// 期限を過ぎていれば `TimedOut` を確定して `false`。
    fn try_begin_present(&self, request_id: u64) -> bool {
        let mut active = self.lock();
        let Some(a) = active.as_mut().filter(|a| a.request_id == request_id) else {
            return false;
        };
        if a.presenting {
            return false;
        }
        if a.started.elapsed() >= self.deadline {
            self.slot
                .deliver(request_id, Err(InAppBrowserFailure::TimedOut));
            *active = None;
            return false;
        }
        a.presenting = true;
        true
    }

    /// OS 層からの唯一の結果の受け口。
    fn complete_from_os(&self, request_id: u64, result: Outcome) {
        let mut active = self.lock();
        let Some(a) = active.as_ref().filter(|a| a.request_id == request_id) else {
            return;
        };
        // 表示開始を記録していない要求の「閉じた」は嘘の成功になるため成功にしない。
        let result = match result {
            Ok(_) if !a.presenting => Err(InAppBrowserFailure::Internal),
            r => r,
        };
        self.slot.deliver(request_id, result);
        *active = None;
    }

    /// 表示開始前に期限を過ぎていれば `TimedOut` を確定する。
    fn expire_if_due(&self) {
        let mut active = self.lock();
        self.expire_locked(&mut active);
    }

    /// [`Bridge::expire_if_due`] の本体。`active` のロックを持つ側から呼ぶ（二重ロックを避ける）。
    fn expire_locked(&self, active: &mut Option<Active>) {
        let due = active
            .as_ref()
            .is_some_and(|a| !a.presenting && a.started.elapsed() >= self.deadline);
        if due && let Some(a) = active.take() {
            self.slot
                .deliver(a.request_id, Err(InAppBrowserFailure::TimedOut));
        }
    }

    /// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）。画面の前の要求を適用済みとみなし、届いた結果は開き直した
    /// 画面の次の開始で捨てさせる（[`Bridge::screen_dispatched`]）。進行中なら完了か期限まで待つ。公開入口の要求と結果は触らない。
    fn release_screen(&self) {
        self.screen_confirmed
            .store(self.screen.current(), Ordering::Release);
    }

    /// Activity 再生成での破棄。公開入口の要求が未取得なら、その id の結果を `lost_public` へ残す。
    /// reset の前に結果が載っていればそれ（成功を含む）を、無ければ `Interrupted` を残す
    /// （OS が実際に開いた結果を書き換えず、成功していないものを成功にしない）。
    fn reset(&self) {
        let mut active = self.lock();
        let owned = self.public.current();
        if owned != 0 {
            let result = match self.slot.snapshot() {
                Some((id, Some(r))) if id == owned => r,
                _ => Err(InAppBrowserFailure::Interrupted),
            };
            *self.lost() = Some((owned, result));
        }
        *active = None;
        self.slot.reset();
        self.public.adopt(0);
        self.screen.adopt(0);
    }
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

fn bridge() -> &'static Bridge {
    BRIDGE.get_or_init(|| Bridge::new(OPEN_DEADLINE))
}

/// OS 層が表示を始める直前に呼ぶ。`false` なら表示しない（モジュール doc 参照）。
// OS 層（#702・#703）が呼ぶまでは未使用（スタブは呼ばない）。
#[allow(dead_code)]
pub(crate) fn try_begin_present(request_id: u64) -> bool {
    bridge().try_begin_present(request_id)
}

/// OS 層が結果を 1 回だけ送る受け口（モジュール doc 参照）。
// OS 層（#702・#703）が呼ぶまでは未使用（スタブは呼ばない）。
#[allow(dead_code)]
pub(crate) fn complete_from_os(request_id: u64, result: Outcome) {
    bridge().complete_from_os(request_id, result);
}

/// Activity 再生成時（`android_main` の再実行）に、保留中の要求を破棄する。
/// 画面状態は `default()`（世代 0）に戻るため、保留が残ると次の要求が発送されず飲み込まれる。
/// 旧要求の遅延完了は id 不一致で捨てられる。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn reset_pending_tracking() {
    if let Some(b) = BRIDGE.get() {
        b.reset();
    }
}

/// 画面の破棄で画面の分だけを解く（[`Bridge::release_screen`]）。全部を捨てる [`reset_pending_tracking`] は再生成用。
fn release_screen() {
    if let Some(b) = BRIDGE.get() {
        b.release_screen();
    }
}

/// OS 層の失敗を画面の失敗種別へ写す。URL・OS の文言は渡さない。
fn to_core(f: InAppBrowserFailure) -> CoreFailure {
    match f {
        InAppBrowserFailure::Unsupported => CoreFailure::Unsupported,
        InAppBrowserFailure::InvalidUrl => CoreFailure::InvalidUrl,
        InAppBrowserFailure::NoPresenter => CoreFailure::NoPresenter,
        InAppBrowserFailure::NoBrowser => CoreFailure::NoBrowser,
        InAppBrowserFailure::TimedOut => CoreFailure::TimedOut,
        InAppBrowserFailure::Interrupted => CoreFailure::Interrupted,
        InAppBrowserFailure::Busy | InAppBrowserFailure::Internal => CoreFailure::Internal,
    }
}

/// 要求を登録し、検査を通った URL だけを OS へ渡す。検査失敗・同期失敗はその場で確定する。
/// 登録した要求 id を返す（結果の取得に使う）。先行が進行中・未取得なら置き換えず `None`。
fn start_request(
    bridge: &Bridge,
    imp: &dyn InAppBrowser,
    owner: &SlotOwner,
    raw_url: &str,
) -> Option<u64> {
    let request_id = bridge.begin(owner)?;
    match validate_url(raw_url) {
        Err(f) => bridge.complete_from_os(request_id, Err(f)),
        Ok(url) => {
            if let Err(f) = imp.open(request_id, &url) {
                bridge.complete_from_os(request_id, Err(f));
            }
        }
    }
    Some(request_id)
}

/// 画面状態に依存しない公開入口。URL を検査して要求を登録し、現在の OS 実装へ渡して要求 id を返す。
/// 同時に追跡できる要求は 1 件。先行の要求（画面経由を含む）が進行中、または自分の結果が未取得なら
/// 置き換えず [`InAppBrowserFailure::Busy`] を返す。画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移して始める。結果は [`poll_open_result`] で取得する
/// （OS 層の `try_begin_present` はこの要求を受理する）。
pub fn open_url(raw_url: &str) -> Result<u64, InAppBrowserFailure> {
    register_teardown();
    static IMPL: OnceLock<Arc<dyn InAppBrowser>> = OnceLock::new();
    let b = bridge();
    start_request(b, &**IMPL.get_or_init(os_implementation), b.public, raw_url)
        .ok_or(InAppBrowserFailure::Busy)
}

/// [`open_url`] の結果の取得口。表示開始前に期限を過ぎていれば `TimedOut` を確定し、
/// 結果が届いていれば 1 度だけ返す（未着・古い id は `None`）。Activity 再生成で要求が失われた場合も、
/// 結果が載っていればそれを、無ければ `Err(Interrupted)` を 1 度だけ返す。
pub fn poll_open_result(
    request_id: u64,
) -> Option<Result<InAppBrowserOutcome, InAppBrowserFailure>> {
    register_teardown();
    poll_open(bridge(), request_id)
}

fn poll_open(b: &Bridge, request_id: u64) -> Option<Outcome> {
    if request_id == 0 {
        return None;
    }
    // 照合・期限の確定・取り出し・所有の手放しは 1 回のロックで行う。取り出しと `release` の間に
    // `reset` が挟まると、取り出し済みの id に `lost_public` が残って以後ずっと `Busy` になる。
    let mut active = b.lock();
    {
        let mut lost = b.lost();
        if lost.as_ref().is_some_and(|(id, _)| *id == request_id) {
            return lost.take().map(|(_, r)| r);
        }
    }
    // 画面側の要求の結果は取らない。
    if request_id != b.public.current() {
        return None;
    }
    b.expire_locked(&mut active);
    let r = b.slot.take_ready(request_id);
    if r.is_some() {
        b.public.release(request_id);
    }
    r
}

/// 1 フレームぶんの処理。要求の発送・期限判定・完了の画面反映を行う。
fn drive(
    state: &InAppBrowserShowState,
    sender: &CompletionSender<InAppBrowserShowState>,
    imp: &Arc<dyn InAppBrowser>,
    bridge: &'static Bridge,
) {
    // 作り直す前の画面の要求が OS で応答しないまま残っても、期限で解けるよう先に判定する。
    bridge.expire_if_due();
    if let Some((_, url)) = take_request(state) {
        // 前の要求の結果待ち・`mark_running` の適用待ちは二重に発送しない。期限の判定は `drive` の中だけで走り、
        // OS が応答しない間は UI を起こすものが無いため、待つ間も次のフレームを予約する。
        if bridge.screen_dispatched() {
            sender.request_repaint_after(POLL_INTERVAL);
            return;
        }
        // 公開入口などの先行を置き換えず、画面には失敗として返す。
        let Some(request_id) = start_request(bridge, &**imp, bridge.screen, url) else {
            let generation = state.generation;
            let _ = sender.send(Box::new(mark_running));
            let _ = sender.send(Box::new(move |s: &mut InAppBrowserShowState| {
                finish_open(s, generation, Err(CoreFailure::Internal));
            }));
            return;
        };
        let _ = sender.send(Box::new(move |s: &mut InAppBrowserShowState| {
            mark_running(s);
            bridge.screen_confirmed.store(request_id, Ordering::Release);
        }));
        sender.request_repaint_after(POLL_INTERVAL);
        return;
    }
    if state.phase != Phase::Running {
        return;
    }
    let generation = state.generation;
    poll_and_finish_owned(
        bridge.slot,
        bridge.screen,
        sender,
        |_| {},
        move |s: &mut InAppBrowserShowState, outcome| {
            let result = outcome.map(|_| ()).map_err(to_core);
            finish_open(s, generation, result)
        },
        move |s: &mut InAppBrowserShowState| {
            finish_open(s, generation, Err(CoreFailure::Interrupted));
        },
    );
}

/// `registry.rs` の `effect` 区画から `in_app_browser_show` 画面用に配線される effect ドライバ。
pub fn in_app_browser_show_effect(
    state: &InAppBrowserShowState,
    sender: &CompletionSender<InAppBrowserShowState>,
) {
    register_teardown();
    static IMPL: OnceLock<Arc<dyn InAppBrowser>> = OnceLock::new();
    drive(state, sender, IMPL.get_or_init(os_implementation), bridge());
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t =
        fandhe_runtime::teardown::Teardown::new("in-app-browser").on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::UnsupportedInAppBrowser;
    use fandhe_core::screens::in_app_browser_show::request_open;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<InAppBrowserShowState>>;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    fn channel() -> (CompletionSender<InAppBrowserShowState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 予約された起床の回数を数える waker（待つ分岐が次のフレームを予約するかを確かめる）。
    #[derive(Default)]
    struct CountingWaker {
        afters: std::sync::Mutex<Vec<Duration>>,
    }
    impl fandhe_runtime::RepaintWaker for CountingWaker {
        fn wake(&self) {}
        fn wake_after(&self, delay: Duration) {
            self.afters.lock().expect("lock").push(delay);
        }
    }

    fn new_bridge(deadline: Duration) -> &'static Bridge {
        Box::leak(Box::new(Bridge::new(deadline)))
    }

    #[derive(Clone, Copy)]
    enum Mode {
        /// 同期で失敗を返す。
        Fail(InAppBrowserFailure),
        /// 何も起きない（OS が応答しない）。
        Silent,
        /// 表示を始め、`ms` 待ってから「閉じた」を送る。
        PresentThenClose(u64),
        /// 表示を始めずに「閉じた」を送る（契約違反の OS）。
        CloseWithoutPresent,
        /// 表示を始めずに中断を送る。
        Interrupt,
    }

    struct Fake {
        mode: Mode,
        calls: AtomicUsize,
        bridge: &'static Bridge,
    }

    impl InAppBrowser for Fake {
        fn open(&self, request_id: u64, _: &BrowserUrl) -> Result<(), InAppBrowserFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let b = self.bridge;
            match self.mode {
                Mode::Fail(f) => return Err(f),
                Mode::Silent => {}
                Mode::PresentThenClose(ms) => {
                    std::thread::spawn(move || {
                        if b.try_begin_present(request_id) {
                            std::thread::sleep(Duration::from_millis(ms));
                            b.complete_from_os(request_id, Ok(InAppBrowserOutcome::Closed));
                        }
                    });
                }
                Mode::CloseWithoutPresent => {
                    b.complete_from_os(request_id, Ok(InAppBrowserOutcome::Closed));
                }
                Mode::Interrupt => {
                    b.complete_from_os(request_id, Err(InAppBrowserFailure::Interrupted));
                }
            }
            Ok(())
        }
    }

    fn fake(mode: Mode, bridge: &'static Bridge) -> Arc<Fake> {
        Arc::new(Fake {
            mode,
            calls: AtomicUsize::new(0),
            bridge,
        })
    }

    /// フレームを回して届いた完了を適用する。`Idle` に戻るか 5 秒で打ち切る。
    fn pump(
        state: &mut InAppBrowserShowState,
        sender: &CompletionSender<InAppBrowserShowState>,
        rx: &Rx,
        imp: &Arc<dyn InAppBrowser>,
        bridge: &'static Bridge,
    ) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            drive(state, sender, imp, bridge);
            while let Ok(c) = rx.try_recv() {
                c(state);
            }
            if state.phase == Phase::Idle || Instant::now() > end {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn run(mode: Mode, deadline: Duration) -> (InAppBrowserShowState, Arc<Fake>) {
        let bridge = new_bridge(deadline);
        let f = fake(mode, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        (state, f)
    }

    #[test]
    fn no_request_does_nothing() {
        let bridge = new_bridge(Duration::from_secs(1));
        let imp: Arc<dyn InAppBrowser> = fake(Mode::Silent, bridge);
        let (sender, rx) = channel();
        drive(&InAppBrowserShowState::default(), &sender, &imp, bridge);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn present_then_close_is_success() {
        let (s, f) = run(Mode::PresentThenClose(0), Duration::from_secs(30));
        assert_eq!(s.result, Some(Ok(())));
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unsupported_impl_is_unsupported_not_success() {
        let bridge = new_bridge(Duration::from_secs(30));
        let imp: Arc<dyn InAppBrowser> = Arc::new(UnsupportedInAppBrowser);
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Err(CoreFailure::Unsupported)));
    }

    #[test]
    fn public_entry_registers_request_and_returns_result() {
        // 公開入口と同じ経路（登録 → OS 呼び出し → 結果取得）が画面状態なしで通る。
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::PresentThenClose(0), bridge);
        let id = start_request(bridge, &*f, bridge.public, "https://example.com/").unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        let r = loop {
            if let Some(r) = bridge.slot.take_ready(id) {
                break r;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(r, Ok(InAppBrowserOutcome::Closed));
        let id = start_request(bridge, &*f, bridge.public, "file:///x").unwrap();
        assert_eq!(
            bridge.slot.take_ready(id),
            Some(Err(InAppBrowserFailure::InvalidUrl))
        );
    }

    /// グローバル bridge を使うため 1 テストに直列化する（並列だと互いの未取得結果で `Busy` になる）。
    #[test]
    fn global_public_entries_register_and_report() {
        let u = validate_url("https://example.com/").unwrap();
        let imp = platform_in_app_browser();
        // 公開 platform 入口の直接呼びだけで登録され、結果は poll_open_result で取れる。
        assert_eq!(imp.open(7_000_001, &u), Ok(()));
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        assert_eq!(
            poll_open_result(7_000_001),
            Some(Err(InAppBrowserFailure::Unsupported))
        );
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            assert!(try_begin_present(7_000_001));
            complete_from_os(7_000_001, Ok(InAppBrowserOutcome::Closed));
            assert_eq!(
                poll_open_result(7_000_001),
                Some(Ok(InAppBrowserOutcome::Closed))
            );
        }
        // 未取得が無くなれば open_url も通る。
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            let id = open_url("https://example.com/").unwrap();
            assert_eq!(
                poll_open_result(id),
                Some(Err(InAppBrowserFailure::Unsupported))
            );
        }
    }

    #[test]
    fn second_open_while_pending_is_busy_and_keeps_first() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Silent, bridge);
        let id = start_request(bridge, &*f, bridge.public, "https://example.com/").unwrap();
        assert!(start_request(bridge, &*f, bridge.public, "https://example.com/").is_none());
        assert!(start_request(bridge, &*f, bridge.screen, "https://example.com/").is_none());
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert_eq!(bridge.slot.snapshot(), Some((id, None)));
    }

    /// 発送直後（`mark_running` の適用前）に公開入口が画面の結果を受け取り待ちへ移しても、再 drive で画面の要求を
    /// 二重に発送せず、画面は移された実結果を受け取る。
    #[test]
    fn redrive_after_public_parks_screen_result_does_not_resend() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Interrupt, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        drive(&state, &sender, &imp, bridge);
        let screen = bridge.screen.current();
        assert_eq!(bridge.begin_with_id(screen + 100), Ok(()));
        drive(&state, &sender, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.result, Some(Err(CoreFailure::Interrupted)));
    }

    /// 画面の結果が受け取り待ちへ移った後に画面が作り直されても（reset なし）、新しい画面の要求は前の結果を捨てて
    /// 発送し、止まらない。
    #[test]
    fn rebuilt_screen_drops_parked_result_and_dispatches() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Interrupt, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        drive(&state, &sender, &imp, bridge);
        // 次のフレームの頭で `mark_running` が適用される。
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state.phase, Phase::Running);
        let old = bridge.screen.current();
        let public = old + 100;
        assert_eq!(bridge.begin_with_id(public), Ok(()));
        // 公開入口の要求を終えて取り出し、受け取り待ちには画面の前の結果だけが残る。
        bridge.complete_from_os(public, Err(InAppBrowserFailure::Interrupted));
        assert!(bridge.slot.take_ready(public).is_some());
        bridge.public.release(public);
        // 画面を作り直して開き直す。
        let mut fresh = InAppBrowserShowState::default();
        request_open(&mut fresh);
        pump(&mut fresh, &sender, &rx, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fresh.result, Some(Err(CoreFailure::Interrupted)));
        assert!(bridge.slot.snapshot_of(old).is_none());
    }

    /// `mark_running` の適用後に画面が作り直され、前の要求が OS で応答しないままでも、期限で解けて新しい要求を発送する。
    #[test]
    fn rebuilt_screen_waits_for_deadline_then_dispatches() {
        let bridge = new_bridge(Duration::from_millis(300));
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        drive(&state, &sender, &imp, bridge);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state.phase, Phase::Running);
        let mut fresh = InAppBrowserShowState::default();
        request_open(&mut fresh);
        let waker = Arc::new(CountingWaker::default());
        let (tx, _fresh_rx) = mpsc::channel();
        let fresh_sender = CompletionSender::new(tx, waker.clone());
        drive(&fresh, &fresh_sender, &imp, bridge);
        // 前の要求が進行中の間は発送しないが、期限を判定し直すために次のフレームを予約する。
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert_eq!(*waker.afters.lock().expect("lock"), [POLL_INTERVAL]);
        std::thread::sleep(Duration::from_millis(350));
        drive(&fresh, &sender, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn screen_does_not_replace_or_consume_public_result() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Interrupt, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let id = start_request(bridge, &*f, bridge.public, "https://example.com/").unwrap();
        // 公開入口の結果が未取得のまま画面が要求しても、置き換えず・横取りせず失敗にする。
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Err(CoreFailure::Internal)));
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            bridge.slot.snapshot(),
            Some((id, Some(Err(InAppBrowserFailure::Interrupted))))
        );
        assert_eq!(
            bridge.slot.take_ready(id),
            Some(Err(InAppBrowserFailure::Interrupted))
        );
    }

    #[test]
    fn public_cannot_poll_screen_request() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Silent, bridge);
        let id = start_request(bridge, &*f, bridge.screen, "https://example.com/").unwrap();
        assert_ne!(bridge.public.current(), id);
        assert_eq!(bridge.screen.current(), id);
    }

    #[test]
    fn invalid_url_never_reaches_os() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::PresentThenClose(0), bridge);
        for raw in [
            "javascript:alert(1)",
            "https://user@example.com/",
            "file:///x",
        ] {
            let id = start_request(bridge, &*f, bridge.public, raw).unwrap();
            assert_eq!(
                bridge.slot.take_ready(id),
                Some(Err(InAppBrowserFailure::InvalidUrl))
            );
            bridge.public.release(id);
        }
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn sync_open_failures_are_reported() {
        for (f, expect) in [
            (InAppBrowserFailure::NoBrowser, CoreFailure::NoBrowser),
            (InAppBrowserFailure::NoPresenter, CoreFailure::NoPresenter),
            (InAppBrowserFailure::Internal, CoreFailure::Internal),
        ] {
            let (s, _) = run(Mode::Fail(f), Duration::from_secs(30));
            assert_eq!(s.result, Some(Err(expect)));
        }
    }

    #[test]
    fn interrupted_is_a_failure() {
        let (s, _) = run(Mode::Interrupt, Duration::from_secs(30));
        assert_eq!(s.result, Some(Err(CoreFailure::Interrupted)));
    }

    #[test]
    fn deadline_before_present_times_out_and_blocks_later_present() {
        let bridge = new_bridge(Duration::from_millis(20));
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Err(CoreFailure::TimedOut)));
        // 期限切れを確定した後は、遅れて来た OS に表示を始めさせない。
        assert!(!bridge.try_begin_present(1));
    }

    #[test]
    fn present_attempt_after_deadline_times_out_atomically() {
        let bridge = new_bridge(Duration::from_millis(10));
        let id = bridge.begin(bridge.public).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(!bridge.try_begin_present(id));
        assert_eq!(
            bridge.slot.snapshot(),
            Some((id, Some(Err(InAppBrowserFailure::TimedOut))))
        );
        // 期限後に届いた「閉じた」は成功にならない（active は除去済みで捨てられる）。
        bridge.complete_from_os(id, Ok(InAppBrowserOutcome::Closed));
        assert_eq!(
            bridge.slot.snapshot(),
            Some((id, Some(Err(InAppBrowserFailure::TimedOut))))
        );
    }

    #[test]
    fn after_present_deadline_no_longer_applies() {
        // 期限 30ms。表示開始後に 120ms かけて閉じても TimedOut にならない。
        let (s, _) = run(Mode::PresentThenClose(120), Duration::from_millis(30));
        assert_eq!(s.result, Some(Ok(())));
    }

    #[test]
    fn closed_without_present_is_not_success() {
        let (s, _) = run(Mode::CloseWithoutPresent, Duration::from_secs(30));
        assert_eq!(s.result, Some(Err(CoreFailure::Internal)));
    }

    #[test]
    fn stale_request_id_is_dropped_and_duplicates_first_wins() {
        let bridge = new_bridge(Duration::from_secs(30));
        let id = bridge.begin(bridge.public).unwrap();
        assert!(bridge.try_begin_present(id));
        bridge.complete_from_os(id + 1, Err(InAppBrowserFailure::NoBrowser));
        assert_eq!(bridge.slot.snapshot(), Some((id, None)));
        bridge.complete_from_os(id, Ok(InAppBrowserOutcome::Closed));
        bridge.complete_from_os(id, Err(InAppBrowserFailure::Internal));
        assert_eq!(
            bridge.slot.snapshot(),
            Some((id, Some(Ok(InAppBrowserOutcome::Closed))))
        );
        // 表示開始は 1 回だけ。
        let id2 = {
            bridge.reset();
            // 失われた公開入口の結果を取り出すまで次の要求は始められない。
            assert!(bridge.begin(bridge.public).is_none());
            assert_eq!(poll_open(bridge, id), Some(Ok(InAppBrowserOutcome::Closed)));
            bridge.begin(bridge.public).unwrap()
        };
        assert!(bridge.try_begin_present(id2));
        assert!(!bridge.try_begin_present(id2));
    }

    #[test]
    fn stale_generation_completion_is_ignored() {
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        mark_running(&mut state);
        assert!(!finish_open(&mut state, 99, Ok(())));
        assert_eq!(state.phase, Phase::Running);
    }

    #[test]
    fn double_drive_before_mark_applied_opens_once() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        drive(&state, &sender, &imp, bridge);
        drive(&state, &sender, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        let mut n = 0;
        while rx.try_recv().is_ok() {
            n += 1;
        }
        assert_eq!(n, 1, "mark_running は 1 件のみ");
    }

    #[test]
    fn reset_drops_old_completion_and_allows_next_dispatch() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        drive(&state, &sender, &imp, bridge);
        let old_id = bridge.slot.snapshot().unwrap().0;
        // Activity 再生成: 画面は default に戻り、記録を捨てる。
        bridge.reset();
        bridge.complete_from_os(old_id, Ok(InAppBrowserOutcome::Closed));
        assert_eq!(bridge.slot.snapshot(), None);
        let mut fresh = InAppBrowserShowState::default();
        request_open(&mut fresh);
        while rx.try_recv().is_ok() {}
        drive(&fresh, &sender, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    }

    fn assert_next_requests_allowed(b: &Bridge) {
        let id = b.begin(b.public).expect("公開入口の次の要求");
        b.complete_from_os(id, Err(InAppBrowserFailure::NoBrowser));
        assert_eq!(poll_open(b, id), Some(Err(InAppBrowserFailure::NoBrowser)));
        assert!(b.begin(b.screen).is_some(), "画面の次の要求");
    }

    #[test]
    fn reset_before_result_delivers_interrupted_once() {
        let b = new_bridge(Duration::from_secs(30));
        b.begin_with_id(10).unwrap();
        b.reset();
        assert_eq!(
            poll_open(b, 10),
            Some(Err(InAppBrowserFailure::Interrupted))
        );
        assert_eq!(poll_open(b, 10), None);
        assert_next_requests_allowed(b);
    }

    #[test]
    fn reset_after_interrupted_result_delivers_it_once() {
        let b = new_bridge(Duration::from_secs(30));
        b.begin_with_id(10).unwrap();
        b.complete_from_os(10, Err(InAppBrowserFailure::Interrupted));
        b.reset();
        assert_eq!(
            poll_open(b, 10),
            Some(Err(InAppBrowserFailure::Interrupted))
        );
        assert_eq!(poll_open(b, 10), None);
        assert_next_requests_allowed(b);
    }

    #[test]
    fn reset_right_after_poll_leaves_nothing_lost() {
        let b = new_bridge(Duration::from_secs(30));
        b.begin_with_id(10).unwrap();
        assert!(b.try_begin_present(10));
        b.complete_from_os(10, Ok(InAppBrowserOutcome::Closed));
        assert_eq!(poll_open(b, 10), Some(Ok(InAppBrowserOutcome::Closed)));
        b.reset();
        assert!(b.lost().is_none());
        assert_eq!(poll_open(b, 10), None);
        assert!(b.begin_with_id(11).is_ok());
        b.reset();
        assert_eq!(
            poll_open(b, 11),
            Some(Err(InAppBrowserFailure::Interrupted))
        );
        assert!(b.begin(b.screen).is_some());
    }

    #[test]
    fn double_reset_keeps_first_lost_result_and_delivers_once() {
        let b = new_bridge(Duration::from_secs(30));
        b.begin_with_id(10).unwrap();
        assert!(b.try_begin_present(10));
        b.complete_from_os(10, Ok(InAppBrowserOutcome::Closed));
        b.reset();
        b.reset();
        assert_eq!(poll_open(b, 10), Some(Ok(InAppBrowserOutcome::Closed)));
        assert_eq!(poll_open(b, 10), None);
        assert!(b.begin(b.public).is_some());
    }

    #[test]
    fn reset_after_closed_result_keeps_the_real_outcome() {
        let b = new_bridge(Duration::from_secs(30));
        b.begin_with_id(10).unwrap();
        assert!(b.try_begin_present(10));
        b.complete_from_os(10, Ok(InAppBrowserOutcome::Closed));
        b.reset();
        assert_eq!(poll_open(b, 10), Some(Ok(InAppBrowserOutcome::Closed)));
        assert_eq!(poll_open(b, 10), None);
    }

    #[test]
    fn late_completion_of_old_id_after_reset_does_not_leak_into_next_request() {
        let b = new_bridge(Duration::from_secs(30));
        b.begin_with_id(10).unwrap();
        b.reset();
        // 古い id の遅延完了は残した結果を上書きしない。
        b.complete_from_os(10, Ok(InAppBrowserOutcome::Closed));
        assert_eq!(
            poll_open(b, 10),
            Some(Err(InAppBrowserFailure::Interrupted))
        );
        let next = b.begin(b.public).unwrap();
        b.complete_from_os(10, Err(InAppBrowserFailure::NoBrowser));
        assert_eq!(poll_open(b, next), None);
        assert_eq!(b.slot.snapshot(), Some((next, None)));
    }

    #[test]
    fn reset_without_public_request_leaves_nothing_to_poll() {
        let b = new_bridge(Duration::from_secs(30));
        let id = b.begin(b.screen).unwrap();
        b.reset();
        assert_eq!(poll_open(b, id), None);
        assert_next_requests_allowed(b);
    }

    #[test]
    fn failure_texts_never_contain_url() {
        for f in [
            InAppBrowserFailure::NoBrowser,
            InAppBrowserFailure::Internal,
            InAppBrowserFailure::InvalidUrl,
        ] {
            let (s, _) = run(Mode::Fail(f), Duration::from_secs(30));
            let t = fandhe_core::screens::in_app_browser_show::error_text(&s);
            assert!(!t.contains("example.com") && !t.contains("http"), "{t}");
        }
    }

    #[test]
    fn begin_with_id_rejects_reused_and_out_of_range_ids() {
        let b = new_bridge(Duration::from_secs(60));
        assert!(b.begin_with_id(u64::MAX).is_err());
        assert!(b.begin_with_id(0).is_err());
        assert!(b.begin_with_id(1).is_ok());
        b.complete_from_os(1, Err(InAppBrowserFailure::NoBrowser));
        b.slot.take_ready(1);
        b.public.release(1);
        // 使用済み id の再利用は拒否し、採番は壊れない。
        assert!(b.begin_with_id(1).is_err());
        assert!(b.begin(b.public).is_some_and(|id| id > 1));
    }

    /// 画面の届いた未取得の結果は、公開入口の開始が捨てずに受け取り待ちへ移し、画面はそのまま受け取る（#1383）。
    /// 受け取られない分は画面の次の開始で解放される。
    #[test]
    fn public_open_parks_unpolled_screen_result_and_screen_receives_it() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Silent, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut state = InAppBrowserShowState::default();
        request_open(&mut state);
        drive(&state, &sender, &imp, bridge);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        let screen = bridge.screen.current();
        assert!(bridge.try_begin_present(screen));
        bridge.complete_from_os(screen, Ok(InAppBrowserOutcome::Closed));
        // 画面がまだ poll していない結果で公開入口が詰まらない。
        let public = start_request(bridge, &*f, bridge.public, "https://example.com/")
            .expect("画面の未取得の結果で busy にならない");
        assert_ne!(public, screen);
        assert!(matches!(bridge.slot.snapshot_of(screen), Some(Some(Ok(_)))));
        // 画面は移された結果をそのまま受け取る（lost の Interrupted にならない）。
        pump(&mut state, &sender, &rx, &imp, bridge);
        assert_eq!(state.result, Some(Ok(())));
        assert!(bridge.slot.snapshot_of(screen).is_none());
        // 公開入口の要求はそのまま進み、公開側の poll が受け取る。
        assert!(bridge.try_begin_present(public));
        bridge.complete_from_os(public, Ok(InAppBrowserOutcome::Closed));
        assert!(matches!(poll_open(bridge, public), Some(Ok(_))));
    }

    #[test]
    fn parked_screen_result_is_released_by_next_screen_begin() {
        let b = new_bridge(Duration::from_secs(30));
        let screen = b.begin(b.screen).unwrap();
        assert!(b.try_begin_present(screen));
        b.complete_from_os(screen, Ok(InAppBrowserOutcome::Closed));
        let public = b.begin(b.public).unwrap();
        assert!(b.slot.snapshot_of(screen).is_some());
        // 公開側の進行中・未取得の要求は画面の開始から守る。
        assert!(b.begin(b.screen).is_none());
        b.complete_from_os(public, Err(InAppBrowserFailure::NoBrowser));
        assert!(b.begin(b.screen).is_none());
        assert_eq!(
            poll_open(b, public),
            Some(Err(InAppBrowserFailure::NoBrowser))
        );
        assert!(b.begin(b.screen).is_some());
        assert!(
            b.slot.snapshot_of(screen).is_none(),
            "画面の次の開始で解放される"
        );
    }

    /// 呼び出し側の id の入口も、画面の未取得の結果を受け取り待ちへ移して始め、画面はその結果をそのまま受け取れる。
    #[test]
    fn begin_with_id_parks_unpolled_screen_result() {
        let b = new_bridge(Duration::from_secs(30));
        let screen = b.begin(b.screen).unwrap();
        assert!(b.try_begin_present(screen));
        b.complete_from_os(screen, Ok(InAppBrowserOutcome::Closed));
        let public = screen + 100;
        assert_eq!(b.begin_with_id(public), Ok(()));
        assert_eq!(
            b.slot.snapshot_of(screen),
            Some(Some(Ok(InAppBrowserOutcome::Closed)))
        );
        // 受け取り待ちへ移った分も、`mark_running` の適用前は発送済みとみなし二重に発送しない。
        assert!(b.screen_dispatched());
        // 公開側の進行中は次の公開要求を断る。
        assert_eq!(b.begin_with_id(public + 1), Err(InAppBrowserFailure::Busy));
    }

    /// 画面の破棄は公開入口の待ちを失わせない（全部を捨てる `reset` だと `Interrupted` に化ける）。
    #[test]
    fn screen_release_keeps_public_wait() {
        let b = new_bridge(Duration::from_secs(30));
        let public = b.begin(b.public).unwrap();
        b.release_screen();
        assert!(b.try_begin_present(public));
        b.complete_from_os(public, Ok(InAppBrowserOutcome::Closed));
        assert_eq!(poll_open(b, public), Some(Ok(InAppBrowserOutcome::Closed)));
    }

    /// `mark_running` の適用前に画面が離れても、開き直した画面の最初の要求から OS へ渡る（#1741）。
    #[test]
    fn reopened_screen_dispatches_first_request() {
        let bridge = new_bridge(Duration::from_secs(30));
        let f = fake(Mode::Interrupt, bridge);
        let imp: Arc<dyn InAppBrowser> = f.clone();
        let (sender, rx) = channel();
        let mut left = InAppBrowserShowState::default();
        request_open(&mut left);
        drive(&left, &sender, &imp, bridge);
        // 画面が離れ、`mark_running` は適用されずに捨てられる。
        while rx.try_recv().is_ok() {}
        bridge.release_screen();
        let mut fresh = InAppBrowserShowState::default();
        request_open(&mut fresh);
        drive(&fresh, &sender, &imp, bridge);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    }

    /// 登録表の画面破棄（描画層が `ProxyApp` の `Drop` から回す）が画面の分を解く。グローバル bridge の slot は
    /// 公開入口の試験が使うため触らず、`screen_confirmed` の書き換えだけを見る（触るのはこの試験だけ）。
    #[test]
    fn screen_drop_is_registered() {
        register_teardown();
        let b = bridge();
        b.screen_confirmed.store(u64::MAX, Ordering::Release);
        fandhe_runtime::teardown::run_screen_drop();
        assert_eq!(
            b.screen_confirmed.load(Ordering::Acquire),
            b.screen.current()
        );
    }
}

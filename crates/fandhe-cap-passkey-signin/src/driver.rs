//! Phase 11（親 #92）型サンプル「パスキー・サインイン連携」（Issue #342）の effect ドライバ。
//! `fandhe_core::screens::passkey_signin`（端末依存ゼロ）の要求を観測し、`fandhe_cap_passkey_signin`
//! の [`Passkey`] を呼んで結果を `CompletionSender` 経由で返す
//! （`screens/registry.rs` の `effect` 区画から呼ばれる契約）。契約と守る範囲は
//! `fandhe_cap_passkey_signin` のモジュール doc を参照。
//!
//! - Windows: OS の UI はブロッキングのため、ワーカースレッドで [`Passkey::run`] を呼び、結果を
//!   pull 型 [`bridge`]（`RequestSlot` の facade）で毎フレーム反映する。実装は
//!   `windows_passkey::implementation()`（#343 で実装済み。**dispatch はここで最終形にしてあり、
//!   後続 issue は OS 別モジュールだけを埋める**）
//! - Android（#1280）: Credential Manager はコールバック型のため、`Passkey` trait は実装せず、
//!   `android_passkey::begin` が JNI で依頼して結果を同じ [`bridge`] へ [`drive_callback`] が毎フレーム反映する。
//!   画面の外の入口（同期の [`platform_passkey_signin`] と打ち切れる [`begin_passkey_signin`] /
//!   [`poll_passkey_signin`] / [`discard_passkey_signin`]）も同じ slot を使う
//! - macOS / Linux / iOS: 対応表で保留または非対応のため、同期で `UnsupportedPasskey`
//!   を呼び「使えない」を表示する
//! - Web（wasm32、#1510）: WebAuthn は Promise を返すため [`Passkey`] は通らず、[`begin_passkey_signin`] 系の wasm32 分岐と
//!   DOM 出力の画面用の同名の wasm32 版 `passkey_signin_effect`（`fandhe_platform_web::Applier` を受け取る）が
//!   同じ [`bridge`] を共有する（`contract` の「Web（wasm32）」）。要求の発行は `web.rs`

use crate::contract::{PasskeyOp, PasskeyOutcome, PasskeySummary};
use crate::error::PasskeySigninError;
use fandhe_core::screens::passkey_signin::{
    CoreOutcome, CoreSummary, CredentialMemo, PasskeyAction, PasskeySigninState, take_request,
};

#[cfg(any(not(target_arch = "wasm32"), test))]
use fandhe_runtime::CompletionSender;

/// OS 別の [`Passkey`] 実装を返す（画面の状態型に依存しない入口、`docs/architecture/consumer-app-structure.md` §8.2）。
/// Android はコールバック型のため、`run` は Credential Manager の完了まで待つ（期限は置かない。OS の UI の応答待ちを
/// 推測の期限で失敗にしない）。UI スレッドから呼ばない。待ちを打ち切りたいときは [`begin_passkey_signin`] /
/// [`poll_passkey_signin`] / [`discard_passkey_signin`] を使う。同時に 1 件だけで、先行が終わるまで後から呼ぶと
/// `Internal` で即座に戻る（先行は置き換えない）。Activity 再生成で待っている呼び出しは `Internal` で戻る。
/// Windows 以外の非対応 OS は常に `Unsupported`。
pub fn platform_passkey_signin() -> Box<dyn crate::contract::Passkey> {
    register_teardown();
    #[cfg(target_os = "windows")]
    return crate::windows::implementation();
    #[cfg(target_os = "android")]
    return Box::new(CallbackPasskey);
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    return Box::new(crate::contract::UnsupportedPasskey);
}

fn op_of(action: PasskeyAction) -> PasskeyOp {
    match action {
        PasskeyAction::Register => PasskeyOp::Register,
        PasskeyAction::SignIn => PasskeyOp::SignIn,
    }
}

fn to_summary(s: PasskeySummary) -> CoreSummary {
    CoreSummary {
        rp_id: s.rp_id,
        credential_id: CredentialMemo(s.credential_id.as_bytes().to_vec()),
        user_present: s.user_present,
        user_verified: s.user_verified,
        signature_len: s.signature_len,
    }
}

/// `PasskeySigninError` を画面用の結果へ写像する。内部構造・入力値は出さず固定文言だけにする
/// （security.md A09）。応答不整合は成功にせず失敗として見せる。
fn to_outcome(result: Result<PasskeyOutcome, PasskeySigninError>) -> Result<CoreOutcome, String> {
    match result {
        Ok(PasskeyOutcome::Registered(s)) => Ok(CoreOutcome::Registered(to_summary(s))),
        Ok(PasskeyOutcome::AssertionReturned(s)) => {
            Ok(CoreOutcome::AssertionReturned(to_summary(s)))
        }
        Ok(PasskeyOutcome::NotAllowed) => Ok(CoreOutcome::NotAllowed),
        Err(PasskeySigninError::Unsupported) => Ok(CoreOutcome::Unsupported),
        Err(PasskeySigninError::InvalidInput) => {
            Err(fandhe_core::screens::passkey_signin::MISMATCH_TEXT.to_string())
        }
        Err(_) => Err("パスキーの操作を完了できませんでした".to_string()),
    }
}

/// ワーカースレッド・OS コールバック・Promise の確定と UI スレッドの橋渡し（Windows・Android・Web、pull 型、
/// `RequestSlot` の facade）。他機能とは共有しない本機能専用の [`SLOT`](bridge::SLOT)。
///
/// Android と Web では、画面 effect（`SCREEN_OWNER`）と公開入口（[`begin_passkey_signin`]・Android の同期の
/// [`platform_passkey_signin`]、`PUBLIC`）が持ち主の印で分けて共有する（`consumer-app-structure.md` §8.2）。
/// Web の画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
/// Windows は画面のワーカーだけが使う。ホストのテストでも slot の扱いを確かめるため、`test` でもコンパイルする。
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    target_arch = "wasm32",
    test
))]
#[cfg_attr(
    not(any(target_os = "windows", target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) mod bridge {
    use crate::contract::PasskeyOutcome;
    use crate::error::PasskeySigninError;

    use fandhe_runtime::request_slot::RequestSlot;
    #[cfg(any(target_os = "android", target_arch = "wasm32", test))]
    use fandhe_runtime::request_slot::{PublicEntry, SlotOwner};

    /// OS の生の結果。画面用への写像は取り出す側が行う
    /// （画面経由でも公開入口 `poll_passkey_signin` でも同じ slot を使う）。
    pub(crate) type Outcome = Result<PasskeyOutcome, PasskeySigninError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();

    /// 依頼直前に呼ぶ。戻り値の `request_id` をワーカーへ渡す（Windows 用。Android は持ち主の印で登録する）。
    #[cfg(any(target_os = "windows", test))]
    pub(crate) fn begin() -> u64 {
        SLOT.begin()
    }

    /// 画面 effect が追う自分の分の要求（Android・Web）。
    #[cfg(any(target_os = "android", target_arch = "wasm32", test))]
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（Android・Web。poll・discard の直列化を含む）。
    #[cfg(any(target_os = "android", target_arch = "wasm32", test))]
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求と、公開側（`public`）の未取得の結果は置き換えない。自分の未取得の結果は置き換える。
    /// Credential Manager の UI は同時に 1 要求しか持てず、後続が先行を置き換えても先行の UI は取り消せないため、置き換えない。
    /// ホストのテストが独立の slot で回すため、slot と持ち主を引数で受ける。
    #[cfg(any(target_os = "android", target_arch = "wasm32", test))]
    pub(crate) fn begin_screen(
        slot: &RequestSlot<Outcome>,
        owner: &SlotOwner,
        public: &SlotOwner,
    ) -> Option<u64> {
        owner.begin_excluding(slot, &[public])
    }

    /// 公開入口の開始。進行中の要求と自分の未取得の結果があれば `None`（busy）。画面側の届いた未取得の結果は
    /// 捨てずに画面の受け取り待ちへ移す。登録できたら `start` で OS へ依頼し、依頼自体の失敗は slot と印を空けて返す
    /// （結果は届かない）。ホストのテストが `start` を差し替えるため、OS・ブラウザ呼び出しを引数で受ける。
    #[cfg(any(target_os = "android", target_arch = "wasm32", test))]
    pub(crate) fn begin_public(
        op: crate::contract::PasskeyOp,
        start: impl FnOnce(u64, crate::contract::PasskeyOp) -> Result<(), PasskeySigninError>,
    ) -> Result<u64, PasskeySigninError> {
        let request_id = PUBLIC
            .begin(&SLOT, &SCREEN_OWNER)
            .ok_or(PasskeySigninError::Internal)?;
        if let Err(e) = start(request_id, op) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// OS・ワーカーからの結果を置く。`request_id` 不一致・未登録・既に結果ありは捨てて `false`（先に届いたものだけを採る）。
    /// 打ち切られた要求の遅れた結果は持ち主がいないため、次の開始が置き換えて捨てる。
    pub(crate) fn deliver(
        request_id: u64,
        result: Result<PasskeyOutcome, PasskeySigninError>,
    ) -> bool {
        SLOT.deliver(request_id, result)
    }

    /// 失われた要求を公開側へ知らせる値（Web には再生成の reset が無く、通常は起きない）。
    #[cfg(any(target_os = "android", target_arch = "wasm32", test))]
    pub(crate) fn lost() -> Outcome {
        Err(PasskeySigninError::Internal)
    }

    /// Web の公開入口の discard。自分の要求を捨てたとき（自分の現在の要求のとき）だけ `abort` で取り消しを依頼する。
    /// 取り消しの確定（`AbortError` → `NotAllowed`）が届くまで slot は残り、次の開始は busy のまま。
    /// ホストのテストが差し替えるため、ブラウザ呼び出しを引数で受ける。
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn discard_public(request_id: u64, abort: impl FnOnce(u64)) -> bool {
        let discarded = PUBLIC.discard(&SLOT, request_id);
        if discarded {
            abort(request_id);
        }
        discarded
    }

    /// Activity 再生成直後に呼ぶ。保留中の要求は復元せず破棄し、旧 `request_id` の完了を無視させる。持ち主の印は残し、
    /// 画面は次の poll で失敗に、公開側（同期の待ちを含む）は次の poll で失われた要求を 1 度だけ通知される。
    /// 公開側の届いた未取得の結果は残し、そのまま取り出させる（登録済みの資格情報を失敗にせず、再試行で重複させない。
    /// `PublicEntry::reset`）。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn reset() {
        PUBLIC.reset(&SLOT);
    }
}

/// Android 版の [`Passkey`]（[`platform_passkey_signin`]）。[`begin_passkey_signin`] と同じ経路で始め、
/// 結果が届くか要求が失われるまで待つ。
#[cfg(target_os = "android")]
struct CallbackPasskey;

#[cfg(target_os = "android")]
impl crate::contract::Passkey for CallbackPasskey {
    fn run(&self, op: PasskeyOp) -> Result<PasskeyOutcome, PasskeySigninError> {
        let request_id = begin_passkey_signin(op)?;
        bridge::PUBLIC.wait(&bridge::SLOT, request_id, bridge::lost)
    }
}

/// 公開入口（Android・Web）: パスキーの登録・サインインを OS（Android は Credential Manager、Web は WebAuthn）へ依頼し、
/// 結果を受け取るための要求 id を返す。結果は [`poll_passkey_signin`] で 1 度だけ取り出す。待ちを打ち切るときは
/// [`discard_passkey_signin`] で捨てる（Android の同期の [`platform_passkey_signin`] は OS の完了まで待つ。打ち切れるのはこちら）。
/// 塞がないので UI スレッドから呼んでもよい。
///
/// - 進行中の要求（画面経由を含む）・自分の結果が未取得の間・失われた要求をまだ poll / discard で回収していない間は
///   `Internal` で断る（busy）
/// - 画面側の届いた未取得の結果は捨てずに画面の受け取り待ちへ移して始める（画面はそのまま受け取る）
/// - 依頼自体の失敗は `Err`（結果は届かない）。Android は RP ID 未設定・不正なら OS を呼ばずに `Unsupported`
/// - Web は `create` / `get` を呼び出しの同期区間で呼ぶ（transient activation が要るため、利用者の操作に続けて呼ぶ）。
///   secure context でない・`navigator.credentials` か `PublicKeyCredential` が無い → `Unsupported`、`location.hostname` が空・
///   乱数か `AbortController` を作れない → `Internal`、同期例外は `Unsupported` に写る名前なら `Unsupported`、ほかは `Internal`
/// - Android・Web 以外は `Unsupported`。Windows は同期の `platform_passkey_signin().run` が OS の UI の応答まで塞いで実結果を返すため、
///   ワーカースレッドからそちらを使う（そのほかの OS はどちらも `Unsupported`）
#[cfg(any(target_os = "android", target_arch = "wasm32"))]
pub fn begin_passkey_signin(op: PasskeyOp) -> Result<u64, PasskeySigninError> {
    register_teardown();
    #[cfg(target_os = "android")]
    let start = crate::android::begin;
    #[cfg(target_arch = "wasm32")]
    let start = crate::web::begin_request;
    bridge::begin_public(op, start)
}

/// Android・Web 以外では成功へ倒さず `Unsupported`。
#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
pub fn begin_passkey_signin(op: PasskeyOp) -> Result<u64, PasskeySigninError> {
    register_teardown();
    let _ = op;
    Err(PasskeySigninError::Unsupported)
}

/// [`begin_passkey_signin`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着（`None` のまま）なら OS はまだ進行中で、
/// 待てないときは [`discard_passkey_signin`] で打ち切る。旧 id・公開入口でない id・取り出し済み・捨てた id・0・
/// 対象外の OS は `None`。要求が失われた（Activity 再生成）ときは `Err(Internal)` を 1 度だけ返す。
/// Web で `pagehide` により取り消された要求は `Ok(NotAllowed)` を返す。
///
/// 打ち切った（`discard` した）要求は、OS 側で後から完了しうる（未確定。登録なら資格情報が作られうる）。そのため結果は届かない。
/// 並行して同じ id を poll しても、結果が二重に返ることはない。
pub fn poll_passkey_signin(request_id: u64) -> Option<Result<PasskeyOutcome, PasskeySigninError>> {
    register_teardown();
    #[cfg(any(target_os = "android", target_arch = "wasm32"))]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, bridge::lost)
    }
    #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_passkey_signin`] の自分の要求を捨てて待ちを打ち切る。`request_id` が公開入口の現在の要求のときだけ `true`
/// （他人の id・取り出し済み・0・対象外の OS は `false`）。以後 [`poll_passkey_signin`] は `None`。
///
/// 外すのは受け取りの印だけ（OS が進行中なら slot は残す）。Android は OS の UI を閉じない。Web は捨てたうえで要求の
/// `AbortController` で `abort()` する（間に合わず登録が済むと資格情報は作られうる）。捨てた要求は OS 側で後から完了しうる（未確定）。
/// 後から届いた結果は id で照合して捨て、新しい要求へ結びつけない。OS がまだ進行中（Web は Promise の確定まで）の間は、次の開始
/// （画面・公開とも）は busy で断られる（OS の UI を重ねないため）。
pub fn discard_passkey_signin(request_id: u64) -> bool {
    register_teardown();
    #[cfg(target_os = "android")]
    {
        bridge::PUBLIC.discard(&bridge::SLOT, request_id)
    }
    #[cfg(target_arch = "wasm32")]
    {
        bridge::discard_public(request_id, crate::web::abort_public)
    }
    #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
    {
        let _ = request_id;
        false
    }
}

/// 登録表（`fandhe_runtime::teardown`）から呼ばれる。slot と `android_passkey` の保留を捨てる（Java 側は `onDestroy` で追跡を外し済み）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    bridge::reset();
    crate::android::reset();
}

/// 公開入口などの先行が進行中で、画面の依頼を受けられないときの表示。
#[cfg(any(target_os = "android", target_arch = "wasm32", test))]
const BUSY_MESSAGE: &str = "他のパスキー操作が処理中です。完了後にもう一度お試しください";

/// 依頼が失われた（再生成・別の依頼への置き換え）ときの表示。
#[cfg(any(target_os = "android", test))]
const LOST_MESSAGE: &str = "パスキー操作が中断されました。もう一度お試しください";

/// Android 版の effect ドライバ本体。`begin` が `Err` なら依頼自体の失敗としてその場で結果を置く
/// （RP ID 未設定・不正は `Unsupported`、OS を呼ばずに「使えない」になる）。先行（公開入口の待ち）が
/// 進行中なら置き換えず、画面には失敗として返す。
#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn drive_callback(
    state: &PasskeySigninState,
    sender: &CompletionSender<PasskeySigninState>,
    slot: &'static fandhe_runtime::request_slot::RequestSlot<bridge::Outcome>,
    owner: &'static fandhe_runtime::request_slot::SlotOwner,
    public: &'static fandhe_runtime::request_slot::SlotOwner,
    begin: fn(u64, PasskeyOp) -> Result<(), PasskeySigninError>,
) {
    use fandhe_core::screens::passkey_signin::{PasskeyPhase, finish, mark_running};

    if let Some(view) = take_request(state) {
        let _ = sender.send(Box::new(mark_running));
        let generation = view.generation;
        let Some(request_id) = bridge::begin_screen(slot, owner, public) else {
            let _ = sender.send(Box::new(move |s: &mut PasskeySigninState| {
                finish(s, generation, Err(BUSY_MESSAGE.to_string()));
            }));
            return;
        };
        if let Err(e) = begin(request_id, op_of(view.action)) {
            slot.deliver(request_id, Err(e));
        }
        return;
    }
    if state.phase != PasskeyPhase::Running {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish_owned(
        slot,
        owner,
        sender,
        |_request_id| {},
        move |s: &mut PasskeySigninState, raw| {
            // 反映できたとき（`Idle` へ戻っていないとき）だけ `true` を返す。
            if s.phase != PasskeyPhase::Idle {
                finish(s, generation, to_outcome(raw));
                true
            } else {
                false
            }
        },
        move |s: &mut PasskeySigninState| {
            finish(s, generation, Err(LOST_MESSAGE.to_string()));
        },
    );
}

/// `registry.rs` から配線される effect ドライバ（Android: pull 型 bridge）。
#[cfg(target_os = "android")]
pub fn passkey_signin_effect(
    state: &PasskeySigninState,
    sender: &CompletionSender<PasskeySigninState>,
) {
    register_teardown();
    drive_callback(
        state,
        sender,
        &bridge::SLOT,
        &bridge::SCREEN_OWNER,
        bridge::PUBLIC.owner(),
        crate::android::begin,
    );
}

/// Windows 版の effect ドライバ。要求を観測したらワーカーで OS の UI を出し、保留中は毎フレーム結果を拾う。
#[cfg(target_os = "windows")]
pub fn passkey_signin_effect(
    state: &PasskeySigninState,
    sender: &CompletionSender<PasskeySigninState>,
) {
    register_teardown();
    use fandhe_core::screens::passkey_signin::{PasskeyPhase, finish, mark_running};

    if let Some(view) = take_request(state) {
        // `mark_running` の反映前に次フレームが同じ要求を観測しても、二重に OS の UI を出さない。
        if bridge::SLOT.snapshot().is_some() {
            return;
        }
        let _ = sender.send(Box::new(mark_running));
        let request_id = bridge::begin();
        let op = op_of(view.action);
        // HWND の取得などは UI スレッドで済ませ、ブロッキングの呼び出しだけをワーカーへ渡す。
        let passkey = platform_passkey_signin();
        let spawned = std::thread::Builder::new()
            .name("passkey".into())
            .spawn(move || {
                bridge::deliver(request_id, passkey.run(op));
            });
        if spawned.is_err() {
            bridge::deliver(request_id, Err(PasskeySigninError::Internal));
        }
        return;
    }

    if state.phase != PasskeyPhase::Running {
        return;
    }
    let generation = state.generation;
    fandhe_runtime::request_slot::poll_and_finish(
        &bridge::SLOT,
        sender,
        |_request_id| {},
        move |s: &mut PasskeySigninState, raw| {
            // 反映できたとき（`Idle` へ戻っていないとき）だけ `true` を返す。
            if s.phase != PasskeyPhase::Idle {
                finish(s, generation, to_outcome(raw));
                true
            } else {
                false
            }
        },
    );
}

/// 同期経路（macOS・Linux・iOS）: [`Passkey`] を呼んで結果を反映する。
#[cfg(any(
    not(any(target_os = "windows", target_os = "android", target_arch = "wasm32")),
    test
))]
#[cfg_attr(
    any(target_os = "windows", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
fn drive_sync(
    state: &PasskeySigninState,
    sender: &CompletionSender<PasskeySigninState>,
    passkey: &dyn crate::contract::Passkey,
) {
    use fandhe_core::screens::passkey_signin::{finish, mark_running};

    let Some(view) = take_request(state) else {
        return;
    };
    let _ = sender.send(Box::new(mark_running));
    let outcome = to_outcome(passkey.run(op_of(view.action)));
    let generation = view.generation;
    let _ = sender.send(Box::new(move |s: &mut PasskeySigninState| {
        finish(s, generation, outcome);
    }));
}

/// `registry.rs` から配線される effect ドライバ（Windows・Android・Web 以外）。保留・非対応の OS では
/// 常に「使えない」を表示する。wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(any(target_os = "windows", target_os = "android", target_arch = "wasm32")))]
pub fn passkey_signin_effect(
    state: &PasskeySigninState,
    sender: &CompletionSender<PasskeySigninState>,
) {
    register_teardown();
    drive_sync(state, sender, &crate::contract::UnsupportedPasskey);
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ `create` / `get` を呼ぶ
/// （押下に続く同期区間の中で。transient activation が要る）。effect はマイクロタスクへ退避されて同じ世代を再観測するため、
/// マウントごとの発送済み世代で二重に発送しない。slot は進行中の印にだけ使い（公開入口と互いに置き換えない。先行があれば
/// 「処理中」の失敗を表示する）、確定したら slot と印を空けてから画面へ書き戻す。破棄済みマウントへの書き戻しは `Applier::apply` が捨てる。
#[cfg(target_arch = "wasm32")]
pub fn passkey_signin_effect(
    state: &PasskeySigninState,
    applier: &fandhe_platform_web::Applier<PasskeySigninState>,
) {
    register_teardown();
    use fandhe_core::screens::passkey_signin::{finish, mark_running};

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
    let Some(request_id) =
        bridge::begin_screen(&bridge::SLOT, &bridge::SCREEN_OWNER, bridge::PUBLIC.owner())
    else {
        applier.apply(move |s| finish(s, generation, Err(BUSY_MESSAGE.to_string())));
        return;
    };
    let finish_with = move |applier: &fandhe_platform_web::Applier<PasskeySigninState>,
                            result: bridge::Outcome| {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
        let outcome = to_outcome(result);
        applier.apply(move |s| finish(s, generation, outcome));
    };
    let done = applier.clone();
    let started = crate::web::start_screen(mount_id, generation, op_of(view.action), move |r| {
        finish_with(&done, r)
    });
    if let Err(e) = started {
        finish_with(applier, e.for_screen());
    }
}

/// `bridge` のプロセス static を触るテストと `frame` を直列化する。
#[cfg(test)]
pub(crate) static BRIDGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 本物の `bridge` の static を触るテストの前処理。[`BRIDGE_TEST_LOCK`] を取り、slot と画面・公開側の持ち主の印を空へ戻す。
#[cfg(test)]
pub(crate) fn fresh_bridge() -> std::sync::MutexGuard<'static, ()> {
    let g = BRIDGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    bridge::SLOT.reset();
    bridge::SCREEN_OWNER.release(bridge::SCREEN_OWNER.current());
    bridge::PUBLIC
        .owner()
        .release(bridge::PUBLIC.owner().current());
    g
}

/// 画面（`ProxyApp`）の破棄（`on_screen_drop`、#1741）で、画面の分の追跡だけを空ける。
/// Windows は slot を画面のワーカーだけが使う（公開入口は同期で slot を通らない）ため全部空ける。残すと取り出す画面の
/// 無い結果が残り、開き直した画面の要求が発送されない。OS の UI はウィンドウに対してモーダルで、走っている間に画面は離れない。
/// Android は画面の開始が自分の未取得の結果を置き換えるため何もしない（slot は公開入口と共有し、その待ちを失わせない）。
/// Web はマウントの解放（`crate::web::register_release`）が受け持つ。
fn release_screen() {
    #[cfg(target_os = "windows")]
    bridge::SLOT.reset();
}

/// 画面の破棄と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453・#1741）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    let t =
        fandhe_runtime::teardown::Teardown::new("passkey-signin").on_screen_drop(release_screen);
    #[cfg(target_os = "android")]
    let t = t.on_android_recreate(crate::reset_pending_tracking);
    fandhe_runtime::teardown::register(t);
}

#[cfg(test)]
mod tests {
    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use super::*;
    use crate::contract::CredentialId;

    fn summary() -> PasskeySummary {
        PasskeySummary {
            rp_id: "localhost".into(),
            credential_id: CredentialId::from_bytes(vec![1, 2]),
            user_present: true,
            user_verified: true,
            signature_len: Some(64),
        }
    }

    #[test]
    fn to_outcome_covers_all_arms() {
        assert!(matches!(
            to_outcome(Ok(PasskeyOutcome::Registered(summary()))),
            Ok(CoreOutcome::Registered(s)) if s.credential_id.0 == vec![1, 2]
        ));
        assert!(matches!(
            to_outcome(Ok(PasskeyOutcome::AssertionReturned(summary()))),
            Ok(CoreOutcome::AssertionReturned(_))
        ));
        assert!(matches!(
            to_outcome(Ok(PasskeyOutcome::NotAllowed)),
            Ok(CoreOutcome::NotAllowed)
        ));
        assert!(matches!(
            to_outcome(Err(PasskeySigninError::Unsupported)),
            Ok(CoreOutcome::Unsupported)
        ));
        // 不整合（clientData・フラグ・資格情報のどれ）も同じ固定文言の失敗になる。
        assert_eq!(
            to_outcome(Err(PasskeySigninError::InvalidInput)),
            Err(fandhe_core::screens::passkey_signin::MISMATCH_TEXT.to_string())
        );
        let failed = to_outcome(Err(PasskeySigninError::Internal)).unwrap_err();
        assert!(!failed.contains("passkey"));
    }

    #[test]
    fn bridge_drops_stale_request_id_and_second_deliver() {
        let _g = BRIDGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let id = bridge::begin();
        assert!(!bridge::deliver(id + 1000, Ok(PasskeyOutcome::NotAllowed)));
        assert!(bridge::SLOT.snapshot().is_some_and(|(_, r)| r.is_none()));
        assert!(bridge::deliver(id, Ok(PasskeyOutcome::NotAllowed)));
        assert!(!bridge::deliver(
            id,
            Ok(PasskeyOutcome::Registered(summary()))
        ));
        let (_, ready) = bridge::SLOT.snapshot().expect("begin 済み");
        assert_eq!(ready, Some(Ok(PasskeyOutcome::NotAllowed)));
        bridge::SLOT.clear(id);
    }

    mod callback_path {
        use super::*;
        use fandhe_core::screens::passkey_signin as screen;
        use fandhe_runtime::request_slot::{RequestSlot, SlotOwner};
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// 独立 slot で 1 フレーム進め、送られた更新を状態へ適用する。
        fn frame(
            s: &mut PasskeySigninState,
            slot: &'static RequestSlot<bridge::Outcome>,
            owner: &'static SlotOwner,
            public: &'static SlotOwner,
            begin: fn(u64, PasskeyOp) -> Result<(), PasskeySigninError>,
        ) {
            let _g = crate::driver::BRIDGE_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive_callback(s, &sender, slot, owner, public, begin);
            while let Ok(apply) = rx.try_recv() {
                apply(s);
            }
        }

        /// 公開入口の要求が無いことを表す持ち主（独立 slot のテスト用）。
        static NO_PUBLIC: SlotOwner = SlotOwner::new();

        fn ok_begin(_id: u64, _op: PasskeyOp) -> Result<(), PasskeySigninError> {
            Ok(())
        }
        // 呼び出し回数を検査するテストごとに専用の計数関数を使う（他のテストの呼び出しが混ざらない）。
        static CALLS_PENDING: AtomicUsize = AtomicUsize::new(0);
        fn counting_begin_pending(_id: u64, _op: PasskeyOp) -> Result<(), PasskeySigninError> {
            CALLS_PENDING.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        static CALLS_BUSY: AtomicUsize = AtomicUsize::new(0);
        fn counting_begin_busy(_id: u64, _op: PasskeyOp) -> Result<(), PasskeySigninError> {
            CALLS_BUSY.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn unsupported_begin(_id: u64, _op: PasskeyOp) -> Result<(), PasskeySigninError> {
            Err(PasskeySigninError::Unsupported)
        }
        fn failing_begin(_id: u64, _op: PasskeyOp) -> Result<(), PasskeySigninError> {
            Err(PasskeySigninError::Internal)
        }

        #[test]
        fn accepted_request_runs_then_delivered_result_is_applied_once() {
            static SLOT: RequestSlot<bridge::Outcome> = RequestSlot::new();
            static OWNER: SlotOwner = SlotOwner::new();
            let mut s = PasskeySigninState::default();
            screen::sign_in(&mut s);
            frame(&mut s, &SLOT, &OWNER, &NO_PUBLIC, counting_begin_pending);
            assert_eq!(s.phase, screen::PasskeyPhase::Running);
            let (id, _) = SLOT.snapshot().expect("begin 済み");
            // 保留中に再度観測しても begin は二度呼ばれない。
            let before = CALLS_PENDING.load(Ordering::SeqCst);
            frame(&mut s, &SLOT, &OWNER, &NO_PUBLIC, counting_begin_pending);
            assert_eq!(CALLS_PENDING.load(Ordering::SeqCst), before);
            assert!(SLOT.deliver(id, Ok(PasskeyOutcome::NotAllowed)));
            frame(&mut s, &SLOT, &OWNER, &NO_PUBLIC, counting_begin_pending);
            assert_ne!(s.phase, screen::PasskeyPhase::Running);
            assert!(SLOT.snapshot().is_none());
        }

        #[test]
        fn begin_error_shows_unsupported_or_failure() {
            static SLOT_U: RequestSlot<bridge::Outcome> = RequestSlot::new();
            static OWNER_U: SlotOwner = SlotOwner::new();
            let mut s = PasskeySigninState::default();
            screen::register(&mut s);
            frame(&mut s, &SLOT_U, &OWNER_U, &NO_PUBLIC, unsupported_begin);
            frame(&mut s, &SLOT_U, &OWNER_U, &NO_PUBLIC, unsupported_begin);
            assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
            assert!(s.registered.is_none());

            static SLOT_F: RequestSlot<bridge::Outcome> = RequestSlot::new();
            static OWNER_F: SlotOwner = SlotOwner::new();
            let mut s = PasskeySigninState::default();
            screen::sign_in(&mut s);
            frame(&mut s, &SLOT_F, &OWNER_F, &NO_PUBLIC, failing_begin);
            frame(&mut s, &SLOT_F, &OWNER_F, &NO_PUBLIC, failing_begin);
            assert!(s.status.is_empty() && s.error.starts_with(screen::FAILED_PREFIX));
        }

        #[test]
        fn public_request_is_not_replaced_and_not_taken_by_screen() {
            static SLOT: RequestSlot<bridge::Outcome> = RequestSlot::new();
            static OWNER: SlotOwner = SlotOwner::new();
            static PUBLIC_OWNER: SlotOwner = SlotOwner::new();
            // 公開入口の要求が進行中のとき、画面の要求は OS を呼ばず「処理中」の失敗になる。
            let public = PUBLIC_OWNER.begin(&SLOT).expect("空き");
            let before = CALLS_BUSY.load(Ordering::SeqCst);
            let mut s = PasskeySigninState::default();
            screen::sign_in(&mut s);
            frame(&mut s, &SLOT, &OWNER, &PUBLIC_OWNER, counting_begin_busy);
            assert_eq!(CALLS_BUSY.load(Ordering::SeqCst), before);
            assert_eq!(s.phase, screen::PasskeyPhase::Idle);
            assert!(s.error.contains(BUSY_MESSAGE));
            // 公開側の id は置き換わらず、結果も画面に取られない。
            assert!(SLOT.deliver(public, Ok(PasskeyOutcome::NotAllowed)));
            frame(&mut s, &SLOT, &OWNER, &PUBLIC_OWNER, counting_begin_busy);
            let (id, ready) = SLOT.snapshot().expect("公開側の保留が残る");
            assert_eq!(id, public);
            assert!(ready.is_some());
        }

        #[test]
        fn screen_request_fails_instead_of_hanging_when_slot_is_reset() {
            static SLOT: RequestSlot<bridge::Outcome> = RequestSlot::new();
            static OWNER: SlotOwner = SlotOwner::new();
            let mut s = PasskeySigninState::default();
            screen::sign_in(&mut s);
            frame(&mut s, &SLOT, &OWNER, &NO_PUBLIC, ok_begin);
            assert_eq!(s.phase, screen::PasskeyPhase::Running);
            // Activity 再生成で slot が空になっても、画面は Running のまま止まらず失敗で確定する。
            SLOT.reset();
            frame(&mut s, &SLOT, &OWNER, &NO_PUBLIC, ok_begin);
            assert_eq!(s.phase, screen::PasskeyPhase::Idle);
            assert!(s.error.contains(LOST_MESSAGE));
        }

        #[test]
        fn result_after_reset_is_dropped() {
            static SLOT: RequestSlot<bridge::Outcome> = RequestSlot::new();
            let id = SLOT.begin();
            SLOT.reset();
            assert!(!SLOT.deliver(id, Ok(PasskeyOutcome::NotAllowed)));
        }

        /// 公開入口（begin / poll / discard と同期の待ち）の slot の扱い。本物の `bridge` の static を使う。
        mod public_entry {
            use super::*;

            use crate::driver::fresh_bridge as fresh;

            fn begin() -> Result<u64, PasskeySigninError> {
                bridge::begin_public(PasskeyOp::SignIn, ok_begin)
            }

            fn poll(id: u64) -> Option<bridge::Outcome> {
                bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
            }

            fn screen_begin() -> Option<u64> {
                bridge::begin_screen(&bridge::SLOT, &bridge::SCREEN_OWNER, bridge::PUBLIC.owner())
            }

            /// 先行が進行中・未取得の間は busy。依頼自体の失敗（RP ID 未設定の `Unsupported` 等）は slot を空けて返し、次を受け付ける。
            #[test]
            fn busy_while_in_flight_and_failed_start_frees_the_slot() {
                let _g = fresh();
                let first = begin().unwrap();
                assert_eq!(begin(), Err(PasskeySigninError::Internal));
                assert!(bridge::deliver(first, Ok(PasskeyOutcome::NotAllowed)));
                assert_eq!(begin(), Err(PasskeySigninError::Internal));
                assert_eq!(poll(first), Some(Ok(PasskeyOutcome::NotAllowed)));
                assert_eq!(poll(first), None);

                assert_eq!(
                    bridge::begin_public(PasskeyOp::Register, unsupported_begin),
                    Err(PasskeySigninError::Unsupported)
                );
                assert!(bridge::SLOT.snapshot().is_none());
                assert!(begin().is_ok(), "依頼の失敗の後は次を受け付ける");
            }

            /// 打ち切り: poll は `None` のまま戻れ、OS が進行中の間は次の開始が busy。後から届いた結果は捨て、
            /// 次の要求へ結びつかない（OS の UI を重ねない）。
            #[test]
            fn discard_gives_up_waiting_and_drops_the_late_result() {
                let _g = fresh();
                let first = begin().unwrap();
                assert_eq!(poll(first), None);
                assert!(bridge::PUBLIC.discard(&bridge::SLOT, first));
                assert!(!bridge::PUBLIC.discard(&bridge::SLOT, first));
                assert_eq!(poll(first), None);
                assert!(begin().is_err());
                assert!(screen_begin().is_none());
                assert!(bridge::deliver(first, Ok(PasskeyOutcome::NotAllowed)));
                let second = begin().expect("OS の完了後は次を受け付ける");
                assert_ne!(first, second);
                assert_eq!(poll(first), None);
                assert_eq!(poll(second), None, "古い結果が新しい要求へ結びつかない");
                assert!(bridge::deliver(
                    second,
                    Err(PasskeySigninError::Unsupported)
                ));
                assert_eq!(poll(second), Some(Err(PasskeySigninError::Unsupported)));
            }

            /// 同期の待ち（`platform_passkey_signin` が使う `wait`）は、結果が届けば戻り、再生成の `reset` でも
            /// `Internal` で戻る。戻らなければ期限で落とす（テストを止めない）。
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
                assert!(bridge::deliver(id, Ok(PasskeyOutcome::NotAllowed)));
                assert_eq!(rx.recv_timeout(limit), Ok(Ok(PasskeyOutcome::NotAllowed)));

                let id = begin().unwrap();
                let rx = wait(id);
                bridge::reset();
                assert_eq!(
                    rx.recv_timeout(limit),
                    Ok(Err(PasskeySigninError::Internal))
                );
                assert!(begin().is_ok());
            }

            /// 画面の破棄（登録表の `on_screen_drop`、#1741）は、公開側の届いた未取得の結果を消さない。
            #[test]
            fn screen_drop_keeps_public_ready_result() {
                let _g = fresh();
                register_teardown();
                assert!(fandhe_runtime::teardown::registered("passkey-signin"));
                let id = begin().unwrap();
                assert!(bridge::deliver(id, Ok(PasskeyOutcome::NotAllowed)));
                fandhe_runtime::teardown::run_screen_drop();
                assert_eq!(poll(id), Some(Ok(PasskeyOutcome::NotAllowed)));
            }

            /// 再生成の reset は、公開側の届いた未取得の結果を消さない（登録済みを失敗にせず、再試行で重複させない）。
            #[test]
            fn reset_keeps_public_ready_result() {
                let _g = fresh();
                let id = begin().unwrap();
                assert!(bridge::deliver(id, Ok(PasskeyOutcome::NotAllowed)));
                bridge::reset();
                assert_eq!(poll(id), Some(Ok(PasskeyOutcome::NotAllowed)));
            }

            /// 画面と公開入口は互いの進行中の要求を置き換えない。画面側の届いた未取得の結果は、公開入口の開始が
            /// 捨てずに画面の受け取り待ちへ移す。
            #[test]
            fn screen_and_public_exclude_each_other() {
                let _g = fresh();
                let screen = screen_begin().unwrap();
                assert!(begin().is_err());
                assert!(bridge::deliver(screen, Ok(PasskeyOutcome::NotAllowed)));
                let public = begin().expect("画面の結果は退避して始める");
                assert_eq!(
                    bridge::SLOT.snapshot_of(screen),
                    Some(Some(Ok(PasskeyOutcome::NotAllowed)))
                );
                assert!(screen_begin().is_none());
                assert!(bridge::deliver(
                    public,
                    Err(PasskeySigninError::Unsupported)
                ));
                // 公開側の未取得の結果は画面から守る。
                assert!(screen_begin().is_none());
                assert_eq!(poll(public), Some(Err(PasskeySigninError::Unsupported)));
                assert!(screen_begin().is_some());
            }

            /// Web の discard: 自分の現在の要求のときだけ `abort` を依頼し、Promise の確定までは busy のまま。
            /// 確定した結果は新しい要求へ結びつかない。他人の id・0・2 度目は何もしない。
            #[test]
            fn web_discard_aborts_only_own_request_and_keeps_busy_until_settled() {
                let _g = fresh();
                let first = begin().unwrap();
                let mut aborted = Vec::new();
                for other in [0, first + 1] {
                    assert!(!bridge::discard_public(other, |i| aborted.push(i)));
                }
                assert!(aborted.is_empty(), "他人の id は取り消さない");
                assert!(bridge::discard_public(first, |i| aborted.push(i)));
                assert_eq!(aborted, [first], "進行中の要求の取り消しを依頼する");
                assert!(!bridge::discard_public(first, |i| aborted.push(i)));
                assert_eq!(aborted, [first], "捨てていない要求は取り消さない");
                assert_eq!(poll(first), None);
                assert_eq!(begin(), Err(PasskeySigninError::Internal), "確定までは断る");
                assert!(screen_begin().is_none());
                assert!(bridge::deliver(first, Ok(PasskeyOutcome::NotAllowed)));
                let next = begin().expect("確定の後は次を受け付ける");
                assert_eq!(poll(next), None, "遅れた結果を新しい要求へ結びつけない");
            }

            /// 処理中の失敗の文言は成功・非対応に見えない（Web・Android の画面で使う）。
            #[test]
            fn busy_message_is_a_failure_text() {
                assert!(!BUSY_MESSAGE.is_empty() && !BUSY_MESSAGE.contains("passkey"));
                assert!(bridge::lost().is_err());
            }

            /// Android・Web 以外の公開入口は成功へ倒さない。
            #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
            #[test]
            fn public_entry_is_unsupported_off_android() {
                assert_eq!(
                    begin_passkey_signin(PasskeyOp::SignIn),
                    Err(PasskeySigninError::Unsupported)
                );
                assert_eq!(poll_passkey_signin(1), None);
                assert!(!discard_passkey_signin(1));
            }
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "android", target_arch = "wasm32")))]
    mod sync_path {
        use super::*;
        use crate::contract::{Passkey, UnsupportedPasskey};
        use fandhe_core::screens::passkey_signin as screen;

        fn run(p: &dyn Passkey, press: fn(&mut PasskeySigninState)) -> PasskeySigninState {
            let mut s = PasskeySigninState::default();
            press(&mut s);
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive_sync(&s, &sender, p);
            while let Ok(apply) = rx.try_recv() {
                apply(&mut s);
            }
            s
        }

        struct Fail;
        impl Passkey for Fail {
            fn run(&self, _op: PasskeyOp) -> Result<PasskeyOutcome, PasskeySigninError> {
                Err(PasskeySigninError::Internal)
            }
        }

        #[test]
        fn unsupported_host_never_succeeds() {
            for press in [screen::register, screen::sign_in] {
                let s = run(&UnsupportedPasskey, press);
                assert_eq!(s.status, screen::UNSUPPORTED_STATUS);
                assert!(s.error.is_empty() && s.detail.is_empty() && s.registered.is_none());
            }
        }

        #[test]
        fn failure_goes_to_error() {
            let s = run(&Fail, screen::sign_in);
            assert!(s.status.is_empty() && s.error.starts_with(screen::FAILED_PREFIX));
        }

        #[test]
        fn no_request_never_calls_os() {
            let s = PasskeySigninState::default();
            let (tx, rx) = std::sync::mpsc::channel();
            let sender = CompletionSender::new(tx, std::sync::Arc::new(NoopWaker));
            drive_sync(&s, &sender, &Fail);
            assert!(rx.try_recv().is_err());
        }
    }
}

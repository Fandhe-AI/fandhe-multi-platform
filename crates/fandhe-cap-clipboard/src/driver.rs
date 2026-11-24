//! Phase 11（親 #858）型サンプル「クリップボード」（Issue #859）の effect ドライバ。
//! `fandhe_core::screens::clipboard_text`（端末依存ゼロ）の `pending` 要求を観測し、
//! `crate::contract::Clipboard` で OS のクリップボードを読み書きして
//! `CompletionSender` 経由で結果を返す（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`fandhe_runtime::EffectFn` 参照）。
//!
//! Web（wasm32、#1509）は Promise を待つため本経路を通らず、[`begin_clipboard`] / [`poll_clipboard`] /
//! [`discard_clipboard`] と、DOM 出力の画面用の同名の wasm32 版 `clipboard_text_effect`（`fandhe_platform_web::Applier`
//! を受け取る）が `bridge` の同じ要求の追跡を使う（`contract` の「Web（wasm32）」）。
//!
//! # スレッドを起こさない理由（`http_fetch`/`camera_capture` との差）
//!
//! HTTP 取得・カメラ撮影は数秒〜数十秒かかるため別スレッド + mailbox で待つが、
//! クリップボードは 3 OS とも同期 API で即座に返る。そのため本ドライバは呼ばれた
//! スレッド（egui の update ループ）でそのまま OS を呼び、同じ呼び出しの中で完了を
//! 送る。iOS の `UIPasteboard` は main スレッド前提の API であり、update ループが
//! main スレッドで回る iOS ではこの方式がそのまま要件を満たす（別スレッドへ
//! 逃がすと逆に契約違反になる）。
//!
//! ponytail: 同期呼び出し。OS 側で数百 ms 以上ブロックする事例（iOS の許可アラート
//! 表示中など）が実機で観測されたら `camera_capture` の mailbox 方式へ上げる。

use std::sync::OnceLock;

use crate::contract::{Clipboard, ClipboardOp};
use crate::error::ClipboardError;
use fandhe_core::screens::clipboard_text::{
    ClipboardRequest, ClipboardTextState, finish_copy, finish_paste, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// Web の要求の追跡（公開入口と DOM 出力の画面 effect が共有する 1 本の `RequestSlot`）。
/// 画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::ClipboardOp;
    use crate::error::ClipboardError;

    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 確定した結果。読みは空・非テキストを `None`、書きは常に `None`。
    pub(crate) type Outcome = Result<Option<String>, ClipboardError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面 effect が追う自分の分の要求。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// どちらかが進行中・公開側の結果が未取得の間の開始。
    pub(crate) const BUSY: ClipboardError = ClipboardError::Internal("clipboard busy");

    /// 画面側の開始。進行中の要求と公開側の未取得の結果は置き換えない（Promise は取り消せないため）。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。busy なら `Err(BUSY)`。`start` が呼ぶ前に失敗したら slot と印を空けて返す（結果は届かない）。
    /// ホストのテストが `start` を差し替えるため、ブラウザ呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        op: ClipboardOp,
        start: impl FnOnce(u64, ClipboardOp) -> Result<(), ClipboardError>,
    ) -> Result<u64, ClipboardError> {
        let request_id = PUBLIC.begin(&SLOT, &SCREEN_OWNER).ok_or(BUSY)?;
        if let Err(e) = start(request_id, op) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// slot から要求が消えたときに公開側へ返す値（Web には再生成の reset が無く、通常は起きない）。
    pub(crate) fn lost() -> Outcome {
        Err(ClipboardError::Internal("clipboard lost"))
    }
}

/// 公開入口（Web）: クリップボードの読み書きを始め、結果を受け取る要求 id を返す。ボタン押下などの利用者操作の
/// 同期区間から呼ぶ（`readText()` / `writeText()` を戻る前に呼ぶ）。結果は [`poll_clipboard`] で 1 度だけ取り出す。
/// 進行中（画面経由を含む）・自分の結果が未取得の間は `Err(Internal("clipboard busy"))`、`navigator.clipboard` が無いと
/// `Err(Unsupported)`。wasm32 以外は `Unsupported`（同期の [`platform_clipboard`] を使う）。
pub fn begin_clipboard(op: ClipboardOp) -> Result<u64, ClipboardError> {
    register_teardown();
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(op, crate::web::begin_op)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = op;
        Err(ClipboardError::Unsupported)
    }
}

/// [`begin_clipboard`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着・旧 id・取り出し済み・捨てた id・0・
/// wasm32 以外は `None`。
pub fn poll_clipboard(request_id: u64) -> Option<Result<Option<String>, ClipboardError>> {
    register_teardown();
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

/// [`begin_clipboard`] の自分の要求を捨てる。公開入口の現在の要求のときだけ `true`。Promise は取り消せないため、
/// 確定するまで次の開始は busy のまま（後から届いた結果は id で照合して捨てる）。wasm32 以外は `false`。
pub fn discard_clipboard(request_id: u64) -> bool {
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

/// プロセス内で共有するクリップボード実装（接続失敗はエラーとして保持する）。
///
/// デスクトップの `ArboardClipboard` はハンドルを作り直すと X11 で書き込んだ内容が
/// 失われる（`crate::contract::ArboardClipboard` の doc 参照）ため、
/// `OnceLock` で 1 個だけ保持して使い回す。接続に失敗した場合もその結果を保持し、
/// 呼び出しのたびに再接続を試みない（失敗はディスプレイサーバ不在など持続的な要因）。
static CLIPBOARD: OnceLock<Result<Box<dyn Clipboard>, String>> = OnceLock::new();

/// Android: Activity 再生成直後に登録表（`fandhe_runtime::teardown`）から呼ぶ。保留中の要求を破棄し、待機中のワーカーを失敗で戻す
/// （復元しない）。
#[cfg(target_os = "android")]
pub fn reset_pending_tracking() {
    crate::android::reset_pending_tracking();
}

/// OS クリップボードへ接続できないときに画面へ出す案内。
const UNAVAILABLE: &str = "この環境では OS のクリップボードを使えません";

/// 実行対象プラットフォームに応じたクリップボード実装を返す。
///
/// デスクトップ（macOS/Windows/Linux）は `ArboardClipboard`、iOS は
/// [`crate::ios::IosClipboard`]、Android は
/// `crate::android::AndroidClipboard`。画面の状態型に依存しないため、フレームワークの外のアプリも使える。
///
/// **接続失敗を `DummyClipboard` で埋めない**（codex-review 指摘 P1、PR #860）。
/// プロセス内ダミーへ退避すると、OS のクリップボードには何も書けていないのに画面へ
/// 「コピーしました」と表示され、他アプリへの貼り付けでは以前の内容が使われる
/// （ユーザーへ嘘の成功を返す最悪の挙動）。失敗は失敗として呼び出し元へ返し、
/// 画面の `status` にも出す（coding-rust.md「回復可能なエラーは Result で返す」）。
/// `DummyClipboard` はテストと、端末機能を持たない明示的なデモ用途に限る。
pub fn platform_clipboard() -> Result<&'static dyn Clipboard, &'static str> {
    register_teardown();
    let cached = CLIPBOARD.get_or_init(|| {
        #[cfg(target_os = "ios")]
        {
            Ok(Box::new(crate::ios::IosClipboard) as Box<dyn Clipboard>)
        }
        #[cfg(target_os = "android")]
        {
            Ok(Box::new(crate::android::AndroidClipboard) as Box<dyn Clipboard>)
        }
        // `ArboardClipboard` はデスクトップ 3 OS でのみ存在する
        // （arboard が Android/iOS のバックエンドを持たない、
        // `crate::contract` の doc 参照）。
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            use crate::contract::ArboardClipboard;
            ArboardClipboard::new()
                .map(|c| Box::new(c) as Box<dyn Clipboard>)
                .map_err(|e| e.to_string())
        }
        // 上記いずれにも当たらないターゲット（想定外のプラットフォーム）。ダミーで成功を装わず未対応として扱う。
        #[cfg(not(any(
            target_os = "android",
            target_os = "ios",
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        )))]
        {
            Err(ClipboardError::Unsupported.to_string())
        }
    });
    match cached {
        Ok(clipboard) => Ok(clipboard.as_ref()),
        // 接続時のエラー文言は内部要因（ディスプレイサーバ名等）を含み得るため画面へは
        // 転送せず、固定の案内へ畳む（security.md A09）。
        Err(_) => Err(UNAVAILABLE),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// `ClipboardError` を画面へ渡す文言へ変換する。内部構造は `fandhe-core` 側へ漏らさず `Display` の文言のみを
/// 転送する（security.md A09）。
fn to_message(e: ClipboardError) -> String {
    e.to_string()
}

#[cfg(not(target_arch = "wasm32"))]
/// `clipboard` の要求 1 件を処理して完了を送る（テストから任意の実装を差し込めるよう
/// `clipboard_text_effect` 本体から切り出す）。
fn drive(
    state: &ClipboardTextState,
    sender: &CompletionSender<ClipboardTextState>,
    clipboard: &dyn Clipboard,
) {
    let Some(request) = take_request(state) else {
        return;
    };

    // 受信側（ProxyApp）がドロップ済み（アプリ終了中）の送信失敗は無視してよい
    // （coding-rust.md: panic を API 契約にしない、`fandhe-cap-tilt-motion` の `driver.rs` と同じ判断）。
    match request {
        ClipboardRequest::Copy(text) => {
            let result = clipboard.set_text(&text).map_err(to_message);
            let _ = sender.send(Box::new(move |s: &mut ClipboardTextState| {
                finish_copy(s, result);
            }));
        }
        ClipboardRequest::Paste => {
            let result = clipboard.get_text().map_err(to_message);
            let _ = sender.send(Box::new(move |s: &mut ClipboardTextState| {
                finish_paste(s, result);
            }));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// OS クリップボードへ接続できないときに、要求を失敗として畳む
/// （要求が残ったままだと画面のボタンが戻らず操作不能になる）。
fn fail_request(
    state: &ClipboardTextState,
    sender: &CompletionSender<ClipboardTextState>,
    message: &'static str,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let message = message.to_string();
    let _ = match request {
        ClipboardRequest::Copy(_) => sender.send(Box::new(move |s: &mut ClipboardTextState| {
            finish_copy(s, Err(message));
        })),
        ClipboardRequest::Paste => sender.send(Box::new(move |s: &mut ClipboardTextState| {
            finish_paste(s, Err(message));
        })),
    };
}

/// `registry.rs` の `effect` 区画から `clipboard_text` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_text_effect(
    state: &ClipboardTextState,
    sender: &CompletionSender<ClipboardTextState>,
) {
    register_teardown();
    match platform_clipboard() {
        Ok(clipboard) => drive(state, sender, clipboard),
        Err(message) => fail_request(state, sender, message),
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// DOM 出力の画面で、ブラウザの Promise を待っているマウント（同じ要求を二重に発送しない）。マウント破棄で消す。
    static IN_FLIGHT: std::cell::RefCell<std::collections::HashSet<u64>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Web の失敗を画面の文言へ写す。例外の文言は持たない（内容が載り得るため）。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_message(e: ClipboardError) -> String {
    match e {
        ClipboardError::Unsupported => {
            "このブラウザ・接続ではクリップボードを使えません（https か localhost が必要）"
                .to_string()
        }
        e if e == bridge::BUSY => "クリップボードは別の操作の処理中です".to_string(),
        _ => "ブラウザがクリップボード操作を拒否しました".to_string(),
    }
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ読み書きを始める。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない）、確定したら slot と印を空けてから画面へ書き戻す。
/// 破棄済みマウントへの書き戻しは `Applier::apply` が捨てる。
#[cfg(target_arch = "wasm32")]
pub fn clipboard_text_effect(
    state: &ClipboardTextState,
    applier: &fandhe_platform_web::Applier<ClipboardTextState>,
) {
    register_teardown();
    fandhe_platform_web::on_mount_release("clipboard", |mount_id| {
        IN_FLIGHT.with(|f| f.borrow_mut().remove(&mount_id));
    });
    let Some(request) = take_request(state) else {
        return;
    };
    let mount_id = applier.mount_id();
    if !IN_FLIGHT.with(|f| f.borrow_mut().insert(mount_id)) {
        return;
    }
    let (op, is_copy) = match request {
        ClipboardRequest::Copy(text) => (ClipboardOp::Write(text), true),
        ClipboardRequest::Paste => (ClipboardOp::Read, false),
    };
    let finish = move |applier: &fandhe_platform_web::Applier<ClipboardTextState>,
                       result: bridge::Outcome| {
        IN_FLIGHT.with(|f| f.borrow_mut().remove(&mount_id));
        let result = result.map_err(web_message);
        if is_copy {
            applier.apply(move |s| finish_copy(s, result.map(|_| ())));
        } else {
            applier.apply(move |s| finish_paste(s, result));
        }
    };
    let Some(request_id) = bridge::begin_screen() else {
        return finish(applier, Err(bridge::BUSY));
    };
    let release = move || {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    };
    let done = applier.clone();
    let started = crate::web::start(op, move |result| {
        release();
        finish(&done, result);
    });
    if let Err(e) = started {
        release();
        finish(applier, Err(e));
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("clipboard")
            .on_android_recreate(crate::reset_pending_tracking),
    );
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::DummyClipboard;
    use fandhe_core::screens::clipboard_text::{copy, paste, set_input};
    use std::sync::Arc;
    use std::time::Duration;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<ClipboardTextState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<ClipboardTextState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 常に失敗する `Clipboard`（エラー文言の転送経路を検証する）。
    struct FailingClipboard;

    impl Clipboard for FailingClipboard {
        fn get_text(&self) -> Result<Option<String>, ClipboardError> {
            Err(ClipboardError::Unsupported)
        }
        fn set_text(&self, _text: &str) -> Result<(), ClipboardError> {
            Err(ClipboardError::Unsupported)
        }
    }

    #[test]
    fn drive_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        let state = ClipboardTextState::default();

        drive(&state, &sender, &DummyClipboard::new());

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_round_trips_through_os_clipboard() {
        // 「自アプリで書いて自アプリで読む」往復（Issue #859 の型サンプルの本体）を
        // `Clipboard` 実装込みで固定する。
        let clipboard = DummyClipboard::new();
        let (sender, rx) = sender_with_channel();
        let mut state = ClipboardTextState::default();
        set_input(&mut state, "往復".to_string());

        copy(&mut state);
        drive(&state, &sender, &clipboard);
        rx.recv().expect("コピー完了が送られる")(&mut state);
        assert_eq!(state.status, "コピーしました");

        paste(&mut state);
        drive(&state, &sender, &clipboard);
        rx.recv().expect("貼り付け完了が送られる")(&mut state);

        assert_eq!(state.pasted, Some("往復".to_string()));
    }

    #[test]
    fn drive_reports_copy_failure() {
        let (sender, rx) = sender_with_channel();
        let mut state = ClipboardTextState::default();
        set_input(&mut state, "失敗する".to_string());
        copy(&mut state);

        drive(&state, &sender, &FailingClipboard);
        rx.recv().expect("失敗でも完了は送られる")(&mut state);

        assert!(state.status.contains("失敗しました"), "{}", state.status);
        assert_eq!(state.pending, None, "失敗時も要求は下りる");
    }

    #[test]
    fn drive_reports_paste_failure() {
        let (sender, rx) = sender_with_channel();
        let mut state = ClipboardTextState::default();
        paste(&mut state);

        drive(&state, &sender, &FailingClipboard);
        rx.recv().expect("失敗でも完了は送られる")(&mut state);

        assert!(state.status.contains("失敗しました"), "{}", state.status);
        assert_eq!(state.pending, None);
    }

    #[test]
    fn drive_reports_empty_clipboard() {
        let (sender, rx) = sender_with_channel();
        let mut state = ClipboardTextState::default();
        paste(&mut state);

        drive(&state, &sender, &DummyClipboard::new());
        rx.recv().expect("空でも完了は送られる")(&mut state);

        assert_eq!(
            state.status,
            fandhe_core::screens::clipboard_text::EMPTY_CLIPBOARD_STATUS
        );
    }

    #[test]
    fn shared_clipboard_reports_failure_instead_of_faking_success() {
        // 接続できた場合は書き込めること、できない場合（ヘッドレス等）は
        // ダミーで成功を装わずエラーを返すことを確認する（codex-review P1、PR #860）。
        match platform_clipboard() {
            Ok(clipboard) => assert!(clipboard.set_text("fandhe clipboard self check").is_ok()),
            Err(message) => assert_eq!(message, UNAVAILABLE),
        }
    }

    #[test]
    fn fail_request_completes_copy_with_error() {
        // 接続不可のとき、要求を残したままにせず失敗として畳む（ボタンが戻る）。
        let (sender, rx) = sender_with_channel();
        let mut state = ClipboardTextState::default();
        set_input(&mut state, "書けない".to_string());
        copy(&mut state);

        fail_request(&state, &sender, UNAVAILABLE);
        rx.recv().expect("完了が送られる")(&mut state);

        assert_eq!(state.pending, None);
        assert!(state.status.contains(UNAVAILABLE), "{}", state.status);
        // 「コピーしました」という嘘の成功を出していないこと。
        assert!(!state.status.contains("コピーしました"), "{}", state.status);
    }

    #[test]
    fn fail_request_completes_paste_with_error() {
        let (sender, rx) = sender_with_channel();
        let mut state = ClipboardTextState::default();
        paste(&mut state);

        fail_request(&state, &sender, UNAVAILABLE);
        rx.recv().expect("完了が送られる")(&mut state);

        assert_eq!(state.pending, None);
        assert!(state.status.contains(UNAVAILABLE), "{}", state.status);
    }

    #[test]
    fn fail_request_is_noop_without_pending_request() {
        let (sender, rx) = sender_with_channel();
        let state = ClipboardTextState::default();
        fail_request(&state, &sender, UNAVAILABLE);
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

    fn accepted(_id: u64, _op: ClipboardOp) -> Result<(), ClipboardError> {
        Ok(())
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    #[test]
    fn public_result_is_taken_once_and_stale_id_is_dropped() {
        let _g = fresh();
        let id = bridge::begin_public(ClipboardOp::Read, accepted).unwrap();
        assert_eq!(poll(id), None, "未着");
        assert!(
            !bridge::SLOT.deliver(id + 1, Ok(None)),
            "旧・他の id は捨てる"
        );
        assert!(bridge::SLOT.deliver(id, Ok(Some("x".into()))));
        assert_eq!(poll(id), Some(Ok(Some("x".into()))));
        assert_eq!(poll(id), None, "取り出しは 1 度だけ");
    }

    #[test]
    fn busy_while_pending_or_unfetched_including_screen() {
        let _g = fresh();
        let id = bridge::begin_public(ClipboardOp::Write("a".into()), accepted).unwrap();
        assert_eq!(
            bridge::begin_public(ClipboardOp::Read, accepted),
            Err(bridge::BUSY)
        );
        assert_eq!(bridge::begin_screen(), None, "公開側の進行中は画面も断る");
        bridge::SLOT.deliver(id, Ok(None));
        assert_eq!(bridge::begin_screen(), None, "公開側の未取得の結果も守る");
        assert_eq!(poll(id), Some(Ok(None)));

        let screen = bridge::begin_screen().expect("空けば画面が始められる");
        assert_eq!(
            bridge::begin_public(ClipboardOp::Read, accepted),
            Err(bridge::BUSY),
            "画面の進行中は公開側を断る"
        );
        bridge::SLOT.clear(screen);
        bridge::SCREEN_OWNER.release(screen);
        assert!(bridge::begin_public(ClipboardOp::Read, accepted).is_ok());
    }

    #[test]
    fn discard_keeps_busy_until_settled_and_drops_late_result() {
        let _g = fresh();
        let id = bridge::begin_public(ClipboardOp::Read, accepted).unwrap();
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert_eq!(poll(id), None, "捨てた id は None");
        assert_eq!(
            bridge::begin_public(ClipboardOp::Read, accepted),
            Err(bridge::BUSY),
            "Promise の確定までは断る"
        );
        bridge::SLOT.deliver(id, Ok(Some("late".into())));
        let next = bridge::begin_public(ClipboardOp::Read, accepted).unwrap();
        assert_ne!(next, id);
        assert_eq!(poll(next), None, "遅れた結果を新しい要求へ結びつけない");
    }

    #[test]
    fn start_failure_frees_slot() {
        let _g = fresh();
        let r = bridge::begin_public(ClipboardOp::Read, |_, _| Err(ClipboardError::Unsupported));
        assert_eq!(r, Err(ClipboardError::Unsupported));
        assert!(bridge::begin_public(ClipboardOp::Read, accepted).is_ok());
    }

    #[test]
    fn web_messages_do_not_claim_success() {
        assert!(web_message(ClipboardError::Unsupported).contains("https"));
        assert!(web_message(bridge::BUSY).contains("処理中"));
        assert!(web_message(ClipboardError::Internal("clipboard read")).contains("拒否"));
    }

    #[test]
    fn public_entries_are_unsupported_off_web() {
        assert_eq!(
            begin_clipboard(ClipboardOp::Read),
            Err(ClipboardError::Unsupported)
        );
        assert_eq!(poll_clipboard(1), None);
        assert!(!discard_clipboard(1));
    }
}

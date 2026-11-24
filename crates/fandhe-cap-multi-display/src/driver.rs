//! Phase 11 の拡充ループ（親 #1134、Issue #1341）「複数ディスプレイ」の effect ドライバ。
//! `crate::contract::MultiDisplay` を一定間隔で読み、結果を
//! `fandhe_core::screens::multi_display_show`（端末依存ゼロ）へ注入する
//! （`registry.rs` の `effect` 区画から毎フレーム同期に呼ばれる）。
//!
//! **間隔つき pull**（`fandhe-cap-network-status` の `driver.rs` と同型）: 最終読取時刻から `READ_INTERVAL` 未満なら OS を
//! 読まず残り時間で再描画を予約する。読んだら次回の再描画を必ず予約し（契約表 4）、
//! 状態が変わらなければ送信を省略する。OS の結果は必ず `validate` を通す（空の一覧・サイズ 0 を
//! 成功にしない）。
//!
//! dispatch（[`platform_multi_display`]）は全対象 OS の最終形。Android は
//! 本 crate の `android.rs`（`DisplayManager` を JNI で読む実装）、Web は begin / poll（下の「Web（wasm32）」）、
//! iOS は本 crate の `ios.rs`（scene の `UIScreen`、Issue #27）、Linux 等は
//! `UnsupportedMultiDisplay` 固定でダミーの成功へ倒さない。
//!
//! # Web（wasm32）
//!
//! 公開入口の [`begin_multi_display`] / [`poll_multi_display`] / [`discard_multi_display`] と、
//! DOM 出力の画面用の同名の wasm32 版 `multi_display_show_effect`（`fandhe_platform_web::Applier` を受け取る）が本 crate の
//! `web.rs`（#1512 で `fandhe-web-dom` から移した）を使う。両者は記録を共有しない（公開入口は `bridge` の slot、画面はマウントの id を
//! key にした発送記録とタイマー。`contract` の「Web（wasm32）」）。ネイティブ版の effect は `Instant::now()`（wasm32 で panic する）を
//! 使うため wasm32 では外す。Web 専用の `MultiDisplayError::PermissionDenied` は画面では許可なしの表示へ写す。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android"
)))]
use crate::contract::UnsupportedMultiDisplay;
use crate::contract::{MultiDisplay, ScreenInfo};
#[cfg(not(target_arch = "wasm32"))]
use crate::contract::{READ_INTERVAL, validate};
use crate::error::MultiDisplayError;
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::multi_display_show::{MultiDisplayShowState, apply_read};
use fandhe_core::screens::multi_display_show::{ReadFailure, ScreenRow};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた実装を返す（状態を持たないため呼び出しごとに構築）。Web（wasm32）は
/// `Unsupported` で、[`begin_multi_display`] 系を使う（`getScreenDetails()` が Promise を返し、許可を求めることがあるため）。
pub fn platform_multi_display() -> Box<dyn MultiDisplay> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    {
        Box::new(UnsupportedMultiDisplay)
    }
}

fn to_row(s: ScreenInfo) -> ScreenRow {
    ScreenRow {
        width_px: s.width_px,
        height_px: s.height_px,
        scale: s.scale,
        is_primary: s.is_primary,
        name: s.name,
    }
}

/// 契約の結果を画面の入力へ写す（ネイティブ・Web の画面で共有）。失敗は固定文言へ畳み、OS 固有値を画面へ漏らさない
/// （security.md A09）。`PermissionDenied` は Web だけが返し、許可なしの表示にする（空の一覧にしない）。
fn to_result(r: Result<Vec<ScreenInfo>, MultiDisplayError>) -> Result<Vec<ScreenRow>, ReadFailure> {
    match r {
        Ok(v) => Ok(v.into_iter().map(to_row).collect()),
        Err(MultiDisplayError::Unsupported) => Err(ReadFailure::Unsupported),
        Err(MultiDisplayError::PermissionDenied) => Err(ReadFailure::PermissionDenied),
        Err(MultiDisplayError::Internal) => Err(ReadFailure::Failed(READ_FAILED.to_string())),
    }
}

/// 読み取りの失敗の固定文言（例外の `message`・OS のエラーは出さない）。
const READ_FAILED: &str = "画面一覧の取得";

/// 最終読取時刻（プロセス全体で 1 つ）。
#[cfg(not(target_arch = "wasm32"))]
static LAST_READ: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
/// 間隔判定・読取・送信省略を行う本体（テストから時刻と実装を差し込めるよう切り出す）。
fn drive(
    state: &MultiDisplayShowState,
    sender: &CompletionSender<MultiDisplayShowState>,
    imp: &dyn MultiDisplay,
    now: Instant,
    last: &mut Option<Instant>,
) {
    if let Some(prev) = *last {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < READ_INTERVAL {
            sender.request_repaint_after(READ_INTERVAL - elapsed);
            return;
        }
    }
    *last = Some(now);
    // 送信を省略する分岐でも次回の読み取りを予約する。
    sender.request_repaint_after(READ_INTERVAL);

    let result = to_result(validate(imp.read()));
    let mut next = state.clone();
    apply_read(&mut next, result.clone());
    if next == *state {
        return;
    }
    let _ = sender.send(Box::new(move |s: &mut MultiDisplayShowState| {
        apply_read(s, result);
    }));
}

#[cfg(not(target_arch = "wasm32"))]
/// `registry.rs` の `effect` 区画から `multi_display_show` 画面用に配線される effect ドライバ。
pub fn multi_display_show_effect(
    state: &MultiDisplayShowState,
    sender: &CompletionSender<MultiDisplayShowState>,
) {
    let mut last = LAST_READ
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    drive(
        state,
        sender,
        platform_multi_display().as_ref(),
        Instant::now(),
        &mut last,
    );
}

/// 公開入口の要求の記録（pull 型、`RequestSlot` の facade。Web だけに置く）。
///
/// 画面と共有しない公開入口だけの slot（`consumer-app-structure.md` §8.2 の例外）。ホストのテストでも slot の扱いを
/// 確かめるため、`test` でもコンパイルする。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::ScreenInfo;
    use crate::error::MultiDisplayError;
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 公開入口の結果。`poll_multi_display` がそのまま返す。
    pub(crate) type Outcome = Result<Vec<ScreenInfo>, MultiDisplayError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面は slot を使わないため、`PublicEntry::begin` へ渡す画面の印は常に空。
    static NO_SCREEN: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 開始。途中の要求と未取得の結果があれば `Err(Internal)`（busy）。登録できたら `start` でブラウザへ依頼し、
    /// 依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), MultiDisplayError>,
    ) -> Result<u64, MultiDisplayError> {
        let request_id = PUBLIC
            .begin(&SLOT, &NO_SCREEN)
            .ok_or(MultiDisplayError::Internal)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 要求が確定したときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済みなら置かずに slot を空ける
    /// （名前を含む一覧を結果の外に残さない）。
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }
}

/// 公開入口の依頼（wasm32）。`getScreenDetails()` を同期区間で呼んでから戻り、確定したら一覧を 1 回読んで slot へ置き、
/// 再描画を起こす。読み直しはしない（続けて読むなら begin を繰り返す）。
#[cfg(target_arch = "wasm32")]
fn start_public(request_id: u64) -> Result<(), MultiDisplayError> {
    let promise = crate::web::call_get_screen_details()?;
    wasm_bindgen_futures::spawn_local(async move {
        let settled = wasm_bindgen_futures::JsFuture::from(promise).await;
        let outcome = crate::web::settle(settled).and_then(|d| crate::web::read_screens(&d));
        bridge::settle_public(request_id, outcome);
        fandhe_runtime::request_repaint();
    });
    Ok(())
}

/// Web の公開入口。接続中の画面一覧を 1 回読む要求を出して要求 id を返す（`contract` の「Web（wasm32）」）。
/// `getScreenDetails()` は同期区間で呼んでから戻る（許可を求めるときは transient activation が要る）。secure context の外・
/// 関数が無い → `Err(Unsupported)`、同期例外・Promise でない戻り値 → `Err(Internal)`（どちらも結果は届かない）。
/// 公開入口の要求が途中・結果が未取得なら `Err(Internal)`（busy）。結果は [`poll_multi_display`] で 1 度だけ受け取る。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_multi_display`] を使う）。
pub fn begin_multi_display() -> Result<u64, MultiDisplayError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(start_public)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(MultiDisplayError::Unsupported)
    }
}

/// [`begin_multi_display`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// 一覧は [`crate::validate`] 済み。reject の `NotAllowedError` は `Err(PermissionDenied)`、`SecurityError` は
/// `Err(Unsupported)`、それ以外・解決値の形の不正は `Err(Internal)`。wasm32 以外は常に `None`。
pub fn poll_multi_display(request_id: u64) -> Option<Result<Vec<ScreenInfo>, MultiDisplayError>> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || {
            Err(MultiDisplayError::Internal)
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_multi_display`] の要求を捨てる。捨てたら `true`。記録を捨てるだけで、Promise（許可ダイアログを含む）は取り消せない。
/// 確定まで次の begin は busy で、確定した結果は id で照合して捨てる。wasm32 以外は常に `false`。
pub fn discard_multi_display(request_id: u64) -> bool {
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

/// DOM 出力の画面（`fandhe-web-dom` の `demo.rs`）用の effect ドライバ（Web 版、`contract` の「Web（wasm32）」）。
/// 挙動は移す前の `fandhe-web-dom` と同じ: ボタン押下の要求 1 件ごとに 1 回だけ `getScreenDetails()` を同期で呼び、
/// 確定後は `READ_INTERVAL` ごとに読み直す。マウント破棄で発送記録とタイマーを解放する（`on_mount_release`）。
#[cfg(target_arch = "wasm32")]
pub fn multi_display_show_effect(
    state: &fandhe_core::screens::multi_display_show::MultiDisplayShowState,
    applier: &fandhe_platform_web::Applier<
        fandhe_core::screens::multi_display_show::MultiDisplayShowState,
    >,
) {
    use crate::web;
    use fandhe_core::screens::multi_display_show::{apply_read, finish_request, take_request};

    fandhe_platform_web::on_mount_release("multi-display", web::forget);
    let Some(generation) = take_request(state) else {
        return;
    };
    let id = applier.mount_id();
    // DOM の effect はマイクロタスクへ遅らせて走るため、同じ世代を観測し直す。発送済みなら始めない。
    if !web::dispatch(id, generation) {
        return;
    }
    let promise = match web::call_get_screen_details() {
        Ok(p) => p,
        Err(e) => {
            let r = to_result(Err(e));
            applier.apply(move |s| finish_request(s, generation, r));
            return;
        }
    };
    let applier = applier.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let settled = web::settle(wasm_bindgen_futures::JsFuture::from(promise).await);
        if !web::is_current(id, generation) {
            return;
        }
        let details = match settled {
            Ok(d) => d,
            Err(e) => {
                let r = to_result(Err(e));
                applier.apply(move |s| finish_request(s, generation, r));
                return;
            }
        };
        let permission = fandhe_platform_web::query_permission("window-management").await;
        if !web::is_current(id, generation) {
            return;
        }
        let first = web::read_screens(&details);
        let r = to_result(first.clone());
        applier.apply(move |s| finish_request(s, generation, r));
        let on_read: web::OnRead = std::rc::Rc::new(move |read| {
            let r = to_result(read);
            // 新しい要求の許可待ち（Requesting）には割り込まない。
            applier.apply(move |s| {
                if take_request(s).is_none() {
                    apply_read(s, r)
                }
            });
        });
        web::watch(id, generation, details, permission, first, on_read);
    });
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
    use crate::contract::UnsupportedMultiDisplay as Unsupported;
    use fandhe_core::screens::multi_display_show::{DisplayView, list_text};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<MultiDisplayShowState>>;

    fn sender_with_channel() -> (CompletionSender<MultiDisplayShowState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    struct Fake {
        result: Result<Vec<ScreenInfo>, ()>,
        reads: AtomicUsize,
    }

    impl Fake {
        fn new(result: Result<Vec<ScreenInfo>, ()>) -> Self {
            Self {
                result,
                reads: AtomicUsize::new(0),
            }
        }
    }

    impl MultiDisplay for Fake {
        fn read(&self) -> Result<Vec<ScreenInfo>, MultiDisplayError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.result.clone().map_err(|_| MultiDisplayError::Internal)
        }
    }

    fn scr(w: u32, primary: bool) -> ScreenInfo {
        ScreenInfo {
            width_px: w,
            height_px: 100,
            scale: Some(2.0),
            is_primary: primary,
            name: None,
        }
    }

    fn apply_all(rx: &Rx, s: &mut MultiDisplayShowState) {
        while let Ok(c) = rx.try_recv() {
            c(s);
        }
    }

    #[test]
    fn skips_os_read_within_interval() {
        let (tx, _rx) = sender_with_channel();
        let fake = Fake::new(Ok(vec![scr(10, true)]));
        let state = MultiDisplayShowState::default();
        let t0 = Instant::now();
        let mut last = None;
        drive(&state, &tx, &fake, t0, &mut last);
        drive(
            &state,
            &tx,
            &fake,
            t0 + Duration::from_millis(500),
            &mut last,
        );
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        drive(&state, &tx, &fake, t0 + READ_INTERVAL, &mut last);
        assert_eq!(fake.reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn same_value_is_not_sent_and_change_is() {
        let (tx, rx) = sender_with_channel();
        let mut state = MultiDisplayShowState::default();
        let t0 = Instant::now();
        let mut last = None;
        drive(
            &state,
            &tx,
            &Fake::new(Ok(vec![scr(10, true)])),
            t0,
            &mut last,
        );
        apply_all(&rx, &mut state);
        assert!(matches!(state.view, DisplayView::Listed(_)));
        // 同値: 送信されない。
        drive(
            &state,
            &tx,
            &Fake::new(Ok(vec![scr(10, true)])),
            t0 + READ_INTERVAL,
            &mut last,
        );
        assert!(rx.try_recv().is_err());
        // 変化: 送信される。
        drive(
            &state,
            &tx,
            &Fake::new(Ok(vec![scr(10, true), scr(20, false)])),
            t0 + READ_INTERVAL * 2,
            &mut last,
        );
        apply_all(&rx, &mut state);
        assert_eq!(list_text(&state).lines().count(), 2);
    }

    #[test]
    fn list_is_not_kept_after_failure() {
        let (tx, rx) = sender_with_channel();
        let mut state = MultiDisplayShowState::default();
        let t0 = Instant::now();
        let mut last = None;
        drive(
            &state,
            &tx,
            &Fake::new(Ok(vec![scr(10, true)])),
            t0,
            &mut last,
        );
        apply_all(&rx, &mut state);
        drive(
            &state,
            &tx,
            &Fake::new(Err(())),
            t0 + READ_INTERVAL,
            &mut last,
        );
        apply_all(&rx, &mut state);
        assert!(matches!(state.view, DisplayView::Failed(_)));
        assert_eq!(list_text(&state), "");
    }

    #[test]
    fn unsupported_impl_reports_unsupported() {
        let (tx, rx) = sender_with_channel();
        let mut state = MultiDisplayShowState::default();
        drive(&state, &tx, &Unsupported, Instant::now(), &mut None);
        apply_all(&rx, &mut state);
        assert_eq!(state.view, DisplayView::Unsupported);
    }

    #[test]
    fn empty_list_and_zero_size_become_failed() {
        for v in [vec![], vec![scr(0, true)]] {
            let (tx, rx) = sender_with_channel();
            let mut state = MultiDisplayShowState::default();
            drive(&state, &tx, &Fake::new(Ok(v)), Instant::now(), &mut None);
            apply_all(&rx, &mut state);
            assert!(matches!(state.view, DisplayView::Failed(_)));
        }
    }

    #[test]
    fn two_primaries_show_none_as_primary() {
        let (tx, rx) = sender_with_channel();
        let mut state = MultiDisplayShowState::default();
        let fake = Fake::new(Ok(vec![scr(10, true), scr(20, true)]));
        drive(&state, &tx, &fake, Instant::now(), &mut None);
        apply_all(&rx, &mut state);
        assert!(!list_text(&state).contains("主画面"));
    }

    #[test]
    fn to_result_maps_errors() {
        assert_eq!(
            to_result(Err(MultiDisplayError::Unsupported)),
            Err(ReadFailure::Unsupported)
        );
        assert_eq!(
            to_result(Err(MultiDisplayError::PermissionDenied)),
            Err(ReadFailure::PermissionDenied)
        );
        assert_eq!(
            to_result(Err(MultiDisplayError::Internal)),
            Err(ReadFailure::Failed(READ_FAILED.to_string()))
        );
    }

    /// 公開入口の slot: 途中は busy、依頼の失敗は記録を残さない、discard 後の確定は捨てる。
    #[test]
    fn public_slot_round_trip() {
        bridge::SLOT.reset();
        let failed = bridge::begin_public(|_| Err(MultiDisplayError::Unsupported));
        assert!(matches!(failed, Err(MultiDisplayError::Unsupported)));

        let id = bridge::begin_public(|_| Ok(())).expect("空なら始まる");
        assert!(matches!(
            bridge::begin_public(|_| Ok(())),
            Err(MultiDisplayError::Internal)
        ));
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(vec![])), None);
        bridge::settle_public(id, Err(MultiDisplayError::PermissionDenied));
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, || Err(MultiDisplayError::Internal)),
            Some(Err(MultiDisplayError::PermissionDenied))
        );
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(vec![])), None);

        let id = bridge::begin_public(|_| Ok(())).expect("取得済みなら始まる");
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert!(
            matches!(
                bridge::begin_public(|_| Ok(())),
                Err(MultiDisplayError::Internal)
            ),
            "確定まで busy"
        );
        bridge::settle_public(id, Ok(vec![scr(10, true)]));
        let next = bridge::begin_public(|_| Ok(())).expect("確定後は始まる");
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, || Ok(vec![])), None);
        bridge::settle_public(next, Ok(vec![scr(10, true)]));
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, next, || Ok(vec![])),
            Some(Ok(vec![scr(10, true)]))
        );
    }

    #[test]
    fn public_entry_is_unsupported_off_the_web() {
        assert!(matches!(
            begin_multi_display(),
            Err(MultiDisplayError::Unsupported)
        ));
        assert_eq!(poll_multi_display(1), None);
        assert!(!discard_multi_display(1));
    }
}

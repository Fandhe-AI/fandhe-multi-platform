//! Phase 11 の拡充ループ（親 #112、Issue #505）型サンプル「USB 機器」の effect ドライバ。
//! `fandhe_core::screens::usb_device_show`（端末依存ゼロ）の要求を `take_request` で観測し、
//! `crate::contract::UsbDevices` を呼んで、結果を `CompletionSender` 経由で注入する
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる
//! 契約、`app::EffectFn` 参照）。契約の SSOT は `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_usb_device`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を持つ
//! モジュールだけを埋める（macOS: `macos_usb_device`、Windows: `windows_usb_device`（#506）、
//! Android: `android_usb_device`（#507））。それ以外（iOS を含む）は `UnsupportedUsbDevices` 固定で、
//! ダミーの成功実装へは倒さない。
//!
//! # 同期のみ・期限なし
//!
//! 全 OS とも UI スレッドから同期で 1 回呼ぶ（`drive_sync`）。IOKit も SetupAPI も COM を使わず、
//! ワーカーを置かない。OS 呼び出しが戻らない場合の期限は持たない（既知の天井、
//! `crate::contract` 参照）。Web 由来の読み方（WebUSB / WebHID）がネイティブへ来た場合は
//! OS を呼ばず `Unsupported` で完了する（嘘の成功にしない）。
//!
//! # Web（wasm32）
//!
//! [`begin_usb_device`] / [`poll_usb_device`] / [`discard_usb_device`] と、DOM 出力の画面用の同名の wasm32 版
//! `usb_device_show_effect`（`fandhe_platform_web::Applier` を受け取る）が同じ `bridge`（wasm32 にだけ置く `RequestSlot`。
//! ホストのテストでも slot の扱いを確かめるため `test` でもコンパイルする）を使う（`contract` の「Web（wasm32）」）。
//! WebUSB / WebHID の呼び出しは本 crate の `web.rs`（#1511 で `fandhe-web-dom` から移した）。

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
use crate::contract::UnsupportedUsbDevices;
#[cfg(target_arch = "wasm32")]
use crate::contract::UsbPickApi;
use crate::contract::{UsbDeviceEntry, UsbDevices};
use crate::error::UsbDeviceError;
#[cfg(target_arch = "wasm32")]
use fandhe_core::screens::usb_device_show::mark_reading;
use fandhe_core::screens::usb_device_show::{
    ReadFailure, ReadSource, UsbDeviceRow, UsbDeviceShowState, finish_read, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 現在のプラットフォームに応じた `UsbDevices` 実装を返す（状態を持たないため呼び出しごとに構築）。
pub fn platform_usb_device() -> Box<dyn UsbDevices> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::implementation()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::implementation()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::implementation()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    {
        Box::new(UnsupportedUsbDevices)
    }
}

fn to_rows(entries: Vec<UsbDeviceEntry>) -> Vec<UsbDeviceRow> {
    entries
        .into_iter()
        .map(|e| UsbDeviceRow {
            vendor_id: e.vendor_id,
            product_id: e.product_id,
            name: e.name,
        })
        .collect()
}

/// エラーを画面用の失敗へ写す。画面へは固定文言のみ（OS の生コード・例外の `message` は出さない、security.md A09）。
/// `Cancelled` は Web（選択ダイアログを閉じた）だけが返し、ネイティブ経路では作らない。
fn to_failure(e: UsbDeviceError) -> ReadFailure {
    match e {
        UsbDeviceError::Unsupported => ReadFailure::Unsupported,
        UsbDeviceError::Cancelled => ReadFailure::Cancelled,
        UsbDeviceError::Internal => ReadFailure::Failed(FAILED_TEXT.to_string()),
    }
}

/// 失敗時の固定文言（ネイティブ・Web で共通。移す前の `fandhe-web-dom` と同じ）。
const FAILED_TEXT: &str = "USB 機器の読み取り";
/// 公開入口・別の画面の要求が処理中のときの Web の画面の案内。
#[cfg(any(target_arch = "wasm32", test))]
const WEB_BUSY_TEXT: &str = "他の USB 機器の選択が処理中です。完了後にもう一度お試しください";

/// Web（`web.rs`）の確定・開始の失敗を画面の結果へ写す（画面の型を参照するのは `driver` だけ、
/// `consumer-app-structure.md` §8.1）。ネイティブと同じ [`to_failure`] を通す。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn web_screen_outcome(
    result: Result<Vec<UsbDeviceEntry>, UsbDeviceError>,
) -> Result<Vec<UsbDeviceRow>, ReadFailure> {
    result.map(to_rows).map_err(to_failure)
}

/// ブラウザの Promise との橋渡し（pull 型、`RequestSlot` の facade。Web だけに置く）。
///
/// 画面 effect（`SCREEN`）と公開入口（[`begin_usb_device`]、`PUBLIC`）が持ち主の印で分けて共有する
/// （`consumer-app-structure.md` §8.2）。画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
/// ホストのテストでも slot の扱いを確かめるため、`test` でもコンパイルする。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::UsbDeviceEntry;
    use crate::error::UsbDeviceError;
    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// ブラウザの結果。公開入口 `poll_usb_device` がそのまま返す（画面 effect は slot の結果を使わず、
    /// 確定をクロージャで受けて `web_screen_outcome` で写す）。
    pub(crate) type Outcome = Result<Vec<UsbDeviceEntry>, UsbDeviceError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// DOM 出力の画面の effect が登録した要求の印。
    pub(crate) static SCREEN: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求と公開側の未取得の結果は置き換えない（`None` は busy）。選択ダイアログはページから
    /// 閉じられず、置き換えても先行のダイアログは残るため。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。進行中の要求と自分の未取得の結果があれば `Err(Internal)`（busy）。登録できたら `start` でブラウザへ
    /// 依頼し、依頼自体の失敗は slot と印を空けて返す（結果は届かない）。ホストのテストが差し替えるため、呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), UsbDeviceError>,
    ) -> Result<u64, UsbDeviceError> {
        let request_id = PUBLIC
            .begin(&SLOT, &SCREEN)
            .ok_or(UsbDeviceError::Internal)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// 公開入口の要求が確定したときに呼ぶ。まだ公開側が追っている要求なら結果を置き、discard 済み（印が外れた）なら
    /// 結果を置かずに slot を空ける（製品名を保持しない。`contract` の「Web（wasm32）」）。照合と置き場の操作は単一スレッドの
    /// wasm32 で poll・discard と交互に走らない。
    pub(crate) fn settle_public(request_id: u64, outcome: Outcome) {
        if PUBLIC.owner().current() == request_id {
            SLOT.deliver(request_id, outcome);
        } else {
            SLOT.clear(request_id);
        }
    }
}

/// 要求 1 件を UI スレッドで同期処理して完了を送る（テストから任意の実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive_sync(
    state: &UsbDeviceShowState,
    sender: &CompletionSender<UsbDeviceShowState>,
    devices: &dyn UsbDevices,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let result = match request.source {
        ReadSource::System => devices.list().map(to_rows).map_err(to_failure),
        // Web 専用の読み方。OS は呼ばない。
        ReadSource::WebUsb | ReadSource::WebHid => Err(ReadFailure::Unsupported),
    };
    let generation = request.generation;
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut UsbDeviceShowState| {
        finish_read(s, generation, result);
    }));
}

/// `registry.rs` の `effect` 区画から `usb_device_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn usb_device_show_effect(
    state: &UsbDeviceShowState,
    sender: &CompletionSender<UsbDeviceShowState>,
) {
    drive_sync(state, sender, platform_usb_device().as_ref());
}

/// Web の公開入口。`api` の選択ダイアログを出し、要求 id を返す（`contract` の「Web（wasm32）」）。押下から続く同期区間で
/// `navigator.usb|hid.requestDevice({ filters: [] })` を呼んでから戻る。結果は [`poll_usb_device`] で 1 度だけ受け取る。
/// 画面 effect と同じ slot を共有し、どちらかが進行中・公開側の結果が未取得なら `Err(Internal)`（busy）。非対応・
/// secure context の外は `Err(Unsupported)`、要求の組み立て・同期例外は `Err(Internal)`（どちらも結果は届かない）。
/// wasm32 以外は `Err(Unsupported)`（同期の [`platform_usb_device`] を使う）。
pub fn begin_usb_device(api: crate::contract::UsbPickApi) -> Result<u64, UsbDeviceError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(|id| crate::web::begin_public(api, id))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = api;
        Err(UsbDeviceError::Unsupported)
    }
}

/// [`begin_usb_device`] の結果を 1 度だけ受け取る。未確定・未知の id・取得済み・discard 済みは `None`。
/// 成功は選ばれた機器（WebUSB は 1 台、WebHID は選ばれた全件）。キャンセルは `Err(Cancelled)`、失敗は `Err(Internal)`
/// （0 件の成功には畳まない）。wasm32 以外は常に `None`。
pub fn poll_usb_device(request_id: u64) -> Option<Result<Vec<UsbDeviceEntry>, UsbDeviceError>> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::PUBLIC.poll(&bridge::SLOT, request_id, || Err(UsbDeviceError::Internal))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_usb_device`] の要求を捨てる。捨てたら `true`。選択ダイアログは閉じられないため記録を捨てるだけで、Promise が
/// 確定するまで次の [`begin_usb_device`] は busy のまま（確定した結果は id で照合して捨て、製品名を保持しない）。
/// wasm32 以外は常に `false`。
pub fn discard_usb_device(request_id: u64) -> bool {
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
/// マウントごとの発送済み世代で二重に発送しない（effect はマイクロタスクへ退避された書き戻しの後にも同じ世代を観測する）。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない。先行があれば「処理中」の失敗を表示する）、確定したら slot と印を
/// 空けてから画面へ書き戻す。破棄済みマウントへの書き戻しは `Applier::apply` が捨て、`finish_read` は世代で古い結果を捨てる。
#[cfg(target_arch = "wasm32")]
pub fn usb_device_show_effect(
    state: &UsbDeviceShowState,
    applier: &fandhe_platform_web::Applier<UsbDeviceShowState>,
) {
    crate::web::register_release();
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    if !crate::web::mark_dispatched(applier.mount_id(), generation) {
        return;
    }
    applier.apply(mark_reading);
    let api = match request.source {
        ReadSource::WebUsb => UsbPickApi::WebUsb,
        ReadSource::WebHid => UsbPickApi::WebHid,
        // Web は browser_picker でしかマウントしないので防御の分岐（移す前と同じ）。
        ReadSource::System => {
            applier.apply(move |s| finish_read(s, generation, Err(ReadFailure::Unsupported)));
            return;
        }
    };
    let Some(request_id) = bridge::begin_screen() else {
        let busy = Err(ReadFailure::Failed(WEB_BUSY_TEXT.to_string()));
        applier.apply(move |s| finish_read(s, generation, busy));
        return;
    };
    let finish_with = move |applier: &fandhe_platform_web::Applier<UsbDeviceShowState>,
                            result: bridge::Outcome| {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN.release(request_id);
        let outcome = web_screen_outcome(result);
        applier.apply(move |s| finish_read(s, generation, outcome));
    };
    let done = applier.clone();
    if let Err(e) = crate::web::start(api, move |r| finish_with(&done, r)) {
        finish_with(applier, Err(e));
    }
}

// ホストの同期ドライバ（`drive_sync`）と Web の slot を確かめる。wasm32 では `drive_sync` が無いため外す。
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedUsbDevices as Unsupported;
    use fandhe_core::screens::usb_device_show::{ReadPhase, UNSUPPORTED_STATUS, pick_usb, read};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct Fake {
        result: Option<Vec<UsbDeviceEntry>>,
        calls: AtomicUsize,
    }

    impl Fake {
        fn new(result: Option<Vec<UsbDeviceEntry>>) -> Self {
            Self {
                result,
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl UsbDevices for Fake {
        fn list(&self) -> Result<Vec<UsbDeviceEntry>, UsbDeviceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.clone().ok_or(UsbDeviceError::Internal)
        }
    }

    fn sample() -> Vec<UsbDeviceEntry> {
        vec![UsbDeviceEntry {
            vendor_id: 0xfff0,
            product_id: 0x0a1b,
            name: Some("Keyboard".into()),
        }]
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<UsbDeviceShowState>>;

    fn channel() -> (CompletionSender<UsbDeviceShowState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn run(state: &mut UsbDeviceShowState, devices: &dyn UsbDevices) {
        let (sender, rx) = channel();
        drive_sync(state, &sender, devices);
        while let Ok(c) = rx.try_recv() {
            c(state);
        }
    }

    #[test]
    fn no_request_does_not_call_os() {
        let (sender, rx) = channel();
        let fake = Fake::new(Some(sample()));
        let idle = UsbDeviceShowState {
            phase: ReadPhase::Idle,
            ..Default::default()
        };
        drive_sync(&idle, &sender, &fake);
        assert!(rx.try_recv().is_err());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn success_is_mapped() {
        let mut state = UsbDeviceShowState::default();
        run(&mut state, &Fake::new(Some(sample())));
        let rows = state.rows.expect("成功");
        assert_eq!((rows[0].vendor_id, rows[0].product_id), (0xfff0, 0x0a1b));
        assert_eq!(state.error, "");
    }

    #[test]
    fn unsupported_is_error_not_success() {
        let mut state = UsbDeviceShowState::default();
        run(&mut state, &Unsupported);
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert_eq!((state.rows, state.status.as_str()), (None, ""));
    }

    #[test]
    fn internal_failure_is_not_success() {
        let mut state = UsbDeviceShowState::default();
        run(&mut state, &Fake::new(None));
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        assert_eq!(state.rows, None);
    }

    #[test]
    fn stale_generation_completion_is_dropped() {
        let (sender, rx) = channel();
        let mut state = UsbDeviceShowState::default();
        drive_sync(&state, &sender, &Fake::new(Some(sample())));
        // 完了が届く前に状態が別の世代へ進んだ想定。
        state.phase = ReadPhase::Idle;
        read(&mut state);
        let before = state.clone();
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state, before);
    }

    #[test]
    fn web_sources_are_unsupported_without_calling_os() {
        let fake = Fake::new(Some(sample()));
        let mut state = UsbDeviceShowState::browser_picker();
        pick_usb(&mut state);
        run(&mut state, &fake);
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    /// 本物の `bridge` の static を触るテストを直列化し、slot と画面・公開側の印を空へ戻す。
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
    fn web_screen_outcome_matches_before_move() {
        let rows = web_screen_outcome(Ok(sample())).expect("成功");
        assert_eq!(
            (rows[0].vendor_id, rows[0].name.as_deref()),
            (0xfff0, Some("Keyboard"))
        );
        assert_eq!(
            web_screen_outcome(Err(UsbDeviceError::Cancelled)),
            Err(ReadFailure::Cancelled)
        );
        assert_eq!(
            web_screen_outcome(Err(UsbDeviceError::Unsupported)),
            Err(ReadFailure::Unsupported)
        );
        assert_eq!(
            web_screen_outcome(Err(UsbDeviceError::Internal)),
            Err(ReadFailure::Failed(FAILED_TEXT.to_string()))
        );
        // 処理中の案内は失敗として出す（成功・キャンセルに見せない）。
        let mut state = UsbDeviceShowState::browser_picker();
        pick_usb(&mut state);
        let generation = take_request(&state).expect("要求").generation;
        finish_read(
            &mut state,
            generation,
            Err(ReadFailure::Failed(WEB_BUSY_TEXT.to_string())),
        );
        assert!(state.error.ends_with(WEB_BUSY_TEXT), "{}", state.error);
        assert_eq!(state.rows, None);
    }

    #[test]
    fn web_public_and_screen_exclude_each_other() {
        let _g = fresh_bridge();
        let lost = || Err(UsbDeviceError::Internal);
        // 開始の失敗は slot と印を空けて返す（結果は届かない）。
        assert_eq!(
            bridge::begin_public(|_| Err(UsbDeviceError::Unsupported)),
            Err(UsbDeviceError::Unsupported)
        );
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        assert_eq!(
            bridge::begin_public(|_| Ok(())),
            Err(UsbDeviceError::Internal)
        );
        assert_eq!(bridge::begin_screen(), None);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        bridge::settle_public(id, Err(UsbDeviceError::Cancelled));
        // 未取得の結果がある間も busy。結果は 1 度だけ。
        assert_eq!(bridge::begin_screen(), None);
        assert_eq!(
            bridge::PUBLIC.poll(&bridge::SLOT, id, lost),
            Some(Err(UsbDeviceError::Cancelled))
        );
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);

        // 画面の進行中は公開側が busy。
        let screen = bridge::begin_screen().unwrap();
        assert_eq!(
            bridge::begin_public(|_| Ok(())),
            Err(UsbDeviceError::Internal)
        );
        assert_eq!(bridge::begin_screen(), None);
        bridge::SLOT.clear(screen);
        bridge::SCREEN.release(screen);
        assert!(bridge::begin_public(|_| Ok(())).is_ok());
    }

    #[test]
    fn web_discard_keeps_busy_until_settled() {
        let _g = fresh_bridge();
        let lost = || Err(UsbDeviceError::Internal);
        let id = bridge::begin_public(|_| Ok(())).unwrap();
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert!(!bridge::PUBLIC.discard(&bridge::SLOT, id));
        // 選択ダイアログは閉じられないため、確定までは次の開始を断る。
        assert_eq!(
            bridge::begin_public(|_| Ok(())),
            Err(UsbDeviceError::Internal)
        );
        assert_eq!(bridge::begin_screen(), None);
        // 捨てた要求の確定は結果を置かずに slot を空ける（製品名を保持しない）。誰にも返らない。
        bridge::settle_public(id, Ok(sample()));
        assert_eq!(bridge::SLOT.snapshot(), None);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, id, lost), None);
        let next = bridge::begin_public(|_| Ok(())).unwrap();
        assert_ne!(next, id);
        assert_eq!(bridge::PUBLIC.poll(&bridge::SLOT, next, lost), None);
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, next));
    }

    #[test]
    fn public_entry_is_unsupported_off_web() {
        assert_eq!(
            begin_usb_device(crate::contract::UsbPickApi::WebUsb),
            Err(UsbDeviceError::Unsupported)
        );
        assert_eq!(poll_usb_device(1), None);
        assert!(!discard_usb_device(1));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        assert!(matches!(
            platform_usb_device().list(),
            Err(UsbDeviceError::Unsupported)
        ));
    }
}

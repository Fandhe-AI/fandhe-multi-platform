//! Phase 11 の拡充ループ（親 #1131）型サンプル「端末・OS 情報」（Issue #1304）の effect ドライバ。
//! `fandhe_core::screens::device_info_show`（端末依存ゼロ）の要求を `take_request` で観測し、
//! `crate::contract::DeviceInfo` を UI スレッドから同期で 1 回だけ読んで、結果を
//! `CompletionSender` 経由で注入する（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から
//! `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`fandhe_runtime::EffectFn` 参照）。契約の SSOT は
//! `crate::contract`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_device_info`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を
//! 持つモジュールだけを埋める（macOS: `macos`、Windows: `windows`、
//! iOS: `ios`（#1305）、Android: `android`（#1306））。それ以外は
//! `UnsupportedDeviceInfo` 固定で、ダミーの成功実装へは倒さない。
//! Web（wasm32、#1509）は版と機種が Promise で届くため本経路を通らず、[`begin_device_info`] / [`poll_device_info`] /
//! [`discard_device_info`] と、DOM 出力の画面用の同名の wasm32 版 `device_info_show_effect`（`fandhe_platform_web::Applier`
//! を受け取る）が `bridge` の同じ要求の追跡を使う（`contract` の「Web（wasm32）」）。読み取りは `web.rs`。
//!
//! # 同期読み取り
//!
//! 読み取りは押下時の 1 回だけで、ワーカーも再描画予約も持たない。完了は `finish_read` が
//! 世代を照合して反映する。

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android"
)))]
use crate::contract::UnsupportedDeviceInfo;
use crate::contract::{DeviceInfo, DeviceInfoSnapshot};
use crate::error::DeviceInfoError;
use fandhe_core::screens::device_info_show::{
    DeviceInfoReading, DeviceInfoShowState, ReadFailure, finish_read, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// Web で、どちらかが進行中・公開側の結果が未取得の間の開始（`contract` の「Web（wasm32）」）。
pub(crate) const BUSY: DeviceInfoError = DeviceInfoError::Internal("device_info busy");

/// Web の要求の追跡（公開入口と DOM 出力の画面 effect が共有する 1 本の `RequestSlot`）。
/// 画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::DeviceInfoSnapshot;
    use crate::error::DeviceInfoError;

    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 確定した結果。
    pub(crate) type Outcome = Result<DeviceInfoSnapshot, DeviceInfoError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面 effect が追う自分の分の要求。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    pub(crate) use super::BUSY;

    /// 画面側の開始。進行中の要求と公開側の未取得の結果は置き換えない（Promise は取り消せないため）。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。busy なら `Err(BUSY)`。`start` が呼ぶ前に失敗したら slot と印を空けて返す（結果は届かない）。
    /// ホストのテストが `start` を差し替えるため、ブラウザ呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), DeviceInfoError>,
    ) -> Result<u64, DeviceInfoError> {
        let request_id = PUBLIC.begin(&SLOT, &SCREEN_OWNER).ok_or(BUSY)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// slot から要求が消えたときに公開側へ返す値（Web には再生成の reset が無く、通常は起きない）。
    pub(crate) fn lost() -> Outcome {
        Err(DeviceInfoError::Internal("device_info lost"))
    }
}

/// 公開入口（Web）: 端末情報の読み取りを始め、結果を受け取る要求 id を返す。結果は [`poll_device_info`] で 1 度だけ取り出す。
/// 進行中（画面経由を含む）・自分の結果が未取得の間は `Err(Internal("device_info busy"))`、`window` が無いと
/// `Err(Unsupported)`。wasm32 以外は `Unsupported`（同期の [`platform_device_info`] を使う）。
pub fn begin_device_info() -> Result<u64, DeviceInfoError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(crate::web::begin_read)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(DeviceInfoError::Unsupported)
    }
}

/// [`begin_device_info`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着・旧 id・取り出し済み・捨てた id・0・
/// wasm32 以外は `None`。
pub fn poll_device_info(request_id: u64) -> Option<Result<DeviceInfoSnapshot, DeviceInfoError>> {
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

/// [`begin_device_info`] の自分の要求を捨てる。公開入口の現在の要求のときだけ `true`。Promise は取り消せないため、
/// 確定するまで次の開始は busy のまま（後から届いた結果は id で照合して捨てる）。wasm32 以外は `false`。
pub fn discard_device_info(request_id: u64) -> bool {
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

/// 現在のプラットフォームに応じた `DeviceInfo` 実装を返す（状態を持たないため呼び出しごとに構築）。
pub fn platform_device_info() -> Box<dyn DeviceInfo> {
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
        Box::new(UnsupportedDeviceInfo)
    }
}

/// device の値を画面用の値へ写す。
fn to_reading(s: DeviceInfoSnapshot) -> DeviceInfoReading {
    DeviceInfoReading {
        os_name: s.os_name,
        os_version: s.os_version,
        model: s.model,
        memory_bytes: s.memory_bytes,
        free_storage_bytes: s.free_storage_bytes,
    }
}

/// 読み取り結果を画面の値へ写す（同期の OS 実装と Web の画面 effect で共通）。
fn to_screen(
    result: Result<DeviceInfoSnapshot, DeviceInfoError>,
) -> Result<DeviceInfoReading, ReadFailure> {
    match result {
        Ok(snapshot) => Ok(to_reading(snapshot)),
        Err(DeviceInfoError::Unsupported) => Err(ReadFailure::Unsupported),
        Err(e) if e == BUSY => Err(ReadFailure::Failed("別の読み取りの処理中".to_string())),
        // 画面へは固定文言のみ（OS の生コードは出さない、security.md A09）。
        Err(_) => Err(ReadFailure::Failed("端末情報の読み取り".to_string())),
    }
}

/// 要求 1 件を処理して完了を送る（テストから任意の実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &DeviceInfoShowState,
    sender: &CompletionSender<DeviceInfoShowState>,
    info: &dyn DeviceInfo,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;
    let result = to_screen(info.read());
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut DeviceInfoShowState| {
        finish_read(s, generation, result);
    }));
}

/// `registry.rs` の `effect` 区画から `device_info_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn device_info_show_effect(
    state: &DeviceInfoShowState,
    sender: &CompletionSender<DeviceInfoShowState>,
) {
    drive(state, sender, platform_device_info().as_ref());
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    /// DOM 出力の画面のマウントごとの発送済み世代（effect はマイクロタスクへ退避されて同じ世代を再観測するため、
    /// 二重に読み始めない）。マウント破棄で消す。
    static DISPATCHED: std::cell::RefCell<std::collections::HashMap<u64, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Web の画面 effect（`fandhe-web-dom` の `mount_with_effect` へ渡す）。要求 1 件ごとに 1 回だけ読み始める。
/// slot は進行中の印にだけ使い（公開入口と互いに置き換えない）、確定したら slot と印を空けてから画面へ書き戻す。
/// 破棄済みマウントへの書き戻しは `Applier::apply` が捨てる。
#[cfg(target_arch = "wasm32")]
pub fn device_info_show_effect(
    state: &DeviceInfoShowState,
    applier: &fandhe_platform_web::Applier<DeviceInfoShowState>,
) {
    use fandhe_core::screens::device_info_show::mark_reading;

    fandhe_platform_web::on_mount_release("device_info", |mount_id| {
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
    applier.apply(mark_reading);
    let finish = move |applier: &fandhe_platform_web::Applier<DeviceInfoShowState>,
                       result: bridge::Outcome| {
        let result = to_screen(result);
        applier.apply(move |s| finish_read(s, generation, result));
    };
    let Some(request_id) = bridge::begin_screen() else {
        return finish(applier, Err(bridge::BUSY));
    };
    let release = move || {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    };
    let done = applier.clone();
    let started = crate::web::start(move |result| {
        release();
        finish(&done, result);
    });
    if let Err(e) = started {
        release();
        finish(applier, Err(e));
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedDeviceInfo as Unsupported;
    use fandhe_core::screens::device_info_show::{ReadPhase, UNSUPPORTED_STATUS, read};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        snapshot: Option<DeviceInfoSnapshot>,
        calls: AtomicUsize,
    }

    impl Fake {
        fn new(snapshot: Option<DeviceInfoSnapshot>) -> Self {
            Self {
                snapshot,
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl DeviceInfo for Fake {
        fn read(&self) -> Result<DeviceInfoSnapshot, DeviceInfoError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.snapshot
                .clone()
                .ok_or(DeviceInfoError::Internal("device_info read"))
        }
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn channel() -> (
        CompletionSender<DeviceInfoShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<DeviceInfoShowState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 要求を立てて `drive` し、届いた完了をすべて適用した状態を返す。
    fn run(info: &dyn DeviceInfo) -> DeviceInfoShowState {
        let (sender, rx) = channel();
        let mut state = DeviceInfoShowState::default();
        read(&mut state);
        drive(&state, &sender, info);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        state
    }

    #[test]
    fn no_request_does_not_call_os() {
        let (sender, rx) = channel();
        let fake = Fake::new(Some(DeviceInfoSnapshot::default()));
        drive(&DeviceInfoShowState::default(), &sender, &fake);
        assert!(rx.try_recv().is_err());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn success_is_mapped() {
        let state = run(&Fake::new(Some(DeviceInfoSnapshot {
            os_name: Some("macOS".into()),
            free_storage_bytes: Some(0),
            ..Default::default()
        })));
        let r = state.reading.expect("成功");
        assert_eq!(r.os_name.as_deref(), Some("macOS"));
        assert_eq!(r.free_storage_bytes, Some(0));
        assert_eq!(state.error, "");
    }

    #[test]
    fn unsupported_is_error_not_success() {
        let state = run(&Unsupported);
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert_eq!(state.reading, None);
        assert_eq!(state.status, "");
    }

    #[test]
    fn internal_failure_is_not_success() {
        let state = run(&Fake::new(None));
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        assert_eq!(state.reading, None);
    }

    #[test]
    fn stale_generation_completion_is_dropped() {
        let (sender, rx) = channel();
        let mut state = DeviceInfoShowState::default();
        read(&mut state);
        drive(
            &state,
            &sender,
            &Fake::new(Some(DeviceInfoSnapshot::default())),
        );
        // 完了が届く前に状態が別の世代へ進んだ想定。
        state.phase = ReadPhase::Idle;
        read(&mut state);
        let before = state.clone();
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state, before);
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

    fn accepted(_id: u64) -> Result<(), DeviceInfoError> {
        Ok(())
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    fn linux() -> DeviceInfoSnapshot {
        DeviceInfoSnapshot {
            os_name: Some("Linux".into()),
            ..Default::default()
        }
    }

    #[test]
    fn public_result_is_taken_once_and_stale_id_is_dropped() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert_eq!(poll(id), None, "未着");
        assert!(
            !bridge::SLOT.deliver(id + 1, Ok(linux())),
            "旧・他の id は捨てる"
        );
        assert!(bridge::SLOT.deliver(id, Ok(linux())));
        assert_eq!(poll(id), Some(Ok(linux())));
        assert_eq!(poll(id), None, "取り出しは 1 度だけ");
    }

    #[test]
    fn busy_while_pending_or_unfetched_including_screen() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert_eq!(bridge::begin_public(accepted), Err(BUSY));
        assert_eq!(bridge::begin_screen(), None, "公開側の進行中は画面も断る");
        bridge::SLOT.deliver(id, Ok(linux()));
        assert_eq!(bridge::begin_screen(), None, "公開側の未取得の結果も守る");
        assert_eq!(poll(id), Some(Ok(linux())));

        let screen = bridge::begin_screen().expect("空けば画面が始められる");
        assert_eq!(
            bridge::begin_public(accepted),
            Err(BUSY),
            "画面の進行中は公開側を断る"
        );
        bridge::SLOT.clear(screen);
        bridge::SCREEN_OWNER.release(screen);
        assert!(bridge::begin_public(accepted).is_ok());
    }

    #[test]
    fn discard_keeps_busy_until_settled_and_drops_late_result() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert!(bridge::PUBLIC.discard(&bridge::SLOT, id));
        assert_eq!(poll(id), None, "捨てた id は None");
        assert_eq!(
            bridge::begin_public(accepted),
            Err(BUSY),
            "Promise の確定までは断る"
        );
        bridge::SLOT.deliver(id, Ok(linux()));
        let next = bridge::begin_public(accepted).unwrap();
        assert_ne!(next, id);
        assert_eq!(poll(next), None, "遅れた結果を新しい要求へ結びつけない");
    }

    #[test]
    fn start_failure_frees_slot() {
        let _g = fresh();
        let r = bridge::begin_public(|_| Err(DeviceInfoError::Unsupported));
        assert_eq!(r, Err(DeviceInfoError::Unsupported));
        assert!(bridge::begin_public(accepted).is_ok());
    }

    #[test]
    fn screen_mapping_does_not_claim_success() {
        assert_eq!(
            to_screen(Err(DeviceInfoError::Unsupported)),
            Err(ReadFailure::Unsupported)
        );
        assert_eq!(
            to_screen(Err(BUSY)),
            Err(ReadFailure::Failed("別の読み取りの処理中".to_string()))
        );
        assert_eq!(
            to_screen(Err(DeviceInfoError::Internal("device_info read"))),
            Err(ReadFailure::Failed("端末情報の読み取り".to_string()))
        );
    }

    #[test]
    fn public_entries_are_unsupported_off_web() {
        assert_eq!(begin_device_info(), Err(DeviceInfoError::Unsupported));
        assert_eq!(poll_device_info(1), None);
        assert!(!discard_device_info(1));
    }
}

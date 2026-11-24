//! Phase 11 の拡充ループ（親 #1136）型サンプル「音声デバイス」（Issue #1330）の effect ドライバ。
//! `fandhe_core::screens::audio_devices_show`（端末依存ゼロ）の要求を `take_request` で観測し、
//! `crate::contract::AudioDevices` を呼んで、結果を `CompletionSender` 経由で注入する
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる
//! 契約、`app::EffectFn` 参照）。契約の SSOT は `fandhe_cap_audio_devices`。
//!
//! # OS 別実装の差し込み口
//!
//! [`platform_audio_devices`] の cfg 分岐が全対象 OS の最終形で、各 OS は `implementation()` を
//! 持つモジュールだけを埋める（macOS: `macos_audio_devices`、Windows: `windows_audio_devices`、
//! iOS: `ios_audio_devices`（#1331）、Android: `android_audio_devices`（#1332））。それ以外は
//! `UnsupportedAudioDevices` 固定で、ダミーの成功実装へは倒さない。
//! Web（wasm32、#1509）は `enumerateDevices()` が Promise を返すため本経路を通らず、[`begin_audio_devices`] /
//! [`poll_audio_devices`] / [`discard_audio_devices`] と、DOM 出力の画面用の同名の wasm32 版 `audio_devices_show_effect`
//! （`fandhe_platform_web::Applier` を受け取る）が `bridge` の同じ要求の追跡を使う（`contract` の「Web（wasm32）」）。読み取りは `web.rs`。
//!
//! # 同期とワーカー
//!
//! macOS / iOS / Android は UI スレッドから同期で 1 回呼ぶ（[`drive_sync`]）。Windows は COM
//! 初期化の都合（UI スレッドは STA、実装は MTA）と戻らない場合の備えのため、ワーカーで呼び
//! 5 秒の期限を付ける（[`drive_worker`]）。期限切れ後に遅れて届いた結果は捨て、前回の OS 呼び出しが未終了の間は新しい呼び出しを起こさず失敗で確定する。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android"
)))]
use crate::contract::UnsupportedAudioDevices;
use crate::contract::{AudioDeviceList, AudioDevices, AudioDirection};
use crate::error::AudioDevicesError;
use fandhe_core::screens::audio_devices_show::{
    AudioDevicesReading, AudioDevicesShowState, DeviceGroup, ReadFailure, finish_read,
    mark_reading, take_request,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// Windows のワーカーが結果を待つ上限。
#[cfg(not(target_arch = "wasm32"))]
const LIST_DEADLINE: Duration = Duration::from_secs(5);

/// OS 呼び出し（内側スレッド）が実行中か。期限切れで画面を失敗にしても `list()` が戻るまでは
/// true のままで、その間は新しい OS スレッドを起こさない（戻らない実装でスレッドが累積しない）。
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
static OS_CALL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Web の要求の追跡（公開入口と DOM 出力の画面 effect が共有する 1 本の `RequestSlot`）。
/// 画面 effect は slot を進行中の印にだけ使い、確定したら空けてから画面へ書き戻す。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod bridge {
    use crate::contract::AudioDeviceList;
    use crate::error::AudioDevicesError;

    use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};

    /// 確定した結果。
    pub(crate) type Outcome = Result<AudioDeviceList, AudioDevicesError>;

    pub(crate) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    /// 画面 effect が追う自分の分の要求。
    pub(crate) static SCREEN_OWNER: SlotOwner = SlotOwner::new();
    /// 公開入口が追う自分の分の要求（poll・discard の直列化を含む）。
    pub(crate) static PUBLIC: PublicEntry = PublicEntry::new();

    /// 画面側の開始。進行中の要求と公開側の未取得の結果は置き換えない（Promise は取り消せないため）。
    pub(crate) fn begin_screen() -> Option<u64> {
        SCREEN_OWNER.begin_excluding(&SLOT, &[PUBLIC.owner()])
    }

    /// 公開入口の開始。どちらかが進行中・公開側の結果が未取得なら `Err(Internal)`（契約の busy）。`start` が
    /// 失敗したら slot と印を空けて返す（結果は届かない）。ホストのテストが `start` を差し替えるため、ブラウザ呼び出しを引数で受ける。
    pub(crate) fn begin_public(
        start: impl FnOnce(u64) -> Result<(), AudioDevicesError>,
    ) -> Result<u64, AudioDevicesError> {
        let request_id = PUBLIC
            .begin(&SLOT, &SCREEN_OWNER)
            .ok_or(AudioDevicesError::Internal)?;
        if let Err(e) = start(request_id) {
            PUBLIC.abort(&SLOT, request_id);
            return Err(e);
        }
        Ok(request_id)
    }

    /// slot から要求が消えたときに公開側へ返す値（Web には再生成の reset が無く、通常は起きない）。
    pub(crate) fn lost() -> Outcome {
        Err(AudioDevicesError::Internal)
    }
}

/// 公開入口（Web）: 音声デバイスの一覧の読み取りを始め、結果を受け取る要求 id を返す。結果は [`poll_audio_devices`] で
/// 1 度だけ取り出す。進行中（画面経由を含む）・自分の結果が未取得の間と同期例外は `Err(Internal)`、secure context でない・
/// `enumerateDevices` が無いと `Err(Unsupported)`。wasm32 以外は `Unsupported`（同期の [`platform_audio_devices`] を使う）。
pub fn begin_audio_devices() -> Result<u64, AudioDevicesError> {
    #[cfg(target_arch = "wasm32")]
    {
        bridge::begin_public(crate::web::begin_read)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(AudioDevicesError::Unsupported)
    }
}

/// [`begin_audio_devices`] の結果を取り出す。届いていれば 1 度だけ `Some`。未着・旧 id・取り出し済み・捨てた id・0・
/// wasm32 以外は `None`。
pub fn poll_audio_devices(request_id: u64) -> Option<Result<AudioDeviceList, AudioDevicesError>> {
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

/// [`begin_audio_devices`] の自分の要求を捨てる。公開入口の現在の要求のときだけ `true`。Promise は取り消せないため、
/// 確定するまで次の開始は busy のまま（後から届いた結果は id で照合して捨てる）。wasm32 以外は `false`。
pub fn discard_audio_devices(request_id: u64) -> bool {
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

/// 現在のプラットフォームに応じた `AudioDevices` 実装を返す（状態を持たないため呼び出しごとに構築）。
/// `Arc` なのは Windows でワーカーへ move するため。
pub fn platform_audio_devices() -> Arc<dyn AudioDevices> {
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
        Arc::new(UnsupportedAudioDevices)
    }
}

fn to_group(d: AudioDirection) -> DeviceGroup {
    match d {
        AudioDirection::Listed(v) => DeviceGroup::Listed(v.into_iter().map(|d| d.name).collect()),
        AudioDirection::Unavailable => DeviceGroup::Unavailable,
        AudioDirection::OnlyWhileMicActive => DeviceGroup::OnlyWhileMicActive,
        AudioDirection::AfterMicPermission => DeviceGroup::AfterMicPermission,
    }
}

/// device の値を画面用の値へ写す（同期の OS 実装と Web の画面 effect で共通）。
fn to_reading(l: AudioDeviceList) -> AudioDevicesReading {
    AudioDevicesReading {
        inputs: to_group(l.inputs),
        outputs: to_group(l.outputs),
    }
}

/// エラーを画面用の失敗へ写す。画面へは固定文言のみ（OS の生コードは出さない、security.md A09）。
fn to_failure(e: AudioDevicesError) -> ReadFailure {
    match e {
        AudioDevicesError::Unsupported => ReadFailure::Unsupported,
        _ => ReadFailure::Failed("音声デバイスの読み取り".to_string()),
    }
}

/// Web で公開入口の要求が進行中・未取得のときの画面の失敗（`contract` の「Web（wasm32）」の busy）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn busy_failure() -> ReadFailure {
    ReadFailure::Failed("別の読み取りの処理中".to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn send_finish(
    sender: &CompletionSender<AudioDevicesShowState>,
    generation: u64,
    result: Result<AudioDevicesReading, ReadFailure>,
) {
    // 受信側がドロップ済み（終了中）の送信失敗は無視してよい。
    let _ = sender.send(Box::new(move |s: &mut AudioDevicesShowState| {
        finish_read(s, generation, result);
    }));
}

/// 要求 1 件を UI スレッドで同期処理して完了を送る（macOS / iOS / Android 用。テストから任意の
/// 実装を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn drive_sync(
    state: &AudioDevicesShowState,
    sender: &CompletionSender<AudioDevicesShowState>,
    devices: &dyn AudioDevices,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let result = devices.list().map(to_reading).map_err(to_failure);
    send_finish(sender, request.generation, result);
}

/// 要求 1 件をワーカーで処理して完了を送る（Windows 用）。`deadline` を過ぎたら失敗を確定し、
/// 遅れて届いた結果は受信側が drop 済みのため捨てる。
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn drive_worker(
    state: &AudioDevicesShowState,
    sender: &CompletionSender<AudioDevicesShowState>,
    devices: Arc<dyn AudioDevices>,
    deadline: Duration,
    in_flight: &'static AtomicBool,
) {
    let Some(request) = take_request(state) else {
        return;
    };
    let generation = request.generation;

    // 前回の OS 呼び出しが未終了なら追加で起こさず、失敗として確定する（資源の累積防止）。
    if in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        send_finish(
            sender,
            generation,
            Err(ReadFailure::Failed("音声デバイスの読み取り".to_string())),
        );
        return;
    }

    // 次の再描画から `take_request` が `None` を返すようにし、二重に OS へ渡さない。
    let _ = sender.send(Box::new(mark_reading));

    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("audio-devices-list".to_string())
        .spawn(move || {
            let (tx, rx) = mpsc::channel();
            // 内側スレッドが OS を呼ぶ。期限切れで受信側を drop すると、遅れた結果は送れず捨てられる。
            let inner = std::thread::Builder::new()
                .name("audio-devices-os".to_string())
                .spawn(move || {
                    let r = devices.list();
                    // list() が戻ってから解放する（期限切れ後でも戻るまでは次を起こさない）。
                    in_flight.store(false, Ordering::SeqCst);
                    let _ = tx.send(r);
                });
            let result = match inner {
                Ok(_) => match rx.recv_timeout(deadline) {
                    Ok(r) => r.map(to_reading).map_err(to_failure),
                    Err(_) => Err(ReadFailure::Failed("音声デバイスの読み取り".to_string())),
                },
                Err(_) => {
                    in_flight.store(false, Ordering::SeqCst);
                    Err(ReadFailure::Failed("音声デバイスの読み取り".to_string()))
                }
            };
            send_finish(&worker_sender, generation, result);
        });
    if spawned.is_err() {
        in_flight.store(false, Ordering::SeqCst);
        // スレッドを起こせなくても要求を残さない（ボタンが戻らなくなるため）。
        send_finish(
            sender,
            generation,
            Err(ReadFailure::Failed("音声デバイスの読み取り".to_string())),
        );
    }
}

/// `registry.rs` の `effect` 区画から `audio_devices_show` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn audio_devices_show_effect(
    state: &AudioDevicesShowState,
    sender: &CompletionSender<AudioDevicesShowState>,
) {
    #[cfg(target_os = "windows")]
    drive_worker(
        state,
        sender,
        platform_audio_devices(),
        LIST_DEADLINE,
        &OS_CALL_IN_FLIGHT,
    );
    #[cfg(not(target_os = "windows"))]
    {
        // 非 Windows ではワーカー経路の期限定数は使わない。
        let _ = LIST_DEADLINE;
        drive_sync(state, sender, platform_audio_devices().as_ref());
    }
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
pub fn audio_devices_show_effect(
    state: &AudioDevicesShowState,
    applier: &fandhe_platform_web::Applier<AudioDevicesShowState>,
) {
    fandhe_platform_web::on_mount_release("audio_devices", |mount_id| {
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
    let finish = move |applier: &fandhe_platform_web::Applier<AudioDevicesShowState>,
                       result: Result<AudioDevicesReading, ReadFailure>| {
        applier.apply(move |s| finish_read(s, generation, result));
    };
    let Some(request_id) = bridge::begin_screen() else {
        return finish(applier, Err(busy_failure()));
    };
    let release = move || {
        bridge::SLOT.clear(request_id);
        bridge::SCREEN_OWNER.release(request_id);
    };
    let done = applier.clone();
    let started = crate::web::start(move |result| {
        release();
        finish(&done, result.map(to_reading).map_err(to_failure));
    });
    if let Err(e) = started {
        release();
        finish(applier, Err(to_failure(e)));
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    use super::*;
    use crate::contract::{UnsupportedAudioDevices as Unsupported, listed};
    use fandhe_core::screens::audio_devices_show::{READING_STATUS, ReadPhase, UNSUPPORTED_STATUS};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        result: Option<AudioDeviceList>,
        delay: Duration,
        calls: AtomicUsize,
    }

    impl Fake {
        fn new(result: Option<AudioDeviceList>) -> Arc<Self> {
            Self::slow(result, Duration::ZERO)
        }
        fn slow(result: Option<AudioDeviceList>, delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                result,
                delay,
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl AudioDevices for Fake {
        fn list(&self) -> Result<AudioDeviceList, AudioDevicesError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.delay);
            self.result.clone().ok_or(AudioDevicesError::Internal)
        }
    }

    /// テストごとに独立した実行中フラグ（static を共有すると並列テストが干渉する）。
    fn flag() -> &'static AtomicBool {
        Box::leak(Box::new(AtomicBool::new(false)))
    }

    fn sample() -> AudioDeviceList {
        AudioDeviceList {
            inputs: listed([Some("Mic".into())]),
            outputs: AudioDirection::Unavailable,
        }
    }

    type Rx = mpsc::Receiver<fandhe_runtime::Completion<AudioDevicesShowState>>;

    fn channel() -> (CompletionSender<AudioDevicesShowState>, Rx) {
        let (tx, rx) = mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    /// 起動時の要求を `drive_sync` し、届いた完了をすべて適用した状態を返す。
    fn run_sync(devices: &dyn AudioDevices) -> AudioDevicesShowState {
        let (sender, rx) = channel();
        let mut state = AudioDevicesShowState::default();
        drive_sync(&state, &sender, devices);
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        state
    }

    #[test]
    fn no_request_does_not_call_os() {
        let (sender, rx) = channel();
        let fake = Fake::new(Some(sample()));
        let idle = AudioDevicesShowState {
            phase: ReadPhase::Idle,
            ..Default::default()
        };
        drive_sync(&idle, &sender, fake.as_ref());
        assert!(rx.try_recv().is_err());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn success_is_mapped() {
        let state = run_sync(Fake::new(Some(sample())).as_ref());
        let r = state.reading.expect("成功");
        assert_eq!(r.inputs, DeviceGroup::Listed(vec![Some("Mic".into())]));
        assert_eq!(r.outputs, DeviceGroup::Unavailable);
        assert_eq!(state.error, "");
    }

    #[test]
    fn unsupported_is_error_not_success() {
        let state = run_sync(&Unsupported);
        assert_eq!(state.error, UNSUPPORTED_STATUS);
        assert_eq!(state.reading, None);
        assert_eq!(state.status, "");
    }

    #[test]
    fn internal_failure_is_not_success() {
        let state = run_sync(Fake::new(None).as_ref());
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        assert_eq!(state.reading, None);
    }

    #[test]
    fn stale_generation_completion_is_dropped() {
        let (sender, rx) = channel();
        let mut state = AudioDevicesShowState::default();
        drive_sync(&state, &sender, Fake::new(Some(sample())).as_ref());
        // 完了が届く前に状態が別の世代へ進んだ想定。
        state.phase = ReadPhase::Idle;
        fandhe_core::screens::audio_devices_show::read(&mut state);
        let before = state.clone();
        while let Ok(c) = rx.try_recv() {
            c(&mut state);
        }
        assert_eq!(state, before);
    }

    #[test]
    fn worker_marks_reading_first_then_finishes() {
        let (sender, rx) = channel();
        let mut state = AudioDevicesShowState::default();
        let fake = Fake::new(Some(sample()));
        let flag = flag();
        drive_worker(&state, &sender, fake.clone(), Duration::from_secs(5), flag);
        let first = rx.recv_timeout(Duration::from_secs(5)).expect("mark");
        first(&mut state);
        assert_eq!(state.status, READING_STATUS);
        // 処理中は再度ドライブしても OS を呼ばない。
        drive_worker(&state, &sender, fake.clone(), Duration::from_secs(5), flag);
        let second = rx.recv_timeout(Duration::from_secs(5)).expect("finish");
        second(&mut state);
        assert!(state.reading.is_some());
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn worker_deadline_is_failure_and_late_result_is_not_success() {
        let (sender, rx) = channel();
        let mut state = AudioDevicesShowState::default();
        let fake = Fake::slow(Some(sample()), Duration::from_millis(200));
        drive_worker(&state, &sender, fake, Duration::from_millis(20), flag());
        let mut applied = 0;
        while let Ok(c) = rx.recv_timeout(Duration::from_millis(500)) {
            c(&mut state);
            applied += 1;
        }
        assert_eq!(applied, 2, "mark_reading と失敗の 2 件だけ");
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        assert_eq!(state.reading, None);
    }

    #[test]
    fn worker_does_not_spawn_while_previous_call_is_unfinished() {
        let flag = flag();
        let fake = Fake::slow(Some(sample()), Duration::from_millis(300));
        let (sender, rx) = channel();
        let mut state = AudioDevicesShowState::default();
        drive_worker(
            &state,
            &sender,
            fake.clone(),
            Duration::from_millis(20),
            flag,
        );
        while let Ok(c) = rx.recv_timeout(Duration::from_millis(150)) {
            c(&mut state);
        }
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        // 期限切れ後も前回の list() は未終了。再取得しても OS を呼ばず失敗になる。
        fandhe_core::screens::audio_devices_show::read(&mut state);
        drive_worker(
            &state,
            &sender,
            fake.clone(),
            Duration::from_millis(20),
            flag,
        );
        while let Ok(c) = rx.recv_timeout(Duration::from_millis(100)) {
            c(&mut state);
        }
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
        assert!(state.error.starts_with("失敗しました: "), "{}", state.error);
        // 前回が戻れば次を起動できる。
        std::thread::sleep(Duration::from_millis(400));
        fandhe_core::screens::audio_devices_show::read(&mut state);
        drive_worker(&state, &sender, fake.clone(), Duration::from_secs(5), flag);
        while let Ok(c) = rx.recv_timeout(Duration::from_millis(800)) {
            c(&mut state);
        }
        assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
        assert!(state.reading.is_some());
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test]
    fn unsupported_os_implementation_is_unsupported() {
        assert!(matches!(
            platform_audio_devices().list(),
            Err(AudioDevicesError::Unsupported)
        ));
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::*;
    use crate::contract::listed;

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

    fn accepted(_id: u64) -> Result<(), AudioDevicesError> {
        Ok(())
    }

    fn poll(id: u64) -> Option<bridge::Outcome> {
        bridge::PUBLIC.poll(&bridge::SLOT, id, bridge::lost)
    }

    fn mic() -> AudioDeviceList {
        AudioDeviceList {
            inputs: listed([Some("Mic".into())]),
            outputs: AudioDirection::AfterMicPermission,
        }
    }

    #[test]
    fn public_result_is_taken_once_and_stale_id_is_dropped() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert_eq!(poll(id), None, "未着");
        assert!(
            !bridge::SLOT.deliver(id + 1, Ok(mic())),
            "旧・他の id は捨てる"
        );
        assert!(bridge::SLOT.deliver(id, Ok(mic())));
        assert_eq!(poll(id), Some(Ok(mic())));
        assert_eq!(poll(id), None, "取り出しは 1 度だけ");
    }

    #[test]
    fn busy_while_pending_or_unfetched_including_screen() {
        let _g = fresh();
        let id = bridge::begin_public(accepted).unwrap();
        assert_eq!(
            bridge::begin_public(accepted),
            Err(AudioDevicesError::Internal)
        );
        assert_eq!(bridge::begin_screen(), None, "公開側の進行中は画面も断る");
        bridge::SLOT.deliver(id, Ok(mic()));
        assert_eq!(bridge::begin_screen(), None, "公開側の未取得の結果も守る");
        assert_eq!(poll(id), Some(Ok(mic())));

        let screen = bridge::begin_screen().expect("空けば画面が始められる");
        assert_eq!(
            bridge::begin_public(accepted),
            Err(AudioDevicesError::Internal),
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
            Err(AudioDevicesError::Internal),
            "Promise の確定までは断る"
        );
        bridge::SLOT.deliver(id, Ok(mic()));
        let next = bridge::begin_public(accepted).unwrap();
        assert_ne!(next, id);
        assert_eq!(poll(next), None, "遅れた結果を新しい要求へ結びつけない");
    }

    #[test]
    fn start_failure_frees_slot() {
        let _g = fresh();
        let r = bridge::begin_public(|_| Err(AudioDevicesError::Unsupported));
        assert_eq!(r, Err(AudioDevicesError::Unsupported));
        assert!(bridge::begin_public(accepted).is_ok());
    }

    #[test]
    fn screen_mapping_keeps_after_mic_permission_and_failures() {
        let r = to_reading(mic());
        assert_eq!(r.inputs, DeviceGroup::Listed(vec![Some("Mic".into())]));
        assert_eq!(r.outputs, DeviceGroup::AfterMicPermission);
        assert_eq!(
            to_failure(AudioDevicesError::Unsupported),
            ReadFailure::Unsupported
        );
        assert_eq!(
            to_failure(AudioDevicesError::Internal),
            ReadFailure::Failed("音声デバイスの読み取り".to_string())
        );
        assert_ne!(busy_failure(), to_failure(AudioDevicesError::Internal));
    }

    #[test]
    fn public_entries_are_unsupported_off_web() {
        assert_eq!(begin_audio_devices(), Err(AudioDevicesError::Unsupported));
        assert_eq!(poll_audio_devices(1), None);
        assert!(!discard_audio_devices(1));
    }
}

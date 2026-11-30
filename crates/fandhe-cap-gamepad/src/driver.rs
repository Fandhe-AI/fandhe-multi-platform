//! Phase 11 の拡充ループ（親 #932）型サンプル「ゲームコントローラ」（Issue #933）の
//! effect ドライバ。`fandhe_core::screens::gamepad_show`（端末依存ゼロ）へ、
//! `crate::contract::Gamepad` から読んだ最新スナップショットを渡す
//! （`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S, &CompletionSender<S>)` として
//! 呼ばれる契約、`fandhe_runtime::EffectFn` 参照）。
//!
//! # 実装スコープ（Issue #933・#934・#935）
//!
//! Windows は [`WindowsGamepad`](crate::windows::WindowsGamepad)、
//! iOS / macOS は [`AppleGamepad`](crate::apple::AppleGamepad)
//! （`GCController` を pull で読む、`apple.rs` 参照）、Android は
//! [`AndroidGamepad`](crate::android::AndroidGamepad)
//! （`android.rs` 参照）を使う。それ以外（Linux/その他）は常に
//! `GamepadError::Unsupported("gamepad")` を返す `UnsupportedGamepad` にする
//! （`fandhe-cap-location` の `driver.rs` の cfg カスケードと同型。ダミー座標へフォールバックしない）。
//! Web（wasm32）は `web.rs` の `WebGamepad`（Gamepad API、#936。#1490 で `fandhe-web-dom` から移した）を返す。
//! wasm32 の画面 effect は DOM 出力（`fandhe-web-dom` の `mount_with_effect`）が呼ぶ `Applier` 版で、`requestAnimationFrame` の
//! タイムスタンプで dt を測る（`std::time::Instant` は wasm32 で panic するため、`LAST_TICK` と `drive` は native に限る）。
//!
//! 代替入力（スライダー・チェックボックス）は `fandhe_core::screens::gamepad_show::
//! GamepadShowState` 自身の `alt_x`/`alt_y`/`alt_button` フィールドとして画面側で
//! 直接バインドされている（`gamepad_show_screen` の `.slider()`/`.checkbox()`
//! 参照）ため、`fandhe-cap-tilt-motion` の `contract.rs`/`fandhe-cap-location` の `contract.rs` の `DummyMotion`/`SharedLocation` のような
//! 別建ての共有ダミーオブジェクトは本ドライバでは持たない（実装が非対応・未接続の
//! ときに [`fandhe_core::screens::gamepad_show::apply_disconnected`]/[`apply_unsupported`]
//! が状態の `alt_x`/`alt_y`/`alt_button` をそのまま読む設計、ponytail: 不要な抽象を
//! 増やさない）。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(any(target_arch = "wasm32", test))]
use crate::contract::GamepadSnapshot;
use crate::contract::{Gamepad, pressed_labels};
use crate::error::GamepadError;
use fandhe_core::screens::gamepad_show::{
    GamepadShowState, GamepadView, apply_connected, apply_disconnected, apply_unsupported,
    is_at_rest, pressed_text,
};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 1 フレームで進める時間の上限（`tilt_ball::step` と同じ値）。
const MAX_DT: f32 = 0.1;
/// `LAST_TICK` が未初期化（起動直後の 1 フレーム目）のときに使う既定 dt（60fps 相当）。
const DEFAULT_DT: f32 = 1.0 / 60.0;
/// 「傾き無し」とみなす閾値（`fandhe-cap-tilt-motion` の `driver.rs::TILT_EPSILON` と同じ考え方）。
const STICK_EPSILON: f32 = 0.02;
/// 押下中ボタン名の区切り文字。
const LABEL_SEPARATOR: &str = "、";

/// Windows / iOS / macOS（いずれもプル方式、`WindowsGamepad`/`AppleGamepad` モジュール
/// doc 参照）で静止判定によりガードした後、次に OS 側の現在値を読み直すまでの間隔。
///
/// これらの実装はホットプラグ通知・イベント購読を持たない（モジュール doc 参照）ため、
/// スティック中央化・押下解除で送信をスキップした後に再描画予約を切ると、次に
/// `ProxyApp::update` が呼ばれる機会（他の UI 入力）が無い限りポーリングが止まり、
/// 以後スティックを動かしても・未接続からコントローラを接続しても検知できない
/// （codex-review 指摘 P1・Cursor Bugbot 指摘 High、PR #937）。`fandhe-cap-tilt-motion` の `driver.rs::
/// IOS_IDLE_POLL_INTERVAL` と同じ考え方で、スキップ中も定期的に起こし直す。
/// ponytail: 固定間隔のポーリング。取りこぼし（最大この間隔分の反応遅延）が要件上
/// 問題になった場合は、`Windows.Gaming.Input`/`GCControllerDidConnectNotification`
/// のイベント購読へ上げる。
#[cfg(any(target_os = "windows", target_os = "ios", target_os = "macos"))]
const IDLE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// 常に非対応を返す実装（Windows/iOS/macOS/Android 以外の cfg 分岐、`fandhe-cap-location` の `driver.rs` の
/// `UNSUPPORTED_PUSHED` 相当の判断をここでは実装自体で表現する）。それらのビルドでは
/// `platform_gamepad()` の cfg 分岐から参照されないため `dead_code` を許可する
/// （`fandhe-cap-tilt-motion` の `driver.rs::GRAVITY_EARTH` と同じ判断）。
#[cfg_attr(
    any(
        target_os = "windows",
        target_os = "ios",
        target_os = "macos",
        target_os = "android",
        target_arch = "wasm32"
    ),
    allow(dead_code)
)]
struct UnsupportedGamepad;

impl Gamepad for UnsupportedGamepad {
    fn read(&self) -> Result<Option<crate::contract::GamepadSnapshot>, GamepadError> {
        Err(GamepadError::Unsupported("gamepad"))
    }
}

/// 実行対象プラットフォームに応じた `Gamepad` 実装を返す（`fandhe-cap-clipboard` の `driver.rs::
/// platform_clipboard` と同型の cfg カスケード。状態を持たない実装のみのため
/// `OnceLock` は使わず、呼び出しごとに構築する）。
pub fn platform_gamepad() -> Box<dyn Gamepad> {
    #[cfg(target_os = "windows")]
    {
        Box::new(crate::windows::WindowsGamepad)
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        Box::new(crate::apple::AppleGamepad)
    }
    #[cfg(target_os = "android")]
    {
        Box::new(crate::android::AndroidGamepad)
    }
    #[cfg(target_arch = "wasm32")]
    {
        Box::new(crate::web::WebGamepad)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "ios",
        target_os = "macos",
        target_os = "android",
        target_arch = "wasm32"
    )))]
    {
        Box::new(UnsupportedGamepad)
    }
}

/// 直近の `gamepad_show_effect` 呼び出し時刻（dt 実測用、`fandhe-cap-tilt-motion` の `driver.rs::LAST_TICK`
/// と同じ役割）。
#[cfg(not(target_arch = "wasm32"))]
static LAST_TICK: Mutex<Option<Instant>> = Mutex::new(None);

/// 前回呼び出しからの経過秒数を実測し、`[0.0, MAX_DT]` へクランプして返す
/// （`fandhe-cap-tilt-motion` の `driver.rs::measure_dt` と同型）。
#[cfg(not(target_arch = "wasm32"))]
fn measure_dt() -> f32 {
    let mut last = LAST_TICK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = Instant::now();
    let dt = match *last {
        Some(prev) => now.duration_since(prev).as_secs_f32(),
        None => DEFAULT_DT,
    };
    *last = Some(now);
    dt.clamp(0.0, MAX_DT)
}

/// `gamepad` から読んだ結果と代替入力から、次フレームで使う
/// `(表示状態, 左スティック x, y, 押下中ボタン名)` を決める純関数。実コントローラが
/// 読めているとき（`Ok(Some(..))`）は代替入力を一切見ない（上書きしない契約、
/// `gamepad_show` モジュール doc 参照）。
#[cfg(not(target_arch = "wasm32"))]
fn resolve_frame(
    state: &GamepadShowState,
    gamepad: &dyn Gamepad,
) -> (GamepadView, f32, f32, String) {
    match gamepad.read() {
        Ok(Some(snapshot)) => {
            let pressed = pressed_labels(snapshot.buttons).join(LABEL_SEPARATOR);
            (
                GamepadView::Connected,
                snapshot.left_stick.0,
                snapshot.left_stick.1,
                pressed,
            )
        }
        Ok(None) => alt_frame(state, GamepadView::DisconnectedAlt),
        Err(GamepadError::Unsupported(_)) => alt_frame(state, GamepadView::UnsupportedAlt),
        // タイムアウト・その他の一時的な読み取り失敗も代替入力へ倒す（未接続と同じ扱い。
        // `gamepad_show::GamepadView` は 3 状態のみのため、専用の失敗表示は本 Issue の
        // スコープ外とする）。
        Err(_) => alt_frame(state, GamepadView::DisconnectedAlt),
    }
}

/// 代替ボタン（`alt_button`）の押下を、`apply_disconnected` 等が書く押下中の文へ写す。
fn alt_pressed(alt_button: bool) -> &'static str {
    if alt_button { "代替ボタン" } else { "" }
}

/// 代替入力（画面状態の `alt_x`/`alt_y`/`alt_button`）から表示情報を組み立てる。
#[cfg(not(target_arch = "wasm32"))]
fn alt_frame(state: &GamepadShowState, view: GamepadView) -> (GamepadView, f32, f32, String) {
    let pressed = alt_pressed(state.alt_button).to_string();
    (view, state.alt_x, state.alt_y, pressed)
}

/// 傾き 0 かつ静止中・表示状態も押下も変化が無ければ完了送信をスキップしてよいかを
/// 判定する純関数（`fandhe-cap-tilt-motion` の `driver.rs::can_skip_send` と同じ考え方。egui を無駄に
/// 再描画させないため）。
#[cfg(not(target_arch = "wasm32"))]
fn can_skip_send(
    state: &GamepadShowState,
    view: GamepadView,
    x: f32,
    y: f32,
    pressed: &str,
) -> bool {
    view == state.view
        && pressed == pressed_text(state)
        && x.abs() <= STICK_EPSILON
        && y.abs() <= STICK_EPSILON
        && is_at_rest(state)
}

/// `gamepad` から次フレームの入力を決め、変化があれば [`apply_connected`]/
/// [`apply_disconnected`]/[`apply_unsupported`] のいずれかを適用する完了を送る
/// （テストから `cfg` 抜きで検証できるよう `gamepad_show_effect` 本体から切り出す、
/// `fandhe-cap-tilt-motion` の `driver.rs::drive` と同型）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &GamepadShowState,
    sender: &CompletionSender<GamepadShowState>,
    gamepad: &dyn Gamepad,
    dt: f32,
) {
    let (view, x, y, pressed) = resolve_frame(state, gamepad);

    if can_skip_send(state, view, x, y, &pressed) {
        // Windows/iOS/macOS のみ: プル方式のためイベント購読が無く、定期的に起こして
        // 読み直さないと以後のスティック操作・接続検知を取りこぼす
        // （IDLE_POLL_INTERVAL のコメント参照）。
        #[cfg(any(target_os = "windows", target_os = "ios", target_os = "macos"))]
        sender.request_repaint_after(IDLE_POLL_INTERVAL);
        return;
    }

    let phys_x = if x.abs() <= STICK_EPSILON { 0.0 } else { x };
    let phys_y = if y.abs() <= STICK_EPSILON { 0.0 } else { y };

    // 受信側（ProxyApp）がドロップ済み（アプリ終了中）の送信失敗は無視してよい
    // （coding-rust.md: panic を API 契約にしない、`fandhe-cap-tilt-motion` の `driver.rs` と同じ判断）。
    let _ = sender.send(Box::new(move |s: &mut GamepadShowState| match view {
        GamepadView::Connected => apply_connected(s, phys_x, phys_y, pressed, dt),
        GamepadView::DisconnectedAlt => apply_disconnected(s, dt),
        GamepadView::UnsupportedAlt => apply_unsupported(s, dt),
    }));
}

/// `registry.rs` の `effect` 区画から `gamepad_show` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn gamepad_show_effect(state: &GamepadShowState, sender: &CompletionSender<GamepadShowState>) {
    let dt = measure_dt();
    drive(state, sender, platform_gamepad().as_ref(), dt);
}

/// DOM 出力で次フレームに画面へ適用する内容（[`Gamepad::read`] の結果から決まる、[`resolve_frame`] の Web 版。
/// 代替入力は状態の側にあるため、未接続・非対応は値を持たない。省くかは [`Shown`] の写しで決める）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Frame {
    /// 実コントローラを読めている。`x`/`y` はデッドゾーン畳み込み済みの左スティック。
    Connected { x: f32, y: f32, pressed: String },
    /// 未接続（代替入力が効く）。
    Disconnected,
    /// 非対応（代替入力が効く。永続的な非対応・非標準配置のいずれも含む）。
    Unsupported,
}

/// [`Gamepad::read`] の結果を [`Frame`] へ写す
/// （`resolve_frame` と同じ判定基準）。
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn frame_from_read(read: Result<Option<GamepadSnapshot>, GamepadError>) -> Frame {
    match read {
        Ok(Some(snapshot)) => {
            let pressed = pressed_labels(snapshot.buttons).join(LABEL_SEPARATOR);
            let deadzone = |v: f32| if v.abs() <= STICK_EPSILON { 0.0 } else { v };
            Frame::Connected {
                x: deadzone(snapshot.left_stick.0),
                y: deadzone(snapshot.left_stick.1),
                pressed,
            }
        }
        Ok(None) => Frame::Disconnected,
        Err(GamepadError::Unsupported(_)) => Frame::Unsupported,
        // タイムアウト・その他の一時的な読み取り失敗も未接続と同じ扱いへ倒す
        // （`gamepad_show::GamepadView` は 3 状態のみのため、専用の失敗表示は
        // 本 Issue のスコープ外、`resolve_frame`
        // と同じ判断）。
        Err(_) => Frame::Disconnected,
    }
}

/// DOM 出力で直近の render が表示している内容（wasm32 版の `gamepad_show_effect` が描画のたびに更新し、
/// `run_tick_web` が読む。「変化が無ければ再描画をスキップする」判定のためだけに使う）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Shown {
    pub view: GamepadView,
    pub pressed: String,
    pub at_rest: bool,
    /// 代替入力を反映しても表示が変わらないか（代替の X・Y が [`STICK_EPSILON`] 以下で、押下中の文が
    /// `alt_button` と同じ。native の `can_skip_send` が `alt_frame` の値で比べるのと同じ条件）。
    pub alt_idle: bool,
}

#[cfg(any(target_arch = "wasm32", test))]
impl Shown {
    fn of(state: &GamepadShowState) -> Self {
        Self {
            view: state.view,
            pressed: pressed_text(state).to_string(),
            at_rest: is_at_rest(state),
            alt_idle: state.alt_x.abs() <= STICK_EPSILON
                && state.alt_y.abs() <= STICK_EPSILON
                && pressed_text(state) == alt_pressed(state.alt_button),
        }
    }
}

/// DOM 出力の画面の `p`（案内・玉の位置・押下中の 1 行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &GamepadShowState) -> Vec<String> {
    vec![fandhe_core::screens::gamepad_show::status_text(s)]
}

/// `frame` を適用せずスキップしてよいかを判定する（native の `can_skip_send` と同じ考え方。無駄な再描画を避ける）。
///
/// DOM 出力の代替入力（スライダー・チェックボックス）は実際の `input` で、`change` が `alt_x`/`alt_y`/`alt_button` を
/// 書き換える（`fandhe-web-dom` の `mount.rs` の `attach_change`）。未接続・非対応では view と静止に加えて
/// [`Shown::alt_idle`] も見る。見ないと、スライダーを動かしても次の rAF で反映を省き、玉が動かない（#1690）。
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn can_skip(shown: &Shown, frame: &Frame) -> bool {
    match frame {
        Frame::Connected { x, y, pressed } => {
            shown.view == GamepadView::Connected
                && shown.at_rest
                && &shown.pressed == pressed
                && *x == 0.0
                && *y == 0.0
        }
        Frame::Disconnected => {
            shown.view == GamepadView::DisconnectedAlt && shown.at_rest && shown.alt_idle
        }
        Frame::Unsupported => {
            shown.view == GamepadView::UnsupportedAlt && shown.at_rest && shown.alt_idle
        }
    }
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面 effect が使う、マウントごとの直近表示と直近フレームの時刻。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::Shown;

    thread_local! {
        /// マウント ID ごとの「直近表示内容」。エントリの有無は「このマウントの rAF ループが既に起動済みか」の判定にも使う。
        pub(super) static SHOWN: RefCell<HashMap<u64, Shown>> = RefCell::new(HashMap::new());
        /// マウント ID ごとの直近フレームタイムスタンプ（`DOMHighResTimeStamp`、ms）。dt の実測に使う。
        pub(super) static LAST_TS_MS: RefCell<HashMap<u64, f64>> = RefCell::new(HashMap::new());
    }
}

/// 表示中の内容の写し `SHOWN` を `state` に合わせる。戻り値は記録が既にあったか（rAF ループが起動済みか）。
///
/// effect とその場の反映の両方から呼ぶ（その場の反映は effect を呼ばないため、ここで書かないと写しが最後の全再構築の
/// 時点で止まり、スティックを戻した直後に `can_skip` が反映を省いて玉が途中で止まる、#844）。
#[cfg(target_arch = "wasm32")]
fn record_shown(mount_id: u64, state: &GamepadShowState) -> bool {
    web_screen::SHOWN.with(|cell| {
        cell.borrow_mut()
            .insert(mount_id, Shown::of(state))
            .is_some()
    })
}

/// `mount_id` の直前フレームからの経過秒数を `requestAnimationFrame` のタイムスタンプ（ms）で実測し、`[0.0, MAX_DT]` へ
/// クランプして返す（native の `measure_dt` と同じ役割）。
#[cfg(target_arch = "wasm32")]
fn measure_dt_web(mount_id: u64, ts_ms: f64) -> f32 {
    web_screen::LAST_TS_MS.with(|cell| {
        let mut map = cell.borrow_mut();
        let dt = match map.get(&mount_id) {
            Some(prev) => (((ts_ms - prev) / 1000.0) as f32).clamp(0.0, MAX_DT),
            None => DEFAULT_DT,
        };
        map.insert(mount_id, ts_ms);
        dt
    })
}

/// 1 フレームぶんの処理: 読み取り → 適用要否判定 → 必要なら適用。戻り値は「次フレームも再スケジュールするか」
/// （`false` は永続的な非対応 `Unsupported("gamepad")` のときのみ。それ以外は接続・切断・差し替えを次フレームで検知し続ける）。
#[cfg(target_arch = "wasm32")]
fn run_tick_web(
    mount_id: u64,
    applier: &fandhe_platform_web::Applier<GamepadShowState>,
    ts_ms: f64,
) -> bool {
    let dt = measure_dt_web(mount_id, ts_ms);
    let read = crate::web::WebGamepad.read();
    let persistent_unsupported = matches!(&read, Err(GamepadError::Unsupported(payload)) if *payload == crate::web::UNSUPPORTED_PLATFORM);
    let frame = frame_from_read(read);
    let shown = web_screen::SHOWN.with(|cell| cell.borrow().get(&mount_id).cloned());
    if let Some(shown) = shown
        && !can_skip(&shown, &frame)
    {
        // 全再構築するとスライダー・チェックボックスの操作が途切れるため、文と盤面だけを書き換える（#844）。
        // 写しは成否より先に書く（`false` で全再構築へ倒れたときは effect が同じ値を書き直すだけ）。
        let patcher = applier.clone();
        applier.apply_in_place(
            move |state| match frame {
                Frame::Connected { x, y, pressed } => apply_connected(state, x, y, pressed, dt),
                Frame::Disconnected => apply_disconnected(state, dt),
                Frame::Unsupported => apply_unsupported(state, dt),
            },
            move |root, s| {
                record_shown(mount_id, s);
                fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                    && patcher.patch_canvases(root, s)
            },
        );
    }
    !persistent_unsupported
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。[`Shown`] を常に最新の表示内容へ
/// 更新しつつ、このマウントの rAF ループが未起動なら 1 度だけ起動する（以後は `requestAnimationFrame` が駆動する）。
#[cfg(target_arch = "wasm32")]
pub fn gamepad_show_effect(
    state: &GamepadShowState,
    applier: &fandhe_platform_web::Applier<GamepadShowState>,
) {
    let mount_id = applier.mount_id();
    if record_shown(mount_id, state) {
        return;
    }
    let applier = applier.clone();
    crate::web::start_raf_loop(move |ts_ms| run_tick_web(mount_id, &applier, ts_ms));
}

// native の `drive` と DOM 出力の判定（`frame_from_read`・`can_skip`）のテスト。
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::{BUTTON_A, DummyGamepad, GamepadSnapshot};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<GamepadShowState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<GamepadShowState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    #[test]
    fn resolve_frame_uses_real_stick_and_ignores_alt_when_connected() {
        let gamepad = DummyGamepad::new();
        gamepad.set(GamepadSnapshot {
            left_stick: (0.5, -0.5),
            right_stick: (0.0, 0.0),
            left_trigger: 0.0,
            right_trigger: 0.0,
            buttons: BUTTON_A,
        });
        let mut state = GamepadShowState::default();
        state.alt_x = 0.9;
        state.alt_y = 0.9;

        let (view, x, y, pressed) = resolve_frame(&state, &gamepad);
        assert_eq!(view, GamepadView::Connected);
        assert_eq!((x, y), (0.5, -0.5));
        assert_eq!(pressed, "A");
    }

    #[test]
    fn resolve_frame_falls_back_to_alt_when_disconnected() {
        let gamepad = DummyGamepad::new();
        let mut state = GamepadShowState::default();
        state.alt_x = 0.3;
        state.alt_y = -0.3;
        state.alt_button = true;

        let (view, x, y, pressed) = resolve_frame(&state, &gamepad);
        assert_eq!(view, GamepadView::DisconnectedAlt);
        assert_eq!((x, y), (0.3, -0.3));
        assert_eq!(pressed, "代替ボタン");
    }

    #[test]
    fn resolve_frame_falls_back_to_alt_when_unsupported() {
        struct Unsupported;
        impl Gamepad for Unsupported {
            fn read(&self) -> Result<Option<GamepadSnapshot>, GamepadError> {
                Err(GamepadError::Unsupported("gamepad"))
            }
        }
        let state = GamepadShowState::default();
        let (view, _, _, _) = resolve_frame(&state, &Unsupported);
        assert_eq!(view, GamepadView::UnsupportedAlt);
    }

    #[test]
    fn drive_applies_connected_frame_when_stick_moved() {
        let gamepad = DummyGamepad::new();
        gamepad.set(GamepadSnapshot {
            left_stick: (1.0, 0.0),
            right_stick: (0.0, 0.0),
            left_trigger: 0.0,
            right_trigger: 0.0,
            buttons: 0,
        });
        let (sender, rx) = sender_with_channel();
        let state = GamepadShowState::default();

        drive(&state, &sender, &gamepad, 1.0 / 60.0);

        let completion = rx.recv().expect("完了が送られる");
        let mut applied = state;
        completion(&mut applied);
        assert_eq!(applied.view, GamepadView::Connected);
    }

    #[test]
    fn drive_skips_send_when_disconnected_alt_input_at_rest() {
        let gamepad = DummyGamepad::new();
        let (sender, rx) = sender_with_channel();
        let state = GamepadShowState::default();

        drive(&state, &sender, &gamepad, 1.0 / 60.0);

        assert!(
            rx.try_recv().is_err(),
            "初期状態は既に DisconnectedAlt かつ静止中"
        );
    }

    #[test]
    fn drive_sends_when_view_transitions_to_connected() {
        let gamepad = DummyGamepad::new();
        gamepad.set(GamepadSnapshot {
            left_stick: (0.0, 0.0),
            right_stick: (0.0, 0.0),
            left_trigger: 0.0,
            right_trigger: 0.0,
            buttons: 0,
        });
        let (sender, rx) = sender_with_channel();
        let state = GamepadShowState::default();

        // スティック入力は 0 だが、接続状態への遷移自体が変化のため送信される。
        drive(&state, &sender, &gamepad, 1.0 / 60.0);

        assert!(rx.try_recv().is_ok());
    }

    /// Issue #934: 接続中から切断された場合、途中切断（`DisconnectedAlt`）へ
    /// 速やかに遷移する（古い値の張り付き対策、モジュール doc「切断後」参照）。
    #[test]
    fn drive_sends_disconnected_when_connected_gamepad_is_removed() {
        let gamepad = DummyGamepad::new();
        gamepad.set(GamepadSnapshot {
            left_stick: (0.5, 0.0),
            right_stick: (0.0, 0.0),
            left_trigger: 0.0,
            right_trigger: 0.0,
            buttons: 0,
        });
        let (sender, rx) = sender_with_channel();
        let state = GamepadShowState::default();

        drive(&state, &sender, &gamepad, 1.0 / 60.0);
        let completion = rx.recv().expect("接続時の完了が送られる");
        let mut applied = state;
        completion(&mut applied);
        assert_eq!(applied.view, GamepadView::Connected);

        gamepad.disconnect();
        drive(&applied, &sender, &gamepad, 1.0 / 60.0);
        let completion = rx.recv().expect("切断時の完了が送られる");
        completion(&mut applied);
        assert_eq!(applied.view, GamepadView::DisconnectedAlt);
    }

    /// Issue #934: `Err(Internal(..))`（読み取り失敗）は `Connected` へ倒さず
    /// 代替入力表示（`DisconnectedAlt`）へ倒す（`resolve_frame` の `Err(_)` 分岐）。
    #[test]
    fn resolve_frame_treats_internal_error_as_disconnected_alt_not_connected() {
        struct FailingGamepad;
        impl Gamepad for FailingGamepad {
            fn read(&self) -> Result<Option<GamepadSnapshot>, GamepadError> {
                Err(GamepadError::Internal("gamepad read"))
            }
        }
        let state = GamepadShowState::default();
        let (view, _, _, _) = resolve_frame(&state, &FailingGamepad);
        assert_ne!(view, GamepadView::Connected);
        assert_eq!(view, GamepadView::DisconnectedAlt);
    }

    // 以下は DOM 出力の判定（#1490 で Web の経路から移した）。
    #[test]
    fn frame_from_read_maps_unsupported_and_internal_and_none() {
        assert_eq!(
            frame_from_read(Err(GamepadError::Unsupported(
                crate::web::UNSUPPORTED_PLATFORM
            ))),
            Frame::Unsupported
        );
        assert_eq!(
            frame_from_read(Err(GamepadError::Unsupported(
                crate::web::UNSUPPORTED_MAPPING
            ))),
            Frame::Unsupported
        );
        assert_eq!(
            frame_from_read(Err(GamepadError::Internal("gamepad read"))),
            Frame::Disconnected
        );
        assert_eq!(frame_from_read(Ok(None)), Frame::Disconnected);
    }

    #[test]
    fn frame_from_read_folds_deadzone_to_zero() {
        let snapshot = GamepadSnapshot {
            left_stick: (0.01, -0.01),
            right_stick: (0.0, 0.0),
            left_trigger: 0.0,
            right_trigger: 0.0,
            buttons: 0,
        };
        match frame_from_read(Ok(Some(snapshot))) {
            Frame::Connected { x, y, .. } => {
                assert_eq!(x, 0.0);
                assert_eq!(y, 0.0);
            }
            other => panic!("Connected を期待したが {other:?} だった"),
        }
    }

    #[test]
    fn can_skip_true_for_initial_disconnected_alt_at_rest() {
        let shown = Shown {
            view: GamepadView::DisconnectedAlt,
            pressed: String::new(),
            at_rest: true,
            alt_idle: true,
        };
        assert!(can_skip(&shown, &Frame::Disconnected));
    }

    #[test]
    fn can_skip_false_when_view_transitions() {
        let shown = Shown {
            view: GamepadView::DisconnectedAlt,
            pressed: String::new(),
            at_rest: true,
            alt_idle: true,
        };
        assert!(!can_skip(&shown, &Frame::Unsupported));
    }

    #[test]
    fn can_skip_false_when_pressed_changes() {
        let shown = Shown {
            view: GamepadView::Connected,
            pressed: String::new(),
            at_rest: true,
            alt_idle: true,
        };
        let frame = Frame::Connected {
            x: 0.0,
            y: 0.0,
            pressed: "A".to_string(),
        };
        assert!(!can_skip(&shown, &frame));
    }

    #[test]
    fn can_skip_false_when_stick_non_zero() {
        let shown = Shown {
            view: GamepadView::Connected,
            pressed: String::new(),
            at_rest: true,
            alt_idle: true,
        };
        let frame = Frame::Connected {
            x: 0.5,
            y: 0.0,
            pressed: String::new(),
        };
        assert!(!can_skip(&shown, &frame));
    }

    /// 未接続・非対応で代わりのスライダーを動かす・チェックボックスを切り替えると、次の rAF で反映を省かず、
    /// 玉が動き出し押下中の行が変わる。写しが view と静止だけだと省いてしまう（#1690）。
    #[test]
    fn can_skip_false_when_alt_input_changes_while_disconnected_or_unsupported() {
        use fandhe_core::screens::gamepad_show::{set_alt_button, set_alt_x, set_alt_y};
        for (frame, apply) in [
            (
                Frame::Disconnected,
                apply_disconnected as fn(&mut GamepadShowState, f32),
            ),
            (Frame::Unsupported, apply_unsupported),
        ] {
            let at_rest = || {
                let mut s = GamepadShowState::default();
                apply(&mut s, DEFAULT_DT);
                assert!(can_skip(&Shown::of(&s), &frame));
                s
            };
            let edits: [fn(&mut GamepadShowState); 3] = [
                |s| set_alt_x(s, 1.0),
                |s| set_alt_y(s, -1.0),
                |s| set_alt_button(s, true),
            ];
            for edit in edits {
                let mut s = at_rest();
                edit(&mut s);
                assert!(!can_skip(&Shown::of(&s), &frame), "{frame:?}");
                let before = paragraphs(&s);
                for _ in 0..5 {
                    apply(&mut s, MAX_DT);
                }
                assert_ne!(paragraphs(&s), before, "玉の位置か押下中の行が変わる");
            }
        }
    }

    /// その場の反映でも写し（`Shown`）を今の状態へ合わせていれば、スティックを戻した後も玉が止まるまで反映が続く。
    /// 写しが反映の前（静止）のままだと、戻した直後のフレームを省いて玉が途中で止まる（#844）。
    #[test]
    fn ball_rolls_to_rest_when_shown_follows_in_place_updates() {
        let stick = |x| Frame::Connected {
            x,
            y: 0.0,
            pressed: String::new(),
        };
        let reflect =
            |s: &mut GamepadShowState, x| apply_connected(s, x, 0.0, String::new(), DEFAULT_DT);
        let mut s = GamepadShowState::default();
        reflect(&mut s, 0.0);
        let stale = Shown::of(&s);
        let mut shown = stale.clone();
        for _ in 0..10 {
            assert!(!can_skip(&shown, &stick(1.0)));
            reflect(&mut s, 1.0);
            shown = Shown::of(&s);
        }
        assert!(!is_at_rest(&s));
        assert!(
            can_skip(&stale, &stick(0.0)),
            "写しが古いと戻した直後に省く"
        );
        let mut frames = 0;
        while !can_skip(&shown, &stick(0.0)) {
            reflect(&mut s, 0.0);
            shown = Shown::of(&s);
            frames += 1;
            assert!(frames < 10_000, "玉が止まらない");
        }
        assert!(frames > 0 && is_at_rest(&s));
    }

    /// 玉の反映を `p` と盤面の書き換えだけで済ませても、全再構築と同じ文になる（#844）。接続・未接続・非対応の
    /// 切り替えでも文の行の数は変わらない（盤面は `fandhe-web-dom` が全再構築と同じ変換で描き直す）。
    #[test]
    fn ball_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::gamepad_show::current_screen;
        let mut s = GamepadShowState::default();
        let before = render_headless(&current_screen(&s), &s);
        for f in [
            Frame::Connected {
                x: 1.0,
                y: -0.5,
                pressed: "A".to_string(),
            },
            Frame::Unsupported,
            Frame::Disconnected,
        ] {
            match f {
                Frame::Connected { x, y, pressed } => apply_connected(&mut s, x, y, pressed, 0.1),
                Frame::Disconnected => apply_disconnected(&mut s, 0.1),
                Frame::Unsupported => apply_unsupported(&mut s, 0.1),
            }
            // 見出し（0 行目）の後ろの文の行が、文書順に `paragraphs(s)` と一致する。
            let mut patched = vec![before[0].clone()];
            patched.extend(paragraphs(&s));
            assert_eq!(render_headless(&current_screen(&s), &s), patched);
        }
    }

    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる（#1490）。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Box::new(crate::web::", "WebGamepad)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }
}

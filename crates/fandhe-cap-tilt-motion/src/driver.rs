//! Phase 10（親 #827）型サンプル「傾きで玉が転がる」（Issue #830）の effect ドライバ。
//! `fandhe_core::screens::tilt_ball::{TiltBallState, step}`（端末依存ゼロ）へ、
//! `crate::contract::Motion` から読んだ傾き値と実測 `dt` を渡して毎フレーム
//! 物理を進める（`fandhe-gallery` の `screens/registry.rs` の `effect` 区画から `fn(&S,
//! &CompletionSender<S>)` として呼ばれる契約、`app::EffectFn` 参照）。
//!
//! # デスクトップのスライダー代替と実機センサ（#831/#832）の関係
//!
//! `motion_store` が返す `DummyMotion` はプロセス内で 1 個だけ共有する（`OnceLock`）。
//! デスクトップ（macOS/Windows/Linux）は [`drive`] が毎フレーム
//! `motion.set(state.tilt_x, state.tilt_y)` でスライダー値を書き込んでから読み戻す
//! （スライダー UI がセンサの代替として振る舞う、`crate::contract` モジュール doc
//! 参照）。Windows で加速度センサの値が取れるときは、スライダー値の代わりにその値を書き込む（#1675）。iOS（#832）は [`drive`] が毎フレーム `crate::ios::IosMotion` を pull し、
//! 読んだ値を `motion_store().set(x, y)` へ書き込む（CoreMotion に push
//! コールバックを持たせず、既存の読み出し経路（`Motion::tilt()` 経由）をそのまま
//! 流用できる設計、`ios.rs` のモジュール doc 参照）。Android（#831）は
//! 実センサの push コールバックから直接 `motion_store().set(x, y)` を呼ぶ想定
//! （`set` 呼び出し自体はデスクトップ/iOS 側の pull・Android の push で行い、
//! 実機では [`drive`] のデスクトップ分岐が上書きしないようにする）。
//!
//! デスクトップの公開入口 [`platform_tilt_motion`] は共有の `DummyMotion` を返さず、Windows は `WindowsMotion`、
//! macOS・Linux は `UnsupportedMotion` を返す（#1467・#1675）。
//! スライダー値は画面カタログの確認用で、センサの値ではないため、利用者のアプリへ傾きの成功として届けない。
//! Android の公開入口は `crate::android::AndroidMotion`（同じ共有の値に、センサの有無と値の到着を重ねる）を返す。
//! 共有の値をそのまま返す公開関数 [`shared_motion`] は非推奨（センサの有無・値の未着を区別できないため、#1467）。
//!
//! # Web（wasm32）
//!
//! [`platform_tilt_motion`] は `crate::web::WebMotion`（ページに 1 本の `deviceorientation` の購読）を返す。
//! DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面は wasm32 版の `tilt_ball_effect`（`Applier` 版）が
//! マウントごとに rAF ループを起こし、毎フレーム `WebMotion` を読んで [`step`] を進める（dt は rAF のタイムスタンプで測る）。
//! native の [`drive`] / `tilt_ball_effect` は `Instant` を使うため wasm32 から外す。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use crate::contract::{DummyMotion, Motion};
#[cfg(any(target_arch = "wasm32", target_os = "windows", test))]
use crate::error::TiltMotionError;
#[cfg(any(target_arch = "wasm32", test))]
use fandhe_core::screens::tilt_ball::SensorStatus;
use fandhe_core::screens::tilt_ball::{TiltBallState, is_at_rest, step};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 1 フレームで進める時間の上限（`fandhe_core::screens::tilt_ball::step` と同じ値。
/// ProMotion 120Hz・バックグラウンド復帰の飛び対策）。
const MAX_DT: f32 = 0.1;
/// `LAST_TICK` が未初期化（起動直後の 1 フレーム目）のときに使う既定 dt（60fps 相当）。
const DEFAULT_DT: f32 = 1.0 / 60.0;

/// 「傾き無し」とみなす閾値（重力ベクトル成分の絶対値、約 1 度相当）。
/// 実センサ（iOS `CMMotionManager` の `gravity`）は水平静置でも厳密な `0.0` を
/// 返さず微小ノイズが乗るため、`== 0.0` の等値比較では静止判定がほぼ成立しない
/// （Cursor Bugbot 指摘 Medium、PR #844: 毎フレーム完了送信が続き `request_repaint`
/// が止まらない）。閾値以下をノイズとして無視することで、デスクトップのスライダー
/// 入力（厳密な `0.0` を作れる）・実センサ双方で同じ静止判定を成立させる。
const TILT_EPSILON: f32 = 0.02;

/// iOS と Windows（pull 方式、モジュール doc 参照）で静止判定によりガードした後、次に
/// センサを pull し直すまでの間隔。
///
/// どちらのセンサ実装も push コールバックを持たないため、ここで再描画予約を
/// 切ると次にセンサ値を読みに来る機会が無くなり、静止後に端末を傾けても
/// `update` が呼ばれなくなる（codex-review 指摘 P1、PR #844）。無条件に
/// 60fps で pull し続けると静止判定を入れた意味（Issue #830 実装計画 §2(d)）が
/// 薄れるため、この間隔での定期 pull に妥協する。
/// ponytail: 固定間隔のポーリング。取りこぼし（最大 `IDLE_POLL_INTERVAL` 分の
/// 反応遅延）が要件上問題になった場合は、加速度の変化量をトリガーに即時
/// 再描画する等の設計に上げる。
#[cfg(any(
    target_os = "ios",
    target_os = "windows",
    all(test, not(target_arch = "wasm32"))
))]
const IDLE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// Windows でセンサが取れない・OS の呼び出しに失敗したときに、読み直すまでの間隔
/// （Connected Standby の間も「無い」と返るため、読み直しは止めない）。
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
const FAILED_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// プロセス内で共有する `DummyMotion`（デスクトップのスライダー代替・#831/#832 の
/// push 先、モジュール doc 参照）。
static MOTION: OnceLock<DummyMotion> = OnceLock::new();

/// 端末の傾きを `Motion` として返す入口。画面の状態型に依存しないため、フレームワークの外のアプリも使える。
/// iOS は `CMMotionManager` を直接 pull する実装（値が届くまでは `NoReading`。[`crate::Motion`] の doc の「iOS」節）、Android は Java からの push が書き込む共有の値を読む `AndroidMotion`
/// （センサが無い端末は `Unsupported("motion")`、値が届くまでは `NoReading`。[`crate::Motion`] の doc の「Android」節）、wasm32 は `crate::web::WebMotion`（`deviceorientation` を読む。返す値の契約は
/// [`crate::Motion`] の doc の「Web（wasm32）」節）、Windows は加速度センサを直接 pull する `WindowsMotion`
/// （センサが無い端末は `Unsupported("motion")`。同「Windows」節）。それ以外（macOS・Linux）は常に `Unsupported("motion")` を返す
/// `UnsupportedMotion`（画面のスライダーが書く共有の値を傾きの成功として返さない、#1467）。
pub fn platform_tilt_motion() -> Box<dyn Motion> {
    // iOS は画面の effect を経由しなくても測れるよう、実センサを直接 pull する実装を返す
    // （共有値は effect ドライバだけが書くため、返しても初期値のままになる）。
    #[cfg(target_os = "ios")]
    return Box::new(crate::ios::IosMotion);
    #[cfg(target_arch = "wasm32")]
    return Box::new(crate::web::WebMotion);
    #[cfg(target_os = "android")]
    return Box::new(crate::android::AndroidMotion);
    #[cfg(target_os = "windows")]
    return Box::new(crate::windows::WindowsMotion);
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    Box::new(crate::contract::UnsupportedMotion)
}

/// 共有 `DummyMotion` への参照を返す（画面の effect と Android の push が書き込む先）。デスクトップではスライダー値で、
/// センサの値ではない。
pub(crate) fn motion_store() -> &'static DummyMotion {
    MOTION.get_or_init(DummyMotion::new)
}

/// 共有 `DummyMotion` への参照を返す（画面カタログの effect と Android の push が書き込む先）。
#[deprecated(
    note = "センサの値ではない値（デスクトップは画面のスライダー）を返し、Android でもセンサが無い・値が届く前に \
            (0, 0) を成功で返す（#1467）。傾きは `platform_tilt_motion()` を使う。次の版で消す"
)]
pub fn shared_motion() -> &'static DummyMotion {
    motion_store()
}

/// `SensorManager.GRAVITY_EARTH`（Android）と同値の標準重力加速度（m/s^2）。
/// [`gravity_to_tilt`] が重力ベクトルを `-1.0..=1.0` の傾き値へ正規化する除数として使う。
/// 実呼び出し元（`src/android.rs` の JNI エクスポートと `src/windows.rs`）は Android・Windows だけに
/// 存在するため、他ターゲットでは `#[cfg(test)]` のユニットテストのみが参照する
/// （dead_code 誤検知を避けるため `cfg_attr` で許可する）。
#[cfg_attr(
    not(any(target_os = "android", target_os = "windows")),
    allow(dead_code)
)]
pub(crate) const GRAVITY_EARTH: f32 = 9.80665;

/// Android の重力センサ値（`TYPE_GRAVITY`、無ければ `TYPE_ACCELEROMETER`）を画面座標の
/// 傾き `(tilt_x, tilt_y)` へ写像する純関数（Issue #831）。`src/android.rs` の JNI
/// エクスポートから呼ばれ、ホストの `cargo test` で検証できるようロジックをここへ
/// 切り出している。
///
/// 入力 `(gx, gy)` はセンサ座標系（x 右・y 上、静止時の重力ベクトルは「空の方向」を向く。
/// 例: 水平置きで z 成分が正）。`rotation` は `Surface.ROTATION_*`（0=0°/1=90°/2=180°/
/// 3=270°、画面の回転方向）で、センサ軸を現在の画面向きへ合わせるために使う。
///
/// 出力は `fandhe_core::screens::tilt_ball` の契約（左上原点・x 右/y 下が正、
/// `tilt.0 > 0` で右、`tilt.1 > 0` で下へ加速）に従う。未知の `rotation` 値は
/// 回転なし（`Surface.ROTATION_0`）と同じ写像へフォールバックする（fail-safe。
/// OS から想定外の値が来ても panic・未定義動作にしない、security.md A03 準拠）。
#[cfg_attr(
    not(any(target_os = "android", target_os = "windows")),
    allow(dead_code)
)]
pub(crate) fn gravity_to_tilt(gx: f32, gy: f32, rotation: i32) -> (f32, f32) {
    // 画面基準（右方向, 上方向）成分へ写像する。回転した分だけセンサ軸を逆回転させる。
    let (sx, sy) = match rotation {
        1 => (-gy, gx),
        2 => (-gx, -gy),
        3 => (gy, -gx),
        _ => (gx, gy),
    };
    (-sx / GRAVITY_EARTH, sy / GRAVITY_EARTH)
}

/// 直近の `tilt_ball_effect` 呼び出し時刻（dt 実測用）。
#[cfg(not(target_arch = "wasm32"))]
static LAST_TICK: Mutex<Option<Instant>> = Mutex::new(None);

/// 傾き 0 かつ静止中に完了送信をスキップしてよいかを判定する純関数（`drive` から
/// プラットフォーム cfg 抜きでテストできるよう切り出す）。
///
/// 「実測した傾き `(x, y)` が [`TILT_EPSILON`] 以下」「玉の速度が [`is_at_rest`]」に
/// 加え、「表示用の `state.tilt_x`/`tilt_y` も既に [`TILT_EPSILON`] 以下まで収束済み」
/// の 3 条件がすべて揃ったときのみスキップする。表示値が収束する前（端末を傾けてから
/// 水平へ戻した直後）にスキップすると、`state.tilt_x`/`tilt_y` が最後に傾けた値の
/// まま更新されずステータス・スライダーが水平を示さない（人間レビュアー指摘 P2、PR
/// #844）。収束するまでは `false` を返し、通常経路の完了送信で表示値を更新させる。
#[cfg(not(target_arch = "wasm32"))]
fn can_skip_send(state: &TiltBallState, x: f32, y: f32) -> bool {
    x.abs() <= TILT_EPSILON
        && y.abs() <= TILT_EPSILON
        && is_at_rest(state)
        && state.tilt_x.abs() <= TILT_EPSILON
        && state.tilt_y.abs() <= TILT_EPSILON
}

/// 送信を省いた後、次にセンサを読み直すまでの間隔。どの結果でも読み直しは止めない（[`Motion`] の doc の「Windows」節）。
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
fn idle_poll_interval(read: &Result<(f32, f32), TiltMotionError>) -> std::time::Duration {
    match read {
        Ok(_) | Err(TiltMotionError::NoReading) => IDLE_POLL_INTERVAL,
        Err(TiltMotionError::Unsupported(_) | TiltMotionError::Internal(_)) => FAILED_POLL_INTERVAL,
    }
}

/// 前回呼び出しからの経過秒数を実測し、`[0.0, MAX_DT]` へクランプして返す。
/// 初回呼び出し（`LAST_TICK` が `None`）は [`DEFAULT_DT`] を使う。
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

/// `motion` から傾きを読み、静止 + 傾き 0 でなければ [`step`] を適用する完了を送る。
///
/// デスクトップのみ、読み出し前に `state.tilt_x`/`tilt_y`（スライダー入力値）を
/// `motion` へ書き込む（モジュール doc 参照。Android/iOS と、値が取れた Windows は実センサ値を上書きしない）。
/// `Motion::tilt()` が `Err` を返す（未対応プラットフォーム）場合は何もしない。
/// 傾きが [`TILT_EPSILON`] 以下（実センサのノイズをノイズとして無視するための
/// 閾値、PR #844 是正）かつ玉が静止中は送信をスキップし、egui をスリープさせる
/// （`CompletionSender::send` が毎回 `request_repaint` を呼ぶため、無条件送信だと
/// 静止中も毎フレーム描画が回り続けてしまう、Issue #830 実装計画 §2(d)）。iOS と
/// Windows は、このスキップ中も定期的に起こし直し、次のセンササンプルを取りこぼさない
/// ようにする（間隔は `IDLE_POLL_INTERVAL`。Windows は `idle_poll_interval` が読み取りの結果で決める）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &TiltBallState,
    sender: &CompletionSender<TiltBallState>,
    motion: &DummyMotion,
    dt: f32,
) {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    motion.set(state.tilt_x, state.tilt_y);

    // iOS は実センサを pull し、共有状態（`motion`）へ書き込んでから下記で
    // 読み戻す（モジュール doc 参照）。`IosMotion::tilt()` が `Err` を返す
    // （device motion 非対応・最初の値の前・背景との行き来の直後、#1678）場合は共有状態を書き換えず、
    // 直前の値（最初は `(0.0, 0.0)` の初期値）のまま扱う。
    #[cfg(target_os = "ios")]
    if let Ok((x, y)) = crate::ios::IosMotion.tilt() {
        motion.set(x, y);
    }

    // Windows は加速度センサの値があればスライダー値の代わりに使う（取れないときはスライダーのまま）。
    #[cfg(target_os = "windows")]
    let sensor = crate::windows::WindowsMotion.tilt();
    #[cfg(target_os = "windows")]
    if let Ok((x, y)) = sensor {
        motion.set(x, y);
    }

    let (x, y) = match motion.tilt() {
        Ok(tilt) => tilt,
        Err(_) => return,
    };

    if can_skip_send(state, x, y) {
        // iOS と Windows: 定期的に起こして pull し直す（IDLE_POLL_INTERVAL のコメント参照）。
        // Android/それ以外のデスクトップは push（#831 実装後）・次回入力で再度呼ばれる想定のため不要。
        #[cfg(target_os = "ios")]
        sender.request_repaint_after(IDLE_POLL_INTERVAL);
        #[cfg(target_os = "windows")]
        sender.request_repaint_after(idle_poll_interval(&sensor));
        return;
    }

    // 物理更新へ渡す入力は [`TILT_EPSILON`] 以下をゼロ扱いにする（表示用の
    // `state.tilt_x`/`tilt_y` は実測値 x/y をそのまま使う）。閾値が送信スキップの
    // 判定にしか使われないと、玉が動いている間は閾値内のノイズがそのまま
    // `step` の入力になり続け、水平に置いても玉が止まりきらない
    // （codex-review 指摘 P2、PR #844）。
    let phys_x = if x.abs() <= TILT_EPSILON { 0.0 } else { x };
    let phys_y = if y.abs() <= TILT_EPSILON { 0.0 } else { y };

    // 受信側（ProxyApp）がドロップ済み（アプリ終了中）の送信失敗は無視してよい
    // （coding-rust.md: panic を API 契約にしない、`fandhe-cap-http-get` の driver と同じ判断）。
    let _ = sender.send(Box::new(move |s: &mut TiltBallState| {
        s.tilt_x = x;
        s.tilt_y = y;
        step(s, (phys_x, phys_y), dt);
    }));
}

/// `registry.rs` の `effect` 区画から `tilt_ball` 画面用に配線される effect ドライバ。
/// wasm32 では同名の関数（`Applier` 版）を下に別に定義する。
#[cfg(not(target_arch = "wasm32"))]
pub fn tilt_ball_effect(state: &TiltBallState, sender: &CompletionSender<TiltBallState>) {
    let dt = measure_dt();
    drive(state, sender, motion_store(), dt);
}

/// DOM 出力の画面が直近に表示している内容（変化が無ければ適用を省くためだけに使う）。
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shown {
    sensor: SensorStatus,
    tilt_x: f32,
    tilt_y: f32,
    at_rest: bool,
}

#[cfg(any(target_arch = "wasm32", test))]
impl Shown {
    fn from_state(state: &TiltBallState) -> Self {
        Self {
            sensor: state.sensor,
            tilt_x: state.tilt_x,
            tilt_y: state.tilt_y,
            at_rest: is_at_rest(state),
        }
    }
}

/// DOM 出力の画面の `p`（傾きと玉の位置の 1 行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &TiltBallState) -> Vec<String> {
    vec![fandhe_core::screens::tilt_ball::status_text(s)]
}

/// `tilt` の結果を画面の表示状態へ写す。値は `Live`、未受信（`NoReading`）は `Waiting`、それ以外は `Unavailable`
/// （0 の傾きを成功として出さない）。
#[cfg(any(target_arch = "wasm32", test))]
fn sensor_of(read: &Result<(f32, f32), TiltMotionError>) -> SensorStatus {
    match read {
        Ok(_) => SensorStatus::Live,
        Err(TiltMotionError::NoReading) => SensorStatus::Waiting,
        Err(_) => SensorStatus::Unavailable,
    }
}

/// `read` を適用せず省いてよいか（native の `can_skip_send` と同じ考え方）。
#[cfg(any(target_arch = "wasm32", test))]
fn can_skip_web(shown: &Shown, read: &Result<(f32, f32), TiltMotionError>) -> bool {
    match read {
        Ok((x, y)) => {
            shown.sensor == SensorStatus::Live
                && x.abs() <= TILT_EPSILON
                && y.abs() <= TILT_EPSILON
                && shown.at_rest
                && shown.tilt_x.abs() <= TILT_EPSILON
                && shown.tilt_y.abs() <= TILT_EPSILON
        }
        Err(_) => shown.sensor == sensor_of(read),
    }
}

/// 読んだ結果を状態へ反映する（`Live` のときだけ物理を進める）。
#[cfg(any(target_arch = "wasm32", test))]
fn apply_read(s: &mut TiltBallState, read: Result<(f32, f32), TiltMotionError>, dt: f32) {
    s.sensor = sensor_of(&read);
    if let Ok((x, y)) = read {
        s.tilt_x = x;
        s.tilt_y = y;
        let phys_x = if x.abs() <= TILT_EPSILON { 0.0 } else { x };
        let phys_y = if y.abs() <= TILT_EPSILON { 0.0 } else { y };
        step(s, (phys_x, phys_y), dt);
    }
}

#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::Shown;

    thread_local! {
        /// マウント ID ごとの直近表示内容。エントリの有無は「このマウントの rAF ループが起動済みか」の判定にも使う。
        pub(super) static SHOWN: RefCell<HashMap<u64, Shown>> = RefCell::new(HashMap::new());
        /// マウント ID ごとの直近フレームのタイムスタンプ（`DOMHighResTimeStamp`、ms）。dt の実測に使う。
        pub(super) static LAST_TS_MS: RefCell<HashMap<u64, f64>> = RefCell::new(HashMap::new());
    }
}

/// 表示中の内容の写し `SHOWN` を `state` に合わせる。戻り値は記録が既にあったか（rAF ループが起動済みか）。
///
/// effect とその場の反映の両方から呼ぶ（その場の反映は effect を呼ばないため、ここで書かないと写しが最後の全再構築の
/// 時点で止まり、傾きを戻した直後に `can_skip_web` が反映を省いて玉が途中で止まる、#844）。
#[cfg(target_arch = "wasm32")]
fn record_shown(mount_id: u64, state: &TiltBallState) -> bool {
    web_screen::SHOWN.with(|cell| {
        cell.borrow_mut()
            .insert(mount_id, Shown::from_state(state))
            .is_some()
    })
}

/// root 配下のスライダー（傾き X・Y）の値を `values` で書き換える。数が違えば何も書かずに `false`（#844）。
#[cfg(target_arch = "wasm32")]
fn patch_sliders(root: &web_sys::Element, values: [f32; 2]) -> bool {
    use wasm_bindgen::JsCast;
    let Ok(inputs) = root.query_selector_all("input[type=range]") else {
        return false;
    };
    if inputs.length() as usize != values.len() {
        return false;
    }
    values.iter().enumerate().all(|(i, v)| {
        inputs
            .item(i as u32)
            .and_then(|n| n.dyn_into::<web_sys::HtmlInputElement>().ok())
            .map(|input| input.set_value(&v.to_string()))
            .is_some()
    })
}

/// 1 フレームぶんの処理。戻り値は「次フレームも続けるか」（マウントが破棄されたら止めて記録を消す）。
#[cfg(target_arch = "wasm32")]
fn run_tick_web(
    mount_id: u64,
    applier: &fandhe_platform_web::Applier<TiltBallState>,
    ts_ms: f64,
) -> bool {
    if !fandhe_platform_web::is_live(mount_id) {
        web_screen::SHOWN.with(|c| c.borrow_mut().remove(&mount_id));
        web_screen::LAST_TS_MS.with(|c| c.borrow_mut().remove(&mount_id));
        return false;
    }
    let dt = web_screen::LAST_TS_MS.with(|cell| {
        let prev = cell.borrow_mut().insert(mount_id, ts_ms);
        prev.map_or(DEFAULT_DT, |p| {
            (((ts_ms - p) / 1000.0) as f32).clamp(0.0, MAX_DT)
        })
    });
    let read = crate::web::WebMotion.tilt();
    let shown = web_screen::SHOWN.with(|cell| cell.borrow().get(&mount_id).copied());
    if let Some(shown) = shown
        && !can_skip_web(&shown, &read)
    {
        // 全再構築するとスライダーの操作が途切れるため、文・スライダーの値・盤面だけを書き換える（#844）。
        // 写しは成否より先に書く（`false` で全再構築へ倒れたときは effect が同じ値を書き直すだけ）。
        let patcher = applier.clone();
        applier.apply_in_place(
            move |s| apply_read(s, read, dt),
            move |root, s| {
                use fandhe_core::screens::tilt_ball::{get_tilt_x, get_tilt_y};
                record_shown(mount_id, s);
                fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                    && patch_sliders(root, [get_tilt_x(s), get_tilt_y(s)])
                    && patcher.patch_canvases(root, s)
            },
        );
    }
    true
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect。表示内容を記録しつつ、
/// このマウントの rAF ループが未起動なら 1 度だけ起動する（以後は `requestAnimationFrame` が駆動する）。
#[cfg(target_arch = "wasm32")]
pub fn tilt_ball_effect(
    state: &TiltBallState,
    applier: &fandhe_platform_web::Applier<TiltBallState>,
) {
    let mount_id = applier.mount_id();
    if record_shown(mount_id, state) {
        return;
    }
    // 最初の読み出しで購読を始め、3 秒の期限を数え始める。
    let _ = crate::web::WebMotion.tilt();
    let applier = applier.clone();
    crate::web::start_raf_loop(move |ts_ms| run_tick_web(mount_id, &applier, ts_ms));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// wasm32 の dispatch が共有の `DummyMotion`（初期値 `(0, 0)` の嘘の成功）へ落ちず、Web の実装を返すこと（#1456・#1506）。
    /// wasm32 のテストは CI で走らないため、分岐の存在を本ファイルの source で確かめる。
    #[test]
    fn wasm32_dispatch_returns_web_impl() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Box::new(crate::web::", "WebMotion)");
        let at = src.find(needle).expect("wasm32 の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_arch = \"wasm32\")]"), "{cfg}");
    }

    /// Android の dispatch が、共有の `DummyMotion`（センサが無い・値が届く前も `(0, 0)` の成功）をそのまま返さず、
    /// センサの有無と値の到着を重ねる `AndroidMotion` を返すこと（#1467）。Android のテストは CI で走らないため source で確かめる。
    /// `AndroidMotion` の返す値は `contract.rs` の `pushed_state_*` の試験で確かめる。
    #[test]
    fn android_dispatch_returns_android_motion() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Box::new(crate::android::", "AndroidMotion)");
        let at = src.find(needle).expect("Android の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_os = \"android\")]"), "{cfg}");
    }

    /// Windows の dispatch が常に非対応の `UnsupportedMotion` へ落ちず、加速度センサの実装を返すこと（#1675）。
    /// Windows のテストは CI で走らないため source で確かめる。
    #[test]
    fn windows_dispatch_returns_windows_motion() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Box::new(crate::windows::", "WindowsMotion)");
        let at = src.find(needle).expect("Windows の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        assert!(cfg.starts_with("target_os = \"windows\")]"), "{cfg}");
    }

    /// センサの実装が無いデスクトップの公開入口が、画面のスライダーが書いた共有の値を傾きの成功として返さないこと（#1467）。
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "windows")))]
    #[test]
    fn desktop_public_entry_returns_unsupported() {
        motion_store().set(0.5, -0.5);
        assert!(matches!(
            platform_tilt_motion().tilt(),
            Err(TiltMotionError::Unsupported("motion"))
        ));
    }

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: std::time::Duration) {}
    }
    use fandhe_core::screens::tilt_ball::TiltBallState;

    fn sender_with_channel() -> (
        CompletionSender<TiltBallState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<TiltBallState>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    #[test]
    fn drive_is_noop_when_at_rest_and_tilt_is_zero() {
        let motion = DummyMotion::new();
        let (sender, rx) = sender_with_channel();
        let state = TiltBallState::default();

        drive(&state, &sender, &motion, 1.0 / 60.0);

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_is_noop_when_tilt_is_within_noise_epsilon() {
        // 実センサのノイズ相当（`TILT_EPSILON` 以下）は「傾き無し」として扱い、
        // 厳密な `0.0` でなくても静止判定が成立することを確認する
        // （Cursor Bugbot 指摘 Medium、PR #844: 等値比較だと静止判定が成立せず
        // 毎フレーム完了が送られ続けてしまっていた）。
        let motion = DummyMotion::new();
        let (sender, rx) = sender_with_channel();
        let mut state = TiltBallState::default();
        state.tilt_x = TILT_EPSILON;
        state.tilt_y = -TILT_EPSILON;

        drive(&state, &sender, &motion, 1.0 / 60.0);

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn drive_applies_step_when_tilt_exceeds_noise_epsilon() {
        let motion = DummyMotion::new();
        let (sender, rx) = sender_with_channel();
        let mut state = TiltBallState::default();
        state.tilt_x = TILT_EPSILON + 0.01;

        drive(&state, &sender, &motion, 1.0 / 60.0);

        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn can_skip_send_is_false_while_stale_display_has_not_converged() {
        // 端末を傾けてから水平へ戻した直後を模す: 実測 (x, y) は閾値以下・玉は
        // 静止済みだが、表示用の state.tilt_x はまだ以前の傾き値のまま。
        // 収束前にスキップすると水平が表示されない（人間レビュアー指摘 P2、PR #844）。
        let mut state = TiltBallState::default();
        state.tilt_x = 0.5;

        assert!(!can_skip_send(&state, 0.0, 0.0));
    }

    #[test]
    fn can_skip_send_is_true_once_display_has_converged() {
        let state = TiltBallState::default();

        assert!(can_skip_send(&state, 0.0, 0.0));
    }

    #[test]
    fn polling_continues_for_every_result() {
        for (read, millis) in [
            (Ok((0.0, 0.0)), 200),
            (Err(TiltMotionError::NoReading), 200),
            (Err(TiltMotionError::Unsupported("motion")), 2000),
            (Err(TiltMotionError::Internal("motion")), 2000),
        ] {
            assert_eq!(idle_poll_interval(&read).as_millis(), millis, "{read:?}");
        }
    }

    #[test]
    fn drive_applies_step_when_tilted() {
        let motion = DummyMotion::new();
        let (sender, rx) = sender_with_channel();
        // desktop 経路では `drive` 自身が `state.tilt_x`/`tilt_y` を `motion` へ
        // 書き込んでから読み戻す（モジュール doc 参照）ため、傾きは `state` 側に
        // 与える。ここで `motion.set` を先に呼んでも `drive` の書き込みで上書きされ、
        // 傾き 0 のまま static 判定に落ちて完了が送られず `rx.recv()` がハングする
        // （実装検証中に踏んだ回帰、テストは実際の呼び出し順序に合わせておく）。
        let mut state = TiltBallState::default();
        state.tilt_x = 1.0;

        drive(&state, &sender, &motion, 1.0 / 60.0);

        let completion = rx.recv().expect("傾きありなら完了が送られる");
        let before = state.ball_position();
        completion(&mut state);
        assert!(state.ball_position().0 > before.0);
        assert_eq!(state.tilt_x, 1.0);
    }

    #[test]
    fn drive_writes_state_tilt_into_motion_on_desktop() {
        let motion = DummyMotion::new();
        let (sender, rx) = sender_with_channel();
        let mut state = TiltBallState::default();
        state.tilt_x = 0.7;
        state.tilt_y = -0.3;

        drive(&state, &sender, &motion, 1.0 / 60.0);

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        assert_eq!(motion.tilt().unwrap(), (0.7, -0.3));

        // 傾きありのため完了が送られる（読み出しチャンネルを消費しておく）。
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn measure_dt_is_clamped_to_max() {
        // 他テストと static を共有するため厳密な値は問わず、範囲のみ検証する。
        let dt = measure_dt();
        assert!((0.0..=MAX_DT).contains(&dt));
    }

    #[test]
    fn gravity_to_tilt_upright_portrait_tilts_down() {
        // 縦持ちで直立（画面が鉛直）させると重力ベクトルの y 成分が正になり、
        // 玉は画面下（tilt_y > 0）へ落ちる。
        let (tilt_x, tilt_y) = gravity_to_tilt(0.0, GRAVITY_EARTH, 0);
        assert!((tilt_y - 1.0).abs() < 1e-5);
        assert!(tilt_x.abs() < 1e-5);
    }

    #[test]
    fn gravity_to_tilt_right_edge_down_tilts_right() {
        // 右端を下げる（右側が低くなる）とセンサの x 成分が負になり、
        // 玉は画面右（tilt_x > 0）へ転がる。
        let (tilt_x, tilt_y) = gravity_to_tilt(-GRAVITY_EARTH, 0.0, 0);
        assert!((tilt_x - 1.0).abs() < 1e-5);
        assert!(tilt_y.abs() < 1e-5);
    }

    #[test]
    fn gravity_to_tilt_rotation_90_swaps_axes() {
        // 90 度回転時はセンサ軸が入れ替わる。
        let (tilt_x, tilt_y) = gravity_to_tilt(0.0, GRAVITY_EARTH, 1);
        assert!((tilt_x - 1.0).abs() < 1e-5);
        assert!(tilt_y.abs() < 1e-5);
    }

    #[test]
    fn gravity_to_tilt_rotation_180_inverts_both_axes() {
        let (tilt_x, tilt_y) = gravity_to_tilt(0.0, GRAVITY_EARTH, 2);
        assert!((tilt_y - (-1.0)).abs() < 1e-5);
        assert!(tilt_x.abs() < 1e-5);
    }

    #[test]
    fn gravity_to_tilt_rotation_270_swaps_and_inverts() {
        let (tilt_x, tilt_y) = gravity_to_tilt(0.0, GRAVITY_EARTH, 3);
        assert!((tilt_x - (-1.0)).abs() < 1e-5);
        assert!(tilt_y.abs() < 1e-5);
    }

    #[test]
    fn gravity_to_tilt_unknown_rotation_falls_back_to_rotation_0() {
        // 未知の rotation 値（OS からの想定外入力）は回転なしと同じ結果にする
        // fail-safe（§3(b) 表の「その他」分岐）。
        let expected = gravity_to_tilt(1.0, 2.0, 0);
        let actual = gravity_to_tilt(1.0, 2.0, 7);
        assert_eq!(actual, expected);
    }

    #[test]
    fn gravity_to_tilt_out_of_range_input_is_not_clamped_here() {
        // gravity_to_tilt 自体は範囲外値をクランプしない。呼び出し側
        // （`DummyMotion::set`）が NaN 除去・`-1.0..=1.0` クランプを担う
        // （モジュール doc「デスクトップのスライダー代替と実機センサの関係」参照）。
        let (tilt_x, _) = gravity_to_tilt(-3.0 * GRAVITY_EARTH, 0.0, 0);
        assert!(tilt_x > 1.0);
    }

    fn shown(sensor: SensorStatus, tilt_x: f32, tilt_y: f32, at_rest: bool) -> Shown {
        Shown {
            sensor,
            tilt_x,
            tilt_y,
            at_rest,
        }
    }

    #[test]
    fn sensor_of_does_not_turn_failures_into_live() {
        assert_eq!(sensor_of(&Ok((0.0, 0.0))), SensorStatus::Live);
        assert_eq!(
            sensor_of(&Err(TiltMotionError::NoReading)),
            SensorStatus::Waiting
        );
        assert_eq!(
            sensor_of(&Err(TiltMotionError::Unsupported("motion"))),
            SensorStatus::Unavailable
        );
    }

    #[test]
    fn can_skip_web_only_when_display_matches() {
        let waiting = shown(SensorStatus::Waiting, 0.0, 0.0, true);
        assert!(can_skip_web(&waiting, &Err(TiltMotionError::NoReading)));
        assert!(!can_skip_web(&waiting, &Ok((0.0, 0.0))));
        assert!(!can_skip_web(
            &waiting,
            &Err(TiltMotionError::Unsupported("motion"))
        ));
        let live = shown(SensorStatus::Live, 0.01, 0.0, true);
        assert!(can_skip_web(&live, &Ok((0.01, -0.01))));
        // 表示が収束していない・玉が動いている・傾いているときは省かない。
        assert!(!can_skip_web(
            &shown(SensorStatus::Live, 0.5, 0.0, true),
            &Ok((0.0, 0.0))
        ));
        assert!(!can_skip_web(
            &shown(SensorStatus::Live, 0.0, 0.0, false),
            &Ok((0.0, 0.0))
        ));
        assert!(!can_skip_web(&live, &Ok((0.3, 0.0))));
    }

    /// その場の反映でも写し（`Shown`）を今の状態へ合わせていれば、傾きを戻した後も玉が止まるまで反映が続く。
    /// 写しが反映の前（静止）のままだと、戻した直後のフレームを省いて玉が途中で止まる（#844）。
    #[test]
    fn ball_rolls_to_rest_when_shown_follows_in_place_updates() {
        let mut s = TiltBallState::default();
        apply_read(&mut s, Ok((0.0, 0.0)), DEFAULT_DT);
        let stale = Shown::from_state(&s);
        let mut shown = stale;
        for _ in 0..10 {
            assert!(!can_skip_web(&shown, &Ok((1.0, 0.0))));
            apply_read(&mut s, Ok((1.0, 0.0)), DEFAULT_DT);
            shown = Shown::from_state(&s);
        }
        assert!(!is_at_rest(&s));
        let mut frames = 0;
        while !can_skip_web(&shown, &Ok((0.0, 0.0))) {
            apply_read(&mut s, Ok((0.0, 0.0)), DEFAULT_DT);
            shown = Shown::from_state(&s);
            frames += 1;
            assert!(frames < 10_000, "玉が止まらない");
        }
        assert!(frames > 0 && is_at_rest(&s));
        assert!(
            can_skip_web(&stale, &Ok((0.0, 0.0))),
            "写しが古いと戻した直後に省く"
        );
    }

    /// 読み取りの反映を `p` の書き換えだけで済ませても、全再構築と同じ文になる（盤面は `fandhe-web-dom` が全再構築と
    /// 同じ変換で描き直し、スライダーの値は `patch_sliders` が書く、#844）。
    #[test]
    fn read_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::tilt_ball::current_screen;
        let mut s = TiltBallState::default();
        let title = render_headless(&current_screen(&s), &s)[0].clone();
        for read in [
            Err(TiltMotionError::NoReading),
            Ok((0.5, -0.25)),
            Err(TiltMotionError::Unsupported("motion")),
        ] {
            apply_read(&mut s, read, 0.1);
            let mut patched = vec![title.clone()];
            patched.extend(paragraphs(&s));
            assert_eq!(render_headless(&current_screen(&s), &s), patched);
        }
    }

    #[test]
    fn apply_read_moves_ball_only_when_live() {
        let mut s = TiltBallState::default();
        let start = s.ball_position();
        apply_read(&mut s, Err(TiltMotionError::NoReading), 1.0 / 60.0);
        assert_eq!(s.sensor, SensorStatus::Waiting);
        assert_eq!(s.ball_position(), start);
        apply_read(&mut s, Ok((1.0, 0.0)), 1.0 / 60.0);
        assert_eq!(s.sensor, SensorStatus::Live);
        assert_eq!(s.tilt_x, 1.0);
        assert!(s.ball_position().0 > start.0);
    }
}

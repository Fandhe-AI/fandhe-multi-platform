//! 画面向きの取得・固定（Phase 11 の拡充ループ、親 #128、Issue #655、対応表
//! `docs/device/capabilities/screen-orientation.json`）。
//!
//! 扱う範囲は 3 点。現在の向き（縦・横）と角度の読み取り、向きの変化への追従、縦固定・横固定・
//! 解除。上下・左右の向きの選択は OS に任せる。対象は iOS（#656）・Android（#657）・Web（#658）。
//! macOS は `n-a`、Windows は `deferred` のため [`UnsupportedScreenOrientation`] を返す。
//! 本 crate の `driver` が UI スレッドから呼び、読み戻しを画面
//! （`fandhe_core::screens::screen_orientation_show`）へ返す。
//!
//! # 契約
//!
//! - **依頼と完了を分ける**: [`ScreenOrientation::request_lock`] は依頼を出すだけで完了を待たない。
//!   表示は [`ScreenOrientation::read`] の読み戻しで決める（`device-bridge-contracts.md`「6」）
//! - **エラー種別は 2 種だけ**: 非対応 → `Unsupported`（macOS・Windows・iPad の固定・Safari の
//!   lock）、OS 呼び出しの失敗・期限切れ → `Internal`。権限もキャンセル経路も無いので
//!   `PermissionDenied` / `Cancelled` / `InvalidInput` は返さない。結果は成功 / 失敗の二値（同「10」）
//! - **成功の確定条件**: 固定は「実際の向きが固定した種類に入り、OS 側の希望が固定した値になった」
//!   とき。解除は「OS 側の希望が `None` に戻った」とき
//! - **失敗時の扱い**: `request_lock` が `Err` を返したときは、各 OS 実装の責務として OS 側の希望を
//!   変えない。期限（[`CONFIRM_TIMEOUT`]）切れのときは driver が `request_lock(直前の値)` で戻す
//! - **同じ固定の再依頼**は driver が OS を呼ばずに成功にする
//! - **検証**: FFI・JS から来る整数コードは [`parse_reading`] を通す。未知の値は `Internal` で、
//!   成功値にしない
//! - **スレッド**: UI スレッドから同期で呼び、ワーカーは作らない。Android は UI スレッドへの post を
//!   期限付きで待ち、適用の開始と放棄を CAS で排他にして期限後に適用しない（同「3」）。iOS は main
//!   スレッドで扱い、OS コールバック後に `fandhe_runtime::request_repaint` を呼ぶ（同「4」）
//!
//! # OS ごとの目安
//!
//! - iOS: VC の差し替え、`setNeedsUpdateOfSupportedInterfaceOrientations`、`requestGeometryUpdate`、
//!   `effectiveGeometry.interfaceOrientation`。iPad の固定は `Unsupported`（取得のみ）
//! - Android: `setRequestedOrientation`（`SENSOR_PORTRAIT`・`SENSOR_LANDSCAPE`・`UNSPECIFIED`）、
//!   `Display.getRotation` と `Configuration.orientation`（API 30 で分岐）。manifest は変えない
//! - Web: `screen.orientation`。lock の前に全画面へ入り、解除では調停役（下の「Web（wasm32）」）が入れた全画面だけを抜ける。
//!   Safari・デスクトップ Chrome は実行時に `Unsupported`（取得は動く）
//!
//! # 守る範囲と守らない範囲
//!
//! 守るのは（1 プロセス内で）、表示が実際の向きと固定に追従すること、固定できていない状態を
//! 固定中と見せないこと、失敗後に OS 側の希望を残さないこと。
//! 守らない範囲（`AGENTS.md`「端末機能の並行性は守備範囲で判定する」）は、回転アニメーション中の
//! 表示の遅れ、次の読み取りまでの表示の遅れ（最大 [`READ_INTERVAL`] + 1 フレーム）、Activity
//! 再生成での固定の引き継ぎ、背景遷移中の状態、分割画面・マルチウィンドウ・PiP・外部ディスプレイで
//! OS が固定を無視すること、端末の画面回転ロックとの関係、プロセス終了時の後片付け、固定の復元に失敗したまま画面を離れたときの OS の固定の残り
//! （次にこの画面を開いたときに復元を再試行する）。いずれも表示が
//! 一時的に食い違うだけで、データ消失・資源漏れ・嘘の成功には至らない。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1512）の契約。移すまで wasm32 は `Unsupported`。
//! [`ScreenOrientation`] は依頼と読み戻しに分かれているので、Web も同期の `platform_screen_orientation()` の wasm32 分岐で実装を返す
//! （begin / poll は足さない）。Promise の結果は読み戻しにだけ表れ、`request_lock` の `Ok` は依頼を受け付けただけを表す。
//!
//! - `read()`: `screen.orientation` が無い → `Err(Unsupported)`。`type`・`angle` と固定の記録を整数コードにして [`parse_reading`] に通す
//!   （未知の値は `Err(Internal)`）。Web には現在の固定を読む API が無いため、`lock` は「固定の記録があり、全画面である」ときだけ
//!   `Some`（全画面を抜けるとブラウザが固定を解くので、古い記録を返し続けない）。読むだけで、下の調停役の状態を変えない
//! - `can_lock()`: `screen.orientation.lock`・`document.fullscreenEnabled`・`documentElement.requestFullscreen` がそろい、
//!   `lock()` が `NotSupportedError` で拒まれたことがないとき真（Safari・デスクトップ Chrome は偽になり、取得は動く）
//! - `request_lock(t)`: 固定で `can_lock()` が偽、解除で `unlock` が無い → `Err(Unsupported)`。それ以外は調停役へ `submit(公開入口, t)`
//!   を出し、受け付けられたら `Ok`、受付が同期に失敗したら `Err(Internal)`（希望は変えない）。受付の結果は捨て、呼び出し側は読み戻しで
//!   確かめる（期限切れの巻き戻しは調停役が行う。本 crate の `driver` の `request_lock(直前の値)` も 1 つの受付として扱う）
//!
//! ## 調停役
//!
//! 固定と全画面はブラウザの中で document に 1 つしかない。そこで `web.rs` に document で 1 つの調停役を置き、公開入口と DOM 出力の
//! 画面（`screen_orientation_show`。マウントごと）の依頼をすべて `submit(入口, 希望)` に通す。入口は状態を持たず、受付番号で結果を
//! 待つだけにする（入口ごとに世代・保留・巻き戻し・全画面の印を持つと、ほかの入口の `lock()` / `unlock()` を見ずに記録を書いたり
//! 巻き戻したりするため）。
//!
//! - **調停役だけが書くもの**: 入口と `read()` は読むだけ
//!   - 固定の記録: 期限内に resolve した `lock(t)` で `t` にする（受付が置き換えられた後でも、ブラウザの事実なので書く）。
//!     `unlock()` を呼んだとき、全画面でなくなったと通知で分かったときに消す。期限の後に届いた結果は書かない
//!   - 全画面の印（今の全画面を調停役の `requestFullscreen()` が入れたか）: その resolve の時点で全画面なら立てる（期限の後でも立てる）。
//!     全画面でなくなったと通知で分かったとき（操作中でも）と、調停役が `exitFullscreen()` を呼んだときに倒す
//!   - 目標: 最後に受け付けた希望。失敗・期限切れの巻き戻しの後は、最後に戻した先（未固定まで戻したら未固定）
//!   - 持ち主: 固定の記録に付ける入口（公開入口か、マウントの id）。記録と同時に書き、同時に消す（`lock(t)` ならその操作の受付の入口、
//!     巻き戻しの `lock(before)` なら `before` と一緒に控えた持ち主。入口が解放済みのマウントなら解放済みで書く）。最後の受付とは別に持ち、
//!     戻した向きと持ち主がずれないようにする
//! - **順番（最後の希望が勝つ）**: ブラウザへの操作は一度に 1 つ。操作はどれも、始めてから [`CONFIRM_TIMEOUT`] の期限を持つ
//!   （`performance.now()` と `setTimeout` で測る）
//!   - 固定: 全画面でなければ `requestFullscreen()`、全画面に入ってから `lock(t)`、実際の向きが `t` に入るまで（resolve の時点か `change` で判定）
//!   - 解除: `unlock()` を呼んで記録を消し、全画面の印があれば `exitFullscreen()` の完了まで（期限が来たら待つのをやめる）
//!   - 巻き戻しと全画面の始末: 下の 2 項
//!   - 調停役が操作中でなければ、受付はその場で（入口の呼び出しの中で同期に）操作を始める（`requestFullscreen()` の transient activation を保つ）。
//!     操作中の受付は待たせ、待つ受付は 1 つだけにする
//!   - 新しい受付が来たら、それより前の結果の決まっていない受付（操作中のものも待っているものも）をその場で「置き換えられた」で確定する。
//!     操作中の操作は今のブラウザ呼び出しの確定か期限で打ち切り、次の段へ進まずに、最後の受付の操作を始める
//! - **受付の同期の結果**: `submit` は受付番号か失敗の種類を返す。固定で `can_lock()` が偽なら `Unsupported`。その場で始めた最初の
//!   ブラウザ呼び出し（`requestFullscreen()`・`lock()`・`unlock()`）が同期に例外を投げたら、その失敗の種類を返し、記録・全画面の印・
//!   目標を変えない（受付は無かったことにする）。待たせた受付は同期に失敗しない
//! - **結果の決まり方**（受付ごとに 1 回だけ）
//!   - 成功: 固定は実際の向きが `t` に入り、固定の記録が `t` で全画面であるとき。操作を始める時点で満たしていれば API を呼ばずに成功にする
//!     （期限切れの `lock()` が未確定のまま残っている間はこの近道を使わず、`lock()` を呼んで古い方をブラウザに `AbortError` で止めさせる）。
//!     解除は `unlock()` が例外なく済んだとき（全画面を抜けられなくても固定は解けているので成功）
//!   - 失敗: `requestFullscreen()` の拒否は全画面の拒否、`lock()` の拒否は固定の拒否（`NotSupportedError` だけは `Unsupported` で、
//!     以後の `can_lock()` を偽にする）、`unlock()` の例外は解除の失敗
//!   - 期限切れ: 固定の操作が期限内に成功しない（期限の後に届いた `change` も成功にしない）
//!   - 置き換えられた: 結果が決まる前に新しい受付が来た。この受付のためには巻き戻さず、成功も届けない（記録は上の事実だけ書く）
//! - **失敗・期限切れの巻き戻し**: 新しい受付が無いときだけ、操作を始めたときの読み戻しの `lock` と記録の持ち主
//!   （`before`。同じ時点で一緒に控える）へ戻す。`before` が未固定なら `unlock()`・記録の消去・全画面の印があれば全画面を抜ける。固定済みなら `lock(before)` を期限つきで呼び、
//!   resolve なら記録と持ち主を `before`、拒否・期限切れなら未固定への巻き戻しへ進む。目標は最後に戻した先に合わせる。
//!   持ち主が解放済みの `before` へは戻さず、未固定へ戻す（解放した画面の固定を残さない）。結果は巻き戻しが終わってから届ける
//!   （状態の確定 → 通知）。
//!   巻き戻しの途中で新しい受付が来たら、今のブラウザ呼び出しの確定で打ち切り、結果を届けて次の受付へ進む
//! - **全画面の始末**: 調停役が抜けるのは全画面の印が立った全画面だけ（他のスクリプトや利用者の全画面は抜けない）。操作が 1 つ終わる
//!   たびと、期限・置き換えの後に調停役の `requestFullscreen()` が成立したときに、「目標が未固定・印が立っている・操作中でない」が
//!   そろえば `exitFullscreen()` で抜ける。これも 1 つの操作で、完了（か期限）まで次の操作を待たせる（抜けかけの全画面に次の固定を乗せない）
//! - **入口が受け取るもの**: 受付番号ごとの結果 1 つ（成功・失敗の種類・期限切れ・置き換えられた）を、状態の確定の後に 1 回だけ。
//!   調停役は `screen.orientation` の `change`・document の `fullscreenchange`・window の `pageshow` をページの寿命まで 1 つだけ購読し、
//!   通知ごとに自分の判定（記録と全画面の印の更新、操作中の固定の成功・期限の判定）を先に済ませてから、入口の読み直しを呼ぶ
//!   - 公開入口: 結果を捨てる。読み直しは `fandhe_runtime::request_repaint()`。解放は無く、固定はページの寿命まで後の受付が解く
//!   - DOM 出力の画面: 要求の世代ごとに受付番号を待ち、結果を `finish` へ写す。失敗の種類は移す前の固定文言、期限切れは
//!     `NOT_LOCKED_REASON`、置き換えられたは固定なら `NOT_LOCKED_REASON`・解除なら `NOT_UNLOCKED_REASON`。1 つのマウントの中では
//!     画面の処理中に次の要求が出ないので、置き換えは他の入口からだけ起き、マウント 1 つの挙動は移す前と同じ
//!   - マウントの解放: そのマウントの読み直しの登録と、待っている受付を捨てる（結果は届けない）。最後の受付がそのマウントの固定なら、
//!     調停役が解除を内部で受け付ける（最後の希望として勝つ）。そうでなく記録の持ち主がそのマウントなら、記録の持ち主と、
//!     控えた `before` のうちそのマウントのものを解放済みにする。操作中でなく待つ受付も無ければ、さらに解除を内部で受け付ける
//!     （操作中・待ちのときは、他の入口の受付を置き換えず、その成功か、解放済みを未固定へ戻す巻き戻しに任せる）
//! - **交差の例**（実装のテストに使う）
//!   - 公開入口の `lock(t)` が resolve し、その継続が走る前に DOM 出力の画面が解除する: 解除は待たされ、公開入口の受付は置き換えられた
//!     で確定する。継続は記録を `t` にして操作を終え、続く解除が `unlock()`・記録の消去・印のある全画面の解除を行う。`read()` は `lock: None`
//!   - 置き換えられた画面の固定の `lock()` が resolve する、または `AbortError` 以外で reject する: 結果は置き換えられたで決まっているので
//!     成功を届けず、新しい受付があるので巻き戻さない（後の受付の固定・解除を壊さない）。resolve なら記録は事実どおり `t` になり、続く操作が
//!     最後の希望へ揃える
//!   - 固定の操作中に全画面を抜けられ、その後に別の入口の受付で置き換えられる: 全画面でなくなった通知で印を倒すので、後の解除や
//!     マウントの解放が、後から他者が入れた全画面を抜けない
//! - 守らない範囲: 他のスクリプトや利用者が入れた全画面・固定の検知と、それらの `lock()` / `unlock()` に割り込まれた `AbortError`、
//!   待たせた固定がその場の操作から外れて transient activation を失い全画面に入れないこと（全画面の拒否で失敗し巻き戻す）、
//!   `NotSupportedError` を初めて受けた依頼が公開入口では `Unsupported` ではなく読み戻しの不一致になること、解除で全画面を抜けられ
//!   なかったときの全画面の残り、iframe の権限ポリシーによる `Unsupported`、ページ終了時の後片付け（ブラウザが行う）
//! - 例外の `message` は保持・出力しない

use std::time::Duration;

use crate::error::ScreenOrientationError;

/// 画面が OS を読み直す間隔（pull 型）。仮の値で、実機確認（#649）の結果で見直す。
pub const READ_INTERVAL: Duration = Duration::from_secs(1);

/// 固定・解除の確認を待つ期限。起点は依頼の開始で、単調時計（`Instant`）で測る。
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// 画面の向きの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    /// 縦。
    Portrait,
    /// 横。
    Landscape,
}

/// 自然な向きからの回転角。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    /// 0 度。
    Deg0,
    /// 90 度。
    Deg90,
    /// 180 度。
    Deg180,
    /// 270 度。
    Deg270,
}

impl Rotation {
    /// 度数から変換する。0・90・180・270 以外は `None`。
    pub fn from_degrees(d: i32) -> Option<Self> {
        match d {
            0 => Some(Self::Deg0),
            90 => Some(Self::Deg90),
            180 => Some(Self::Deg180),
            270 => Some(Self::Deg270),
            _ => None,
        }
    }

    /// 度数。
    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

/// 向きの読み戻し。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrientationReading {
    /// 実際の向き。
    pub orientation: Orientation,
    /// 自然な向きからの角度。
    pub rotation: Rotation,
    /// OS 側の固定の希望。`None` は解除。
    pub lock: Option<Orientation>,
}

/// FFI・JS から来る整数コードを検証して読み戻しにする。未知の値は `Internal` で、成功値にしない。
///
/// コード表: `orientation` は 1 = 縦・2 = 横、`degrees` は 0・90・180・270、`lock` は 0 = なし・
/// 1 = 縦・2 = 横。iOS・Android・Web（`fandhe-web-dom` も本クレートに依存）が共通に使う。
pub fn parse_reading(
    orientation: i32,
    degrees: i32,
    lock: i32,
) -> Result<OrientationReading, ScreenOrientationError> {
    let orientation = match orientation {
        1 => Orientation::Portrait,
        2 => Orientation::Landscape,
        _ => {
            return Err(ScreenOrientationError::Internal(
                "screen-orientation orientation",
            ));
        }
    };
    let rotation = Rotation::from_degrees(degrees).ok_or(ScreenOrientationError::Internal(
        "screen-orientation rotation",
    ))?;
    let lock = match lock {
        0 => None,
        1 => Some(Orientation::Portrait),
        2 => Some(Orientation::Landscape),
        _ => return Err(ScreenOrientationError::Internal("screen-orientation lock")),
    };
    Ok(OrientationReading {
        orientation,
        rotation,
        lock,
    })
}

/// 画面向きの契約（モジュール doc の「契約」節）。
pub trait ScreenOrientation: Send + Sync {
    /// 現在の読み戻し。
    fn read(&self) -> Result<OrientationReading, ScreenOrientationError>;

    /// 固定（`Some`）・解除（`None`）を依頼するだけで完了は待たない。`Err` なら OS 側の希望は変えない。
    fn request_lock(&self, target: Option<Orientation>) -> Result<(), ScreenOrientationError>;

    /// 固定できる端末か（iPad・Safari・非対応 OS は偽）。取得の可否とは別。
    fn can_lock(&self) -> bool;
}

/// 対象外 OS・初期化失敗時のフォールバック。ダミーの成功実装へは倒さない。
pub struct UnsupportedScreenOrientation;

impl ScreenOrientation for UnsupportedScreenOrientation {
    fn read(&self) -> Result<OrientationReading, ScreenOrientationError> {
        Err(ScreenOrientationError::Unsupported("screen-orientation"))
    }

    fn request_lock(&self, _target: Option<Orientation>) -> Result<(), ScreenOrientationError> {
        Err(ScreenOrientationError::Unsupported("screen-orientation"))
    }

    fn can_lock(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_never_succeeds() {
        let u = UnsupportedScreenOrientation;
        assert!(matches!(
            u.read(),
            Err(ScreenOrientationError::Unsupported(_))
        ));
        assert!(matches!(
            u.request_lock(Some(Orientation::Portrait)),
            Err(ScreenOrientationError::Unsupported(_))
        ));
        assert!(matches!(
            u.request_lock(None),
            Err(ScreenOrientationError::Unsupported(_))
        ));
        assert!(!u.can_lock());
    }

    #[test]
    fn parse_reading_rejects_unknown_codes() {
        for (o, d, l) in [
            (1, 45, 0),
            (1, -90, 0),
            (1, 360, 0),
            (0, 0, 0),
            (3, 0, 0),
            (1, 0, 3),
            (1, 0, -1),
        ] {
            assert!(
                matches!(
                    parse_reading(o, d, l),
                    Err(ScreenOrientationError::Internal(_))
                ),
                "{o} {d} {l}"
            );
        }
    }

    #[test]
    fn parse_reading_accepts_valid() {
        for o in [1, 2] {
            for d in [0, 90, 180, 270] {
                for l in [0, 1, 2] {
                    let r = parse_reading(o, d, l).unwrap();
                    assert_eq!(r.rotation.degrees() as i32, d);
                    assert_eq!(r.orientation == Orientation::Portrait, o == 1);
                    assert_eq!(r.lock.is_some(), l != 0);
                }
            }
        }
    }

    #[test]
    fn rotation_round_trip() {
        for d in [0, 90, 180, 270] {
            assert_eq!(Rotation::from_degrees(d).unwrap().degrees() as i32, d);
        }
        assert!(Rotation::from_degrees(1).is_none());
    }
}

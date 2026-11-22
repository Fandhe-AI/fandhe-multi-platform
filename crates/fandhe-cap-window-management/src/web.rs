//! window-management の Web 経路（親 #127、Issue #638。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebWindowManager`]: `driver::platform_window_management()` の wasm32 分岐が返す。`#[fandhe::main]`
//!   （egui の canvas）のアプリと、`driver` の wasm32 版の画面 effect（DOM 出力）の両方が使う
//! - 画面側のマウントごとの記録とタイマー（[`install`]・[`schedule`] ほか）: DOM 出力の画面 effect が、確認待ちの
//!   読み直しと平常時の外部変化の追従に使う。破棄で `clearTimeout` してから closure を drop する（`on_mount_release`）
//!
//! # 方式
//!
//! - 依頼は `moveTo`（作業領域の左上）と `resizeTo`（外枠の寸法。目標の内寸に `outerWidth - innerWidth`
//!   の差分を足す）。完了は待たず、`screenX` / `screenY` / `innerWidth` 等を読み戻して目標と照合する（照合と期限は
//!   呼び出し側。DOM 出力の画面は `driver` が `performance.now()` 起点で行う）
//! - ブラウザのタブ（`display-mode: browser`）・`matchMedia` が読めない・`moveTo`/`resizeTo` が無いときは移動・サイズ変更も
//!   非対応。最前面は Web に API が無く常に非対応（`always_on_top = false`）
//! - 非表示中（最小化・背景）は位置と大きさを読めない値として扱う。全画面かどうかは `fullscreenElement` と
//!   `display-mode: fullscreen` から読み、読めなければ `None`
//!
//! # DOM 出力の画面（`driver` の wasm32 版 effect）が守ること
//!
//! 二重発送しない（世代ごとに 1 回）、結果を届ける前に確認待ちを取り出して確定する（契約表 2）、破棄時に `clearTimeout`
//! してから closure を drop する。bfcache 中はタイマーが凍結する。確認待ちは破棄せず、復帰後の最初の tick で期限を判定する
//! （期限を過ぎていれば失敗で確定する）。
//!
//! # 結果の写像（`request`）
//!
//! 非対応・最前面は `Unsupported`、引数の検証（有限・値域）に落ちた・外枠と内側が読めないときは `Internal`（依頼を出さない）、
//! `moveTo` / `resizeTo` の例外も `Internal`。作業領域が読めなければ `target` は `Internal`。
//! 例外の `message`・座標・寸法はログにも画面にも出さない（security.md A09）。
//!
//! # 守らない範囲
//!
//! ページの拡大率が 100% 以外のときの照合のずれ（失敗になるだけで成功とは見せない）、Safari・Firefox、
//! 複数タブ・複数マウント間の表示の食い違い、外部変化の反映遅れ（最大 1 秒）、ページ終了時の後片付け（ブラウザが戻す）。

use crate::contract::{WindowFrame, WindowSnapshot, WindowSupport};

/// i32 へ渡す前の値域上限（CSS px）。
const MAX_COORD: f64 = 1_000_000.0;

/// `window` から読んだ生値。読めない項目は `None`。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct RawWindow {
    pub(crate) screen_x: Option<f64>,
    pub(crate) screen_y: Option<f64>,
    pub(crate) outer_w: Option<f64>,
    pub(crate) outer_h: Option<f64>,
    pub(crate) inner_w: Option<f64>,
    pub(crate) inner_h: Option<f64>,
}

fn rect(x: Option<f64>, y: Option<f64>, w: Option<f64>, h: Option<f64>) -> Option<WindowFrame> {
    let (x, y, w, h) = (x?, y?, w?, h?);
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some(WindowFrame {
        x,
        y,
        width: w,
        height: h,
    })
}

/// 提供できる操作と、ブラウザのタブか。`display_mode_browser` が `None`（`matchMedia` が読めない）は
/// 非対応として扱い、タブとも断定しない。最前面は常に非対応。
pub(crate) fn support_from(
    display_mode_browser: Option<bool>,
    has_move: bool,
    has_resize: bool,
) -> (WindowSupport, bool) {
    let in_tab = display_mode_browser == Some(true);
    let move_resize = display_mode_browser == Some(false) && has_move && has_resize;
    (
        WindowSupport {
            move_resize,
            always_on_top: false,
        },
        in_tab,
    )
}

/// 全画面か。どちらかが真なら真、両方が偽のときだけ偽、それ以外は読めない。
pub(crate) fn fullscreen_from(
    element: Option<bool>,
    display_mode_fullscreen: Option<bool>,
) -> Option<bool> {
    match (element, display_mode_fullscreen) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// 生値から [`WindowSnapshot`] を作る。非表示中（読めない場合を含む）は外枠・内側とも `None`。
/// 最前面は読む API が無いため常に `None`（表示は `support` 側が決める）。
pub(crate) fn snapshot_from(
    raw: RawWindow,
    hidden: Option<bool>,
    fullscreen: Option<bool>,
) -> WindowSnapshot {
    let (outer, inner) = if hidden == Some(false) {
        (
            rect(raw.screen_x, raw.screen_y, raw.outer_w, raw.outer_h),
            // 判定には幅と高さだけを使う。位置は外枠と同じ値を置く。
            rect(raw.screen_x, raw.screen_y, raw.inner_w, raw.inner_h),
        )
    } else {
        (None, None)
    };
    WindowSnapshot {
        outer,
        inner,
        always_on_top: None,
        fullscreen,
    }
}

/// `screen.availLeft` 等から作業領域を作る。
pub(crate) fn work_area_from(
    left: Option<f64>,
    top: Option<f64>,
    w: Option<f64>,
    h: Option<f64>,
) -> Option<WindowFrame> {
    rect(left, top, w, h)
}

/// 有限で `MAX_COORD` 以内のときだけ丸めて i32 にする。
pub(crate) fn to_i32(v: f64) -> Option<i32> {
    (v.is_finite() && v.abs() <= MAX_COORD).then(|| v.round() as i32)
}

/// `resizeTo` に渡す外枠の寸法。目標の内寸に `outer - inner` の差分を足す。
/// 目標の内寸が正の有限値でない、差分が負・非有限、結果が `(0, MAX_COORD]` 外なら `None`。
pub(crate) fn outer_for_inner(
    want_w: f64,
    want_h: f64,
    outer: Option<WindowFrame>,
    inner: Option<WindowFrame>,
) -> Option<(i32, i32)> {
    // 差分を足すと負の内寸でも正の外枠になるため、足す前に内寸そのものを検証する（native の `driver` と同じ条件）。
    if !(want_w.is_finite() && want_h.is_finite() && want_w > 0.0 && want_h > 0.0) {
        return None;
    }
    let (o, i) = (outer?, inner?);
    let (dw, dh) = (o.width - i.width, o.height - i.height);
    if !(dw.is_finite() && dh.is_finite()) || dw < 0.0 || dh < 0.0 {
        return None;
    }
    let (w, h) = (want_w + dw, want_h + dh);
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    Some((to_i32(w)?, to_i32(h)?))
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    CONFIRM_POLL_MS, IDLE_REFRESH_MS, Pending, WebWindowManager, install, now_ms, pending_elapsed,
    read_snapshot, read_support, schedule, set_pending, take_pending, with_entry,
};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_platform_web::{is_live, on_mount_release};
    use js_sys::{Function, Reflect};
    use wasm_bindgen::prelude::*;

    use super::*;
    use crate::contract::{WindowManager, WindowOp};
    use crate::error::WindowManagementError;

    /// 確認待ち中の読み直し間隔（ミリ秒）。
    pub(crate) const CONFIRM_POLL_MS: i32 = 100;
    /// 平常時に外部変化（ドラッグ等）を読み直す間隔（ミリ秒）。契約の「反映遅れ最大 1 秒」。
    pub(crate) const IDLE_REFRESH_MS: i32 = 1000;

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebWindowManager;

    impl WindowManager for WebWindowManager {
        fn support(&self) -> WindowSupport {
            read_support().0
        }

        fn snapshot(&self) -> WindowSnapshot {
            read_snapshot()
        }

        fn target(&self) -> Result<WindowFrame, WindowManagementError> {
            read_work_area().ok_or(WindowManagementError::Internal(
                "window-management work area",
            ))
        }

        fn request(&self, op: WindowOp) -> Result<(), WindowManagementError> {
            if !read_support().0.move_resize {
                return Err(WindowManagementError::Unsupported);
            }
            let snap = read_snapshot();
            // 引数を検証してから丸める。検証に落ちた・外枠と内側が読めないときは依頼を出さない。
            let input = WindowManagementError::Internal("window-management input");
            let resize = WindowManagementError::Internal("window-management resize");
            let win = web_sys::window().ok_or(WindowManagementError::Unsupported)?;
            let res = match op {
                WindowOp::MoveTo { x, y } => {
                    let (x, y) = to_i32(x).zip(to_i32(y)).ok_or(input)?;
                    win.move_to(x, y)
                }
                WindowOp::ResizeInner { width, height } => {
                    let (w, h) =
                        outer_for_inner(width, height, snap.outer, snap.inner).ok_or(resize)?;
                    win.resize_to(w, h)
                }
                WindowOp::SetAlwaysOnTop(_) => return Err(WindowManagementError::Unsupported),
            };
            res.map_err(|_| WindowManagementError::Internal("window-management request"))
        }
    }

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn num(o: &JsValue, key: &str) -> Option<f64> {
        get(o, key).as_f64()
    }

    /// 単調時計（ミリ秒）。取れなければ 0（経過が進まず期限が来ないため反映中のまま残りうるが、成功にはならない）。
    pub(crate) fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
            .unwrap_or(0.0)
    }

    fn media_matches(query: &str) -> Option<bool> {
        let list = web_sys::window()?.match_media(query).ok()??;
        Some(list.matches())
    }

    fn read_fullscreen() -> Option<bool> {
        let win = web_sys::window()?;
        let doc = win.document()?;
        let v = get(&doc, "fullscreenElement");
        let element = if v.is_null() {
            Some(false)
        } else if v.is_object() {
            Some(true)
        } else {
            None
        };
        fullscreen_from(element, media_matches("(display-mode: fullscreen)"))
    }

    pub(crate) fn read_snapshot() -> WindowSnapshot {
        let Some(win) = web_sys::window() else {
            return WindowSnapshot::default();
        };
        let w = JsValue::from(win.clone());
        let raw = RawWindow {
            screen_x: num(&w, "screenX"),
            screen_y: num(&w, "screenY"),
            outer_w: num(&w, "outerWidth"),
            outer_h: num(&w, "outerHeight"),
            inner_w: num(&w, "innerWidth"),
            inner_h: num(&w, "innerHeight"),
        };
        let hidden = win
            .document()
            .and_then(|d| get(&JsValue::from(d), "hidden").as_bool());
        snapshot_from(raw, hidden, read_fullscreen())
    }

    /// 提供できる操作と、ブラウザのタブか。
    pub(crate) fn read_support() -> (WindowSupport, bool) {
        let Some(win) = web_sys::window() else {
            return support_from(None, false, false);
        };
        let w = JsValue::from(win);
        support_from(
            media_matches("(display-mode: browser)"),
            get(&w, "moveTo").is_function(),
            get(&w, "resizeTo").is_function(),
        )
    }

    fn read_work_area() -> Option<WindowFrame> {
        let win = web_sys::window()?;
        let s = JsValue::from(win.screen().ok()?);
        work_area_from(
            num(&s, "availLeft"),
            num(&s, "availTop"),
            num(&s, "availWidth"),
            num(&s, "availHeight"),
        )
    }

    /// 確認待ちの要求（画面の世代・依頼した操作・依頼直前の時刻）。
    pub(crate) struct Pending {
        pub(crate) generation: u64,
        pub(crate) op: WindowOp,
        pub(crate) began_ms: f64,
    }

    /// マウントごとの記録。画面側の比較用の値（`last_*`）は画面の状態型に依存しない形で持つ。
    #[derive(Default)]
    pub(crate) struct Entry {
        /// 発送済みの世代（同じ世代を二度渡さない）。
        pub(crate) started: Option<u64>,
        pending: Option<Pending>,
        /// 次回の tick を呼ぶ closure（使い回す）。
        tick_cb: Option<Closure<dyn FnMut()>>,
        /// 予約中の `setTimeout` のハンドル。
        timer: Option<i32>,
        pub(crate) last_snapshot: Option<WindowSnapshot>,
        pub(crate) last_support: Option<(WindowSupport, bool)>,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 既存の記録にだけ作用する。破棄済みマウントでは `None`（再生成して漏らさない）。
    pub(crate) fn with_entry<R>(id: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        ENTRIES.with(|e| e.borrow_mut().get_mut(&id).map(f))
    }

    pub(crate) fn set_pending(id: u64, pending: Pending) {
        with_entry(id, |e| e.pending = Some(pending));
    }

    /// 確認待ちを取り出す（確定させる側が 1 度だけ取る）。
    pub(crate) fn take_pending(id: u64) -> Option<Pending> {
        with_entry(id, |e| e.pending.take()).flatten()
    }

    /// 確認待ちの操作と、依頼からの経過（ミリ秒）。取り出さない。
    pub(crate) fn pending_elapsed(id: u64) -> Option<(WindowOp, f64)> {
        with_entry(id, |e| {
            e.pending.as_ref().map(|p| (p.op, now_ms() - p.began_ms))
        })
        .flatten()
    }

    /// マウントごとに 1 度だけ記録と tick を用意する。初めてなら真を返し、呼び出し側が初期値を反映する。
    /// `tick` は破棄済みでない間だけ呼ばれる。
    pub(crate) fn install(id: u64, mut tick: impl FnMut() + 'static) -> bool {
        on_mount_release("window_management", release_mount);
        let fresh = ENTRIES.with(|e| match e.borrow_mut().entry(id) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(Entry::default());
                true
            }
            _ => false,
        });
        if fresh {
            let cb = Closure::<dyn FnMut()>::new(move || {
                if is_live(id) {
                    tick();
                }
            });
            with_entry(id, |e| e.tick_cb = Some(cb));
        }
        fresh
    }

    /// 既存の予約を消して `ms` 後に tick を予約する。予約に失敗したら予約なしで続ける
    /// （表示が追従しないだけで、嘘の成功にはならない）。
    pub(crate) fn schedule(id: u64, ms: i32) {
        let Some(win) = web_sys::window() else {
            return;
        };
        with_entry(id, |e| {
            if let Some(h) = e.timer.take() {
                win.clear_timeout_with_handle(h);
            }
            if let Some(cb) = e.tick_cb.as_ref() {
                let f: &Function = cb.as_ref().unchecked_ref();
                e.timer = win
                    .set_timeout_with_callback_and_timeout_and_arguments_0(f, ms)
                    .ok();
            }
        });
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）。保留中の結果は送らない（画面ごと破棄される）。
    /// `clearTimeout` してから closure を drop する。
    fn release_mount(mount_id: u64) {
        let Some(mut entry) = ENTRIES.with(|e| e.borrow_mut().remove(&mount_id)) else {
            return;
        };
        if let (Some(h), Some(w)) = (entry.timer.take(), web_sys::window()) {
            w.clear_timeout_with_handle(h);
        }
        drop(entry.tick_cb.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(x: f64, y: f64, w: f64, h: f64) -> WindowFrame {
        WindowFrame {
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn sup(move_resize: bool) -> WindowSupport {
        WindowSupport {
            move_resize,
            always_on_top: false,
        }
    }

    fn raw() -> RawWindow {
        RawWindow {
            screen_x: Some(10.0),
            screen_y: Some(20.0),
            outer_w: Some(500.0),
            outer_h: Some(420.0),
            inner_w: Some(480.0),
            inner_h: Some(360.0),
        }
    }

    #[test]
    fn support_three_branches() {
        assert_eq!(support_from(Some(true), true, true), (sup(false), true));
        assert_eq!(support_from(Some(false), true, true), (sup(true), false));
        assert_eq!(support_from(Some(false), true, false), (sup(false), false));
        assert_eq!(support_from(None, true, true), (sup(false), false));
    }

    #[test]
    fn fullscreen_truth_table_keeps_unknown() {
        assert_eq!(fullscreen_from(Some(true), None), Some(true));
        assert_eq!(fullscreen_from(None, Some(true)), Some(true));
        assert_eq!(fullscreen_from(Some(false), Some(false)), Some(false));
        assert_eq!(fullscreen_from(Some(false), None), None);
        assert_eq!(fullscreen_from(None, Some(false)), None);
        assert_eq!(fullscreen_from(None, None), None);
    }

    #[test]
    fn snapshot_reads_frames_when_visible() {
        let s = snapshot_from(raw(), Some(false), Some(false));
        assert_eq!(s.outer, Some(frame(10.0, 20.0, 500.0, 420.0)));
        assert_eq!(s.inner.map(|f| (f.width, f.height)), Some((480.0, 360.0)));
        assert_eq!(s.always_on_top, None);
        assert_eq!(s.fullscreen, Some(false));
    }

    #[test]
    fn snapshot_is_unreadable_when_hidden_or_invalid() {
        for hidden in [Some(true), None] {
            let s = snapshot_from(raw(), hidden, Some(false));
            assert!(s.outer.is_none() && s.inner.is_none());
        }
        let mut r = raw();
        r.outer_w = Some(0.0);
        r.inner_h = Some(f64::NAN);
        let s = snapshot_from(r, Some(false), Some(false));
        assert!(s.outer.is_none() && s.inner.is_none());
        let mut r = raw();
        r.screen_x = None;
        assert!(snapshot_from(r, Some(false), None).outer.is_none());
    }

    #[test]
    fn work_area_rejects_invalid() {
        assert_eq!(
            work_area_from(Some(0.0), Some(25.0), Some(1440.0), Some(875.0)),
            Some(frame(0.0, 25.0, 1440.0, 875.0))
        );
        assert!(work_area_from(Some(0.0), Some(0.0), Some(0.0), Some(10.0)).is_none());
        assert!(work_area_from(Some(f64::INFINITY), Some(0.0), Some(1.0), Some(1.0)).is_none());
        assert!(work_area_from(None, Some(0.0), Some(1.0), Some(1.0)).is_none());
    }

    #[test]
    fn to_i32_range() {
        assert_eq!(to_i32(12.6), Some(13));
        assert_eq!(to_i32(-3.2), Some(-3));
        assert_eq!(to_i32(f64::NAN), None);
        assert_eq!(to_i32(MAX_COORD + 1.0), None);
    }

    #[test]
    fn outer_for_inner_adds_chrome_difference() {
        let outer = Some(frame(0.0, 0.0, 500.0, 420.0));
        let inner = Some(frame(0.0, 0.0, 480.0, 360.0));
        assert_eq!(
            outer_for_inner(480.0, 360.0, outer, inner),
            Some((500, 420))
        );
        assert_eq!(
            outer_for_inner(300.0, 200.0, outer, inner),
            Some((320, 260))
        );
        // 差分が負（outer < inner）は依頼しない。
        let bad = Some(frame(0.0, 0.0, 400.0, 300.0));
        assert_eq!(outer_for_inner(480.0, 360.0, bad, inner), None);
        assert_eq!(outer_for_inner(480.0, 360.0, None, inner), None);
        assert_eq!(outer_for_inner(f64::NAN, 360.0, outer, inner), None);
        assert_eq!(outer_for_inner(1e9, 360.0, outer, inner), None);
        // 負・0 の内寸は差分を足すと正になるが、足す前に弾く。
        assert_eq!(outer_for_inner(-10.0, 360.0, outer, inner), None);
        assert_eq!(outer_for_inner(480.0, 0.0, outer, inner), None);
    }
}

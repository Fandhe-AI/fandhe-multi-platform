//! multi-display の Web 経路（Window Management API の `window.getScreenDetails()`。旧 #1344、#1512 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が使う。
//! - 公開入口: `driver` の `begin_multi_display` 系が `call_get_screen_details` と `settle`・`read_screens` で一覧を 1 回読む。
//!   記録は `driver` の `bridge` の slot だけで、画面の記録と共有しない（`contract` の「Web（wasm32）」）
//! - 画面 effect: `driver` の wasm32 版 `multi_display_show_effect`（DOM 出力の画面）がマウントの id を key に、
//!   発送済みの世代と読み直しのタイマーを持つ。マウント破棄で `forget`（`fandhe_platform_web::on_mount_release`）
//!
//! # 読み取り方
//!
//! - `getScreenDetails()` は transient activation を要するため、呼び出し側の同期区間で呼ぶ（`spawn_local` の中では呼ばない）。
//!   web-sys の `ScreenDetails` は unstable feature なので使わず、`Reflect` で読む
//! - 各画面から `width` / `height`（CSS px）・`devicePixelRatio`・`isPrimary`・`label` だけを読む。
//!   位置（`left` / `top`）や個体識別子は読まない。値は境界で型を検証し、想定外の型は 0 / false / `None` へ倒す（security.md A03）
//! - サイズは CSS px × `devicePixelRatio` の約。倍率が不明なら 0 になり、`validate` が一覧全体を
//!   失敗にする（CSS px を物理ピクセルと偽らない）
//! - 画面 effect は解決後に `READ_INTERVAL` ごとに `details.screens` を読み直す（`watch`。自己再予約の `setTimeout`。
//!   `screenschange` は購読しない。契約どおりの pull 型）。前回と同じ結果なら知らせない。
//!   得られた `PermissionStatus` を毎 tick 見て、`granted` 以外なら一覧を出さず `PermissionDenied` にする。
//!   query が使えない環境では取り消しを検知できない（守らない範囲）
//!
//! # 嘘の成功を避ける写像
//!
//! reject の `NotAllowedError` は `PermissionDenied`（空の一覧にしない）、`SecurityError`
//! （permissions policy 等）は `Unsupported`、それ以外は `Internal`。tick の失敗も毎回知らせ、前回の一覧を残さない。
//!
//! # 停止条件
//!
//! マウント破棄（記録を `forget` で消す）と、新しい要求への世代交代では次回を予約しない。
//! await の再開後は `is_current` で世代と記録の有無を再確認し、古い完了は捨てる。タイマーは `clearTimeout` して
//! から closure を drop する（`forget` しない）。`setTimeout` の予約失敗は `Internal` を知らせて止める。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 嘘の値を出さないこと、許可なしを空の一覧にしないこと、取り消し後に一覧を出し続けない
//! こと（`PermissionStatus` が得られる場合）、古い世代の完了を捨てること、1 マウント内でタイマーと
//! closure を漏らさないこと、個体識別子を取らないこと。
//! 守らない: Chromium 以外（非対応）、サイズの丸め（約）、反映遅れ（最大 1 秒＋背景タブの
//! 間引き）、許可ダイアログの応答待ちの期限、`permissions.query` が無い環境での取り消し検知、
//! 複数タブ・複数マウント、ミラーリングの扱い、画面の位置・並び、画面ごとの別描画。
//!
//! 例外の詳細（`message`）・名前（`label`）は保持・出力しない（security.md A09）。

use crate::contract::{ScreenInfo, validate};
use crate::error::MultiDisplayError;

/// 1 回の読み取りの結果（`validate` 済み）。
pub(crate) type Read = Result<Vec<ScreenInfo>, MultiDisplayError>;

/// CSS px × `devicePixelRatio` を物理ピクセル（約）へ。非有限・0 以下・`u32` 超過・倍率不明は 0。
pub(crate) fn px(css: Option<f64>, dpr: Option<f64>) -> u32 {
    let v = (css.unwrap_or(0.0) * dpr.unwrap_or(0.0)).round();
    if v.is_finite() && v > 0.0 && v <= f64::from(u32::MAX) {
        v as u32
    } else {
        0
    }
}

/// `ScreenDetailed` の生値 1 画面分を契約の `ScreenInfo` へ写す純関数（`validate` は呼び出し側）。
pub(crate) fn screen_from_raw(
    width: Option<f64>,
    height: Option<f64>,
    dpr: Option<f64>,
    is_primary: Option<bool>,
    label: Option<String>,
) -> ScreenInfo {
    ScreenInfo {
        width_px: px(width, dpr),
        height_px: px(height, dpr),
        scale: dpr.map(|d| d as f32),
        is_primary: is_primary.unwrap_or(false),
        name: label,
    }
}

/// `getScreenDetails()` が reject した例外の `name` を失敗の種類へ写す。
pub(crate) fn error_from_name(name: &str) -> MultiDisplayError {
    match name {
        "NotAllowedError" => MultiDisplayError::PermissionDenied,
        "SecurityError" => MultiDisplayError::Unsupported,
        _ => MultiDisplayError::Internal,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::*;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::{Array, Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;

    use super::{Read, error_from_name, screen_from_raw, validate};
    use crate::contract::READ_INTERVAL;
    use crate::error::MultiDisplayError;

    /// 読み直しの結果を受け取る口（画面 effect が画面の状態へ写す）。
    pub(crate) type OnRead = Rc<dyn Fn(Read)>;
    /// `setTimeout` のハンドルと、その発火で呼ばれるクロージャ。
    type PendingTimer = (i32, Closure<dyn FnMut()>);

    thread_local! {
        /// key ごとの発送済み世代（同じ世代を二重に発送しない・古い完了の照合）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
        /// 予約中タイマー（key ごとに 1 本）。次回予約・停止時に clear してから drop する。
        static TIMERS: RefCell<HashMap<u64, PendingTimer>> = RefCell::new(HashMap::new());
    }

    fn get(target: &JsValue, name: &str) -> JsValue {
        Reflect::get(target, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    /// 保持中のタイマーを clearTimeout してから closure を解放する（無ければ何もしない）。
    fn drop_timer(key: u64) {
        let old = TIMERS.with(|t| t.borrow_mut().remove(&key));
        if let Some((handle, closure)) = old {
            if let Some(w) = web_sys::window() {
                w.clear_timeout_with_handle(handle);
            }
            drop(closure);
        }
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release`）に発送記録とタイマーを解放する。
    pub(crate) fn forget(key: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&key));
        drop_timer(key);
    }

    /// `generation` を発送済みにする。同じ世代を既に発送していれば `false`。新しい世代なら旧要求のタイマーを止める。
    pub(crate) fn dispatch(key: u64, generation: u64) -> bool {
        let fresh = DISPATCHED.with(|d| d.borrow_mut().insert(key, generation) != Some(generation));
        if fresh {
            drop_timer(key);
        }
        fresh
    }

    /// `key` の現在の要求が `generation` か（破棄済みなら記録が無く偽）。
    pub(crate) fn is_current(key: u64, generation: u64) -> bool {
        DISPATCHED.with(|d| d.borrow().get(&key).copied()) == Some(generation)
    }

    /// 同期区間で `getScreenDetails()` を呼ぶ。secure context でない・関数が無い → `Unsupported`、
    /// 同期例外・Promise でない戻り値 → `Internal`。
    pub(crate) fn call_get_screen_details() -> Result<Promise, MultiDisplayError> {
        let window = web_sys::window().ok_or(MultiDisplayError::Unsupported)?;
        let target: JsValue = window.clone().into();
        let f = get(&target, "getScreenDetails");
        if !window.is_secure_context() || !f.is_function() {
            return Err(MultiDisplayError::Unsupported);
        }
        f.unchecked_into::<Function>()
            .call0(&target)
            .ok()
            .and_then(|p| p.dyn_into::<Promise>().ok())
            .ok_or(MultiDisplayError::Internal)
    }

    /// Promise の確定を `ScreenDetails` か失敗の種類へ写す。解決値が object でなければ `Internal`。
    pub(crate) fn settle(settled: Result<JsValue, JsValue>) -> Result<JsValue, MultiDisplayError> {
        match settled {
            Ok(d) if d.is_object() => Ok(d),
            Ok(_) => Err(MultiDisplayError::Internal),
            Err(e) => Err(error_from_name(
                &get(&e, "name").as_string().unwrap_or_default(),
            )),
        }
    }

    /// `details.screens` を読んで契約（`validate`）を通す。`screens` が配列でなければ `Internal`。
    pub(crate) fn read_screens(details: &JsValue) -> Read {
        let list = get(details, "screens");
        if !Array::is_array(&list) {
            return Err(MultiDisplayError::Internal);
        }
        let screens = Array::from(&list)
            .iter()
            .map(|s| {
                screen_from_raw(
                    get(&s, "width").as_f64(),
                    get(&s, "height").as_f64(),
                    get(&s, "devicePixelRatio").as_f64(),
                    get(&s, "isPrimary").as_bool(),
                    get(&s, "label").as_string(),
                )
            })
            .collect();
        validate(Ok(screens))
    }

    /// `READ_INTERVAL` ごとの読み取り。自己再予約し、世代交代・破棄で止まる。
    fn tick(
        key: u64,
        generation: u64,
        details: JsValue,
        permission: Option<JsValue>,
        last: Read,
        on_read: OnRead,
    ) {
        if !is_current(key, generation) {
            // 世代交代なら新しい要求が自分のタイマーを持つので触らない。破棄なら forget 済み。
            return;
        }
        let revoked = permission
            .as_ref()
            .is_some_and(|p| get(p, "state").as_string().as_deref() != Some("granted"));
        let result = if revoked {
            Err(MultiDisplayError::PermissionDenied)
        } else {
            read_screens(&details)
        };
        if last != result {
            on_read(result.clone());
        }
        watch(key, generation, details, permission, result, on_read);
    }

    /// 画面 effect の次の読み直しを `READ_INTERVAL` 後に予約する（確定時に読んだ結果を `last` に渡して始める）。
    /// `last` と同じ結果は知らせない。予約に失敗したら `Internal` を知らせて止める。
    pub(crate) fn watch(
        key: u64,
        generation: u64,
        details: JsValue,
        permission: Option<JsValue>,
        last: Read,
        on_read: OnRead,
    ) {
        let reporter = on_read.clone();
        let next = Closure::once(move || tick(key, generation, details, permission, last, on_read));
        let handle = web_sys::window().and_then(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_0(
                next.as_ref().unchecked_ref(),
                READ_INTERVAL.as_millis() as i32,
            )
            .ok()
        });
        match handle {
            Some(handle) => {
                // 発火中の旧ハンドルは発火済み。置き換えて drop するだけでよい。
                let old = TIMERS.with(|t| t.borrow_mut().insert(key, (handle, next)));
                drop(old);
            }
            None => {
                drop(next);
                drop_timer(key);
                reporter(Err(MultiDisplayError::Internal));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(screens: Vec<ScreenInfo>) -> Read {
        validate(Ok(screens))
    }

    #[test]
    fn px_rounds_css_times_dpr() {
        assert_eq!(px(Some(1440.0), Some(2.0)), 2880);
        assert_eq!(px(Some(1000.4), Some(1.5)), 1501);
    }

    #[test]
    fn px_bad_inputs_become_zero() {
        for (c, d) in [
            (Some(f64::NAN), Some(2.0)),
            (Some(f64::INFINITY), Some(2.0)),
            (Some(0.0), Some(2.0)),
            (Some(-5.0), Some(2.0)),
            (Some(1e12), Some(2.0)),
            (Some(100.0), None),
            (Some(100.0), Some(0.0)),
            (None, Some(2.0)),
        ] {
            assert_eq!(px(c, d), 0);
        }
    }

    #[test]
    fn unknown_dpr_fails_whole_list() {
        let ok = screen_from_raw(Some(100.0), Some(50.0), Some(2.0), Some(true), None);
        let bad = screen_from_raw(Some(100.0), Some(50.0), None, Some(false), None);
        assert_eq!(read(vec![ok, bad]), Err(MultiDisplayError::Internal));
    }

    #[test]
    fn empty_list_is_failure() {
        assert_eq!(read(vec![]), Err(MultiDisplayError::Internal));
    }

    #[test]
    fn maps_fields_and_keeps_label_untrimmed() {
        let a = screen_from_raw(
            Some(1512.0),
            Some(982.0),
            Some(2.0),
            Some(true),
            Some(" 内蔵 ".into()),
        );
        let rows = read(vec![a]).unwrap();
        assert_eq!(rows[0].width_px, 3024);
        assert_eq!(rows[0].height_px, 1964);
        assert_eq!(rows[0].scale, Some(2.0));
        assert!(rows[0].is_primary);
        assert_eq!(rows[0].name.as_deref(), Some(" 内蔵 "));
    }

    #[test]
    fn empty_label_is_none_and_two_primaries_clear_all() {
        let mk =
            |p, l: &str| screen_from_raw(Some(10.0), Some(10.0), Some(1.0), p, Some(l.to_string()));
        let rows = read(vec![mk(Some(true), ""), mk(Some(true), "b")]).unwrap();
        assert_eq!(rows[0].name, None);
        assert!(rows.iter().all(|r| !r.is_primary));
        // isPrimary が bool でなければ false。
        let rows = read(vec![mk(None, "a")]).unwrap();
        assert!(!rows[0].is_primary);
    }

    #[test]
    fn error_names_are_classified() {
        assert_eq!(
            error_from_name("NotAllowedError"),
            MultiDisplayError::PermissionDenied
        );
        assert_eq!(
            error_from_name("SecurityError"),
            MultiDisplayError::Unsupported
        );
        assert_eq!(error_from_name("AbortError"), MultiDisplayError::Internal);
        assert_eq!(error_from_name(""), MultiDisplayError::Internal);
    }
}

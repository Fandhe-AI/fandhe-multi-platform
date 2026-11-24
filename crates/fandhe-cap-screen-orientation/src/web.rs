//! screen-orientation の Web 経路（Screen Orientation API と Fullscreen API。#658、#1512 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口がここのブラウザ呼び出しと固定の記録を使う。
//! - 公開入口: `driver::platform_screen_orientation` の wasm32 分岐が [`implementation`] を返す
//! - 画面 effect: `driver` の wasm32 版 `screen_orientation_show_effect`（DOM 出力の画面）。期限・巻き戻しの段取りは driver が持つ
//!
//! 契約は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # 方式
//!
//! - 取得は `screen.orientation.type` / `angle`。更新は push 型で、`screen.orientation` の `change` と document の
//!   `fullscreenchange`（Esc 解除もここに届く）で読み直す。pull のポーリングは使わない
//! - 固定は利用者の操作から同期に連なる中で `documentElement.requestFullscreen()` を呼び（`spawn_local` の後だと transient activation を
//!   失う）、全画面に入ってから `screen.orientation.lock("portrait" | "landscape")` を呼ぶ。W3C の pre-lock condition で `lock()` は
//!   全画面の文書でしか効かない
//! - Web には現在の lock を読む API が無い。`lock()` が resolve したときだけ document に 1 つの記録（[`record`]）を立て、
//!   読み戻しの `lock` は「記録がある、かつ全画面である」ときだけ `Some` にする。全画面を抜けるとブラウザが固定を解くため、
//!   古い記録を返し続けない。記録は画面と公開入口で共有し、持ち主（マウントの id か [`PUBLIC_KEY`]）を添える
//! - 全画面の持ち主は入口ごとに持つ（画面はマウントごと、公開入口は 1 つ）。`requestFullscreen()` のたびに [`bump_fs_epoch`] で
//!   世代を進め、遅れて成立した全画面は後続の全画面要求が無いときだけ抜ける
//! - 失敗の後は `lock()` の希望を残さない。直前が未固定なら `unlock()` とその入口が入れた全画面の解除、直前が固定済みなら
//!   [`restore_to_record`] で直前の向きへ `lock()` し直す
//! - `lock()` の `NotSupportedError`（Safari・デスクトップ Chrome）は固定だけ `Unsupported`（取得は動く）。例外の `message` は
//!   転送しない（security.md A09）
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 固定できていない状態を固定中と見せないこと（全画面でない間は lock を `None` とする）、失敗の後に `lock()` の希望を
//! 残さないこと、その入口が入れた全画面だけを抜けること。
//! 守らない: 他のスクリプトや利用者が入れた全画面・固定の検知（lock を読む API が無い）、画面と公開入口が同時に固定したときの
//! 食い違い（後から呼んだ `lock()` / `unlock()` が勝つ）、解除時に全画面を抜けられなかった場合の全画面の残り、
//! iframe の権限ポリシーによる `Unsupported`、ページ終了時の後片付け（ブラウザが行う）、Safari・Firefox の差（Firefox は 144+）。

use std::time::Duration;

use crate::contract::Orientation;
use crate::error::ScreenOrientationError;

/// `screen.orientation.type` を整数コード（1 = 縦・2 = 横・0 = 不明）へ写す。
pub(crate) fn orientation_code(kind: Option<&str>) -> i32 {
    match kind {
        Some(k) if k.starts_with("portrait-") => 1,
        Some(k) if k.starts_with("landscape-") => 2,
        _ => 0,
    }
}

/// 読み戻しの lock コード（0 = なし・1 = 縦・2 = 横）。全画面でない・読めない間は 0 にする
/// （ブラウザは全画面を抜けると固定を解くため、古い記録を返し続けない）。
pub(crate) fn lock_code(recorded: Option<Orientation>, fullscreen: Option<bool>) -> i32 {
    match (recorded, fullscreen) {
        (Some(Orientation::Portrait), Some(true)) => 1,
        (Some(Orientation::Landscape), Some(true)) => 2,
        _ => 0,
    }
}

/// 遅れて成立した全画面を、継続側が解除してよいか。後続の全画面要求（`current_epoch` が進んでいる）が
/// あれば所有権は移っているので解除しない（契約表 2・9）。
pub(crate) fn fullscreen_release_allowed(my_epoch: u64, current_epoch: u64) -> bool {
    my_epoch == current_epoch
}

/// 固定できる環境か。`lock` 関数・`fullscreenEnabled`・`requestFullscreen` がすべて要る。
pub(crate) fn decide_lock_support(
    has_lock_fn: bool,
    fullscreen_enabled: bool,
    has_request_fullscreen: bool,
) -> bool {
    has_lock_fn && fullscreen_enabled && has_request_fullscreen
}

/// `lock()` の例外名を失敗の種類へ写す。`NotSupportedError` だけが `Unsupported`。
pub(crate) fn error_from_lock_name(name: &str) -> ScreenOrientationError {
    if name == "NotSupportedError" {
        ScreenOrientationError::Unsupported("screen-orientation lock")
    } else {
        ScreenOrientationError::Internal("screen-orientation lock")
    }
}

/// `lock()` の reject を「真の失敗」として巻き戻すか。`AbortError` は後続の `lock()` / `unlock()` に
/// 置き換えられた印で、より新しい固定や有効な記録を壊さないよう後始末しない（契約表 2: 古い世代の完了を捨てる）。
pub(crate) fn restore_rejection_is_failure(name: &str) -> bool {
    name != "AbortError"
}

/// 期限切れか。非有限値・負の経過は期限切れ扱い（成功にしない）。
pub(crate) fn expired(started_ms: f64, now_ms: f64, timeout: Duration) -> bool {
    let elapsed = now_ms - started_ms;
    !elapsed.is_finite() || elapsed < 0.0 || elapsed >= timeout.as_secs_f64() * 1000.0
}

/// `lock()` へ渡す文字列（固定値のみ。外部入力は混ぜない）。
pub(crate) fn lock_type_str(o: Orientation) -> &'static str {
    match o {
        Orientation::Portrait => "portrait",
        Orientation::Landscape => "landscape",
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::*;

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;

    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    use super::{
        decide_lock_support, error_from_lock_name, fullscreen_release_allowed, lock_code,
        lock_type_str, orientation_code, restore_rejection_is_failure,
    };
    use crate::contract::{
        CONFIRM_TIMEOUT, Orientation, OrientationReading, ScreenOrientation, parse_reading,
    };
    use crate::error::ScreenOrientationError;

    /// 公開入口が固定の記録に添える持ち主（画面はマウントの id を使う。id は 0 から採番される）。
    pub(crate) const PUBLIC_KEY: u64 = u64::MAX;

    thread_local! {
        /// `lock()` が resolve した向きと、その持ち主。読み戻しは全画面のときだけ使う。
        static LOCK: Cell<Option<(u64, Orientation)>> = const { Cell::new(None) };
        /// 入口をまたぐ全画面要求の世代。`requestFullscreen()` を呼ぶたびに進め、
        /// 遅延した完了が後続の要求の全画面を解除しないよう照合する。
        static FS_EPOCH: Cell<u64> = const { Cell::new(0) };
        /// `lock()` が `NotSupportedError` で拒まれたか（以後の公開入口の `can_lock()` を偽にする）。
        static LOCK_NOT_SUPPORTED: Cell<bool> = const { Cell::new(false) };
        /// `lock()` / `unlock()` を呼んだ回数（画面・公開入口の両方）。後の呼び出しがあったかを確かめる。
        static LOCK_SEQ: Cell<u64> = const { Cell::new(0) };
    }

    pub(crate) fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    /// `performance.now()`（単調時計。wasm32 で `Instant` は使わない）。読めなければ NaN（期限切れ扱い）。
    pub(crate) fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(f64::NAN, |p| p.now())
    }

    pub(crate) fn document() -> Option<web_sys::Document> {
        web_sys::window()?.document()
    }

    /// `screen.orientation`。無ければ `None`。
    pub(crate) fn orientation_obj() -> Option<JsValue> {
        let win = web_sys::window()?;
        let screen = get(&win, "screen");
        let o = get(&screen, "orientation");
        o.is_object().then_some(o)
    }

    /// `null` = 通常、object = 全画面、それ以外 = 読めない。
    pub(crate) fn fullscreen() -> Option<bool> {
        let doc = document()?;
        let v = get(&doc, "fullscreenElement");
        if v.is_null() {
            Some(false)
        } else if v.is_object() {
            Some(true)
        } else {
            None
        }
    }

    pub(crate) fn error_name(e: &JsValue) -> String {
        get(e, "name").as_string().unwrap_or_default()
    }

    /// 固定の記録（持ち主と向き）。
    pub(crate) fn record() -> Option<(u64, Orientation)> {
        LOCK.get()
    }

    pub(crate) fn set_record(r: Option<(u64, Orientation)>) {
        LOCK.set(r);
    }

    /// 記録の向き。
    pub(crate) fn recorded() -> Option<Orientation> {
        record().map(|(_, o)| o)
    }

    /// 全画面要求の世代を進めて返す。
    pub(crate) fn bump_fs_epoch() -> u64 {
        FS_EPOCH.set(FS_EPOCH.get() + 1);
        FS_EPOCH.get()
    }

    pub(crate) fn fs_epoch() -> u64 {
        FS_EPOCH.get()
    }

    /// `lock()` の拒否の名前を写し、`NotSupportedError` を覚える。
    pub(crate) fn lock_error(name: &str) -> ScreenOrientationError {
        let e = error_from_lock_name(name);
        if matches!(e, ScreenOrientationError::Unsupported(_)) {
            LOCK_NOT_SUPPORTED.set(true);
        }
        e
    }

    /// 固定に要る API がそろっているか（実行時の `NotSupportedError` は見ない。画面は core の `downgrade_lock` が拾う）。
    pub(crate) fn lock_api_present() -> bool {
        let has_lock = orientation_obj().is_some_and(|o| get(&o, "lock").is_function());
        let doc = document();
        let enabled = doc
            .as_ref()
            .is_some_and(|d| get(d, "fullscreenEnabled").as_bool() == Some(true));
        let has_req = doc
            .and_then(|d| d.document_element())
            .is_some_and(|r| get(&r, "requestFullscreen").is_function());
        decide_lock_support(has_lock, enabled, has_req)
    }

    /// 現在の読み戻し。`screen.orientation` が無ければ `Unsupported`、未知の値は `Internal`（[`parse_reading`]）。
    pub(crate) fn reading() -> Result<OrientationReading, ScreenOrientationError> {
        let o =
            orientation_obj().ok_or(ScreenOrientationError::Unsupported("screen-orientation"))?;
        let kind = get(&o, "type").as_string();
        let angle = get(&o, "angle")
            .as_f64()
            .filter(|a| a.is_finite() && a.fract() == 0.0 && a.abs() < 1.0e6)
            .map_or(-1, |a| a as i32);
        parse_reading(
            orientation_code(kind.as_deref()),
            angle,
            lock_code(recorded(), fullscreen()),
        )
    }

    pub(crate) fn call0(obj: &JsValue, method: &str) -> Result<JsValue, JsValue> {
        let f: Function = get(obj, method).dyn_into()?;
        f.call0(obj)
    }

    /// これまでに呼んだ `lock()` / `unlock()` の回数。
    pub(crate) fn lock_seq() -> u64 {
        LOCK_SEQ.get()
    }

    /// `screen.orientation.lock(type)` を呼ぶ。同期の例外は `Err`。
    pub(crate) fn lock_js(t: Orientation) -> Result<Promise, JsValue> {
        LOCK_SEQ.set(LOCK_SEQ.get() + 1);
        let o = orientation_obj().ok_or(JsValue::UNDEFINED)?;
        let f: Function = get(&o, "lock").dyn_into()?;
        f.call1(&o, &JsValue::from_str(lock_type_str(t)))?
            .dyn_into::<Promise>()
    }

    /// `screen.orientation.unlock()`（同期、戻り値なし）。
    pub(crate) fn unlock_js() -> Result<(), JsValue> {
        LOCK_SEQ.set(LOCK_SEQ.get() + 1);
        let o = orientation_obj().ok_or(JsValue::UNDEFINED)?;
        call0(&o, "unlock").map(|_| ())
    }

    /// `documentElement.requestFullscreen()` を同期で呼ぶ（transient activation が要る）。同期例外は `Err`。
    pub(crate) fn request_fullscreen() -> Result<Option<Promise>, JsValue> {
        let root = document()
            .and_then(|d| d.document_element())
            .ok_or(JsValue::UNDEFINED)?;
        Ok(call0(&root, "requestFullscreen")?
            .dyn_into::<Promise>()
            .ok())
    }

    /// 戻り値の Promise を待って捨てる（未処理の reject を残さない）。
    fn swallow(p: Promise) {
        wasm_bindgen_futures::spawn_local(async move {
            let _ = JsFuture::from(p).await;
        });
    }

    /// `exitFullscreen()` を呼び、完了を待てる Promise を返す。全画面でなければ `None`。
    pub(crate) fn exit_fullscreen_promise() -> Option<Promise> {
        if fullscreen() != Some(true) {
            return None;
        }
        let d = document()?;
        call0(&d, "exitFullscreen").ok()?.dyn_into::<Promise>().ok()
    }

    /// 完了を待たない全画面解除（破棄・遅れて成立した全画面の始末）。
    pub(crate) fn exit_fullscreen_now() {
        if let Some(p) = exit_fullscreen_promise() {
            swallow(p);
        }
    }

    /// 現在の記録どおりに OS の希望を揃える（期限後・破棄後に遅れて resolve した `lock()` の始末と、固定済みからの失敗の巻き戻し）。
    /// 復元 `lock()` が保留・失敗しても記録と実際の固定がずれないよう、完了後に記録を照合し直す
    /// （保留中に解除・再固定が走っていれば、その時点の記録へ揃え直す。契約表 2）。
    pub(crate) fn restore_to_record() {
        match record() {
            None => {
                let _ = unlock_js();
            }
            Some((_, p)) => match lock_js(p) {
                Ok(pr) => {
                    wasm_bindgen_futures::spawn_local(async move {
                        let res = JsFuture::from(pr).await;
                        let now = recorded();
                        match res {
                            // 待つ間に記録が変わっていたら、今の記録へ揃え直す。
                            Ok(_) if now != Some(p) => restore_to_record(),
                            Ok(_) => {}
                            // 後続の lock/unlock に中断されただけなら、新しい固定と記録を守る。
                            Err(e) if !restore_rejection_is_failure(&error_name(&e)) => {}
                            Err(_) => {
                                // 復元に失敗した。記録が固定を主張したままにしない。
                                if now == Some(p) {
                                    set_record(None);
                                    let _ = unlock_js();
                                }
                            }
                        }
                    });
                }
                Err(_) => {
                    if recorded() == Some(p) {
                        set_record(None);
                        let _ = unlock_js();
                    }
                }
            },
        }
    }

    /// 復元 `lock()` を待つ期限付き Promise。期限側は文字列 "timeout" で resolve する。
    pub(crate) fn race_with_timeout(p: &Promise) -> Promise {
        let timeout = Promise::new(&mut |resolve, _| {
            if let Some(w) = web_sys::window() {
                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_1(
                    &resolve,
                    CONFIRM_TIMEOUT.as_millis() as i32,
                    &JsValue::from_str("timeout"),
                );
            }
        });
        Promise::race(&js_sys::Array::of2(p, &timeout))
    }

    /// 公開入口の要求の記録（画面のマウントの記録とは分ける。固定の記録 `LOCK` だけを共有する）。
    #[derive(Default)]
    struct Public {
        /// 要求の世代。`request_lock` のたびに進め、古い要求の完了を捨てる。
        generation: u64,
        /// 固定の要求が確定前か（遅れて成立した全画面を、それに依存する要求があるうちは抜けない）。
        pending: bool,
        /// 公開入口が入れた全画面か（解除・失敗時にこれだけを抜ける）。
        own_fullscreen: bool,
    }

    thread_local! {
        static PUBLIC: RefCell<Public> = RefCell::new(Public::default());
        static SUBSCRIBED: Cell<bool> = const { Cell::new(false) };
        /// 公開入口が抜けている途中の全画面の完了（終わったら `None`）。再固定はこの後に全画面へ入り直す。
        static EXITING: RefCell<Option<(u64, Promise)>> = const { RefCell::new(None) };
        static EXIT_SEQ: Cell<u64> = const { Cell::new(0) };
    }

    fn public_current(generation: u64) -> bool {
        PUBLIC.with_borrow(|p| p.generation == generation)
    }

    /// 公開入口が入れた全画面だけを抜ける。抜け終わるまでの Promise を `EXITING` に残す。
    fn exit_public_fullscreen() {
        if !PUBLIC.with_borrow_mut(|p| std::mem::take(&mut p.own_fullscreen)) {
            return;
        }
        let Some(pr) = exit_fullscreen_promise() else {
            return;
        };
        let seq = EXIT_SEQ.get() + 1;
        EXIT_SEQ.set(seq);
        // web-sys の型に JS の同名メソッドがあっても参照の複製になるよう、`Clone::clone` と明示する。
        EXITING.set(Some((seq, Clone::clone(&pr))));
        wasm_bindgen_futures::spawn_local(async move {
            let _ = JsFuture::from(pr).await;
            if EXIT_SEQ.get() == seq {
                EXITING.set(None);
            }
        });
    }

    /// 確定前の状態を終える。全画面の外で終わったら、公開入口が入れた全画面はもう無い。
    fn end_pending() {
        let outside = fullscreen() != Some(true);
        PUBLIC.with_borrow_mut(|p| {
            p.pending = false;
            if outside {
                p.own_fullscreen = false;
            }
        });
    }

    /// 公開入口の失敗の巻き戻し。直前が未固定なら `unlock()` と公開入口が入れた全画面の解除、固定済みなら直前の向きへ戻す。
    fn public_rollback(before: Option<Orientation>) {
        end_pending();
        if before.is_some() {
            restore_to_record();
        } else {
            set_record(None);
            let _ = unlock_js();
            exit_public_fullscreen();
        }
        fandhe_runtime::request_repaint();
    }

    /// `lock()` の確定を待ち、記録を立てるか巻き戻す。
    async fn settle_lock(
        generation: u64,
        target: Orientation,
        before: Option<Orientation>,
        seq: u64,
        pr: Promise,
    ) {
        let res = JsFuture::from(pr).await;
        if !public_current(generation) {
            // 後続の要求に置き換えられた。遅れて効いた固定は、その時点の記録へ揃える。
            // この後に lock()/unlock() が呼ばれていれば、ブラウザでは後の呼び出しが勝つので触らない
            // （復元の unlock() が後の保留中の lock() を中断しないように）。
            if res.is_ok() && lock_seq() == seq {
                restore_to_record();
            }
            return;
        }
        match res {
            Ok(_) => {
                end_pending();
                set_record(Some((PUBLIC_KEY, target)));
                fandhe_runtime::request_repaint();
            }
            Err(e) => {
                let name = error_name(&e);
                let _ = lock_error(&name);
                if restore_rejection_is_failure(&name) {
                    public_rollback(before);
                } else {
                    // 他の入口の lock()/unlock() に置き換えられた。後から呼んだ方が勝つ。
                    end_pending();
                }
            }
        }
    }

    /// 全画面に入ってから `lock()` を呼ぶ。遅れて成立した全画面は、後続の全画面要求も確定前の要求も無いときだけ抜ける。
    async fn lock_after_fullscreen(generation: u64, epoch: u64, target: Orientation, fs: Promise) {
        let ok = JsFuture::from(fs).await.is_ok();
        if !public_current(generation) {
            let free = fullscreen_release_allowed(epoch, fs_epoch())
                && recorded().is_none()
                && !PUBLIC.with_borrow(|p| p.pending);
            if ok && free {
                PUBLIC.with_borrow_mut(|p| p.own_fullscreen = false);
                exit_fullscreen_now();
            }
            return;
        }
        if !ok {
            public_rollback(None);
            return;
        }
        match lock_js(target) {
            Ok(pr) => settle_lock(generation, target, None, lock_seq(), pr).await,
            Err(e) => {
                let _ = lock_error(&error_name(&e));
                public_rollback(None);
            }
        }
    }

    /// `screen.orientation` の `change` と `fullscreenchange` で次のフレームに読み戻させる。購読はページの寿命まで持つ。
    /// 全画面を抜けたら記録を消す（ブラウザが固定を解いている。画面の通知経路と同じ扱い）。
    fn subscribe_repaint() {
        if SUBSCRIBED.get() {
            return;
        }
        let Some(doc) = document() else {
            return;
        };
        let cb = Closure::<dyn FnMut()>::new(|| {
            if fullscreen() == Some(false) {
                set_record(None);
                PUBLIC.with_borrow_mut(|p| {
                    if !p.pending {
                        p.own_fullscreen = false;
                    }
                });
            }
            fandhe_runtime::request_repaint();
        });
        let f: &Function = cb.as_ref().unchecked_ref();
        let _ = doc.add_event_listener_with_callback("fullscreenchange", f);
        if let Some(t) = orientation_obj().and_then(|o| o.dyn_into::<web_sys::EventTarget>().ok()) {
            let _ = t.add_event_listener_with_callback("change", f);
        }
        SUBSCRIBED.set(true);
        cb.forget();
    }

    /// 公開入口の実装。`request_lock` の `Ok` は依頼を出しただけで、Promise の結果は読み戻しにだけ表れる（`contract` の「Web（wasm32）」）。
    struct WebScreenOrientation;

    impl ScreenOrientation for WebScreenOrientation {
        fn read(&self) -> Result<OrientationReading, ScreenOrientationError> {
            subscribe_repaint();
            reading()
        }

        fn can_lock(&self) -> bool {
            subscribe_repaint();
            lock_api_present() && !LOCK_NOT_SUPPORTED.get()
        }

        fn request_lock(&self, target: Option<Orientation>) -> Result<(), ScreenOrientationError> {
            subscribe_repaint();
            let Some(target) = target else {
                let has_unlock = orientation_obj().is_some_and(|o| get(&o, "unlock").is_function());
                if !has_unlock {
                    return Err(ScreenOrientationError::Unsupported("screen-orientation"));
                }
                unlock_js()
                    .map_err(|_| ScreenOrientationError::Internal("screen-orientation unlock"))?;
                set_record(None);
                PUBLIC.with_borrow_mut(|p| {
                    p.generation += 1;
                    p.pending = false;
                });
                // 抜けられなくても固定は解けているので Ok。
                exit_public_fullscreen();
                return Ok(());
            };
            if !self.can_lock() {
                return Err(ScreenOrientationError::Unsupported(
                    "screen-orientation lock",
                ));
            }
            // 公開入口が全画面を抜けている途中。抜け終わってから全画面へ入り直して固定する（終了と直列にする）。
            if let Some(exit) = EXITING.with_borrow(|e| e.as_ref().map(|(_, p)| Clone::clone(p))) {
                // 全画面の持ち主の印は、入り直しを依頼できてから立てる（待つ間の解除で他者の全画面を抜けない）。
                let generation = begin_public();
                wasm_bindgen_futures::spawn_local(async move {
                    let _ = JsFuture::from(exit).await;
                    if !public_current(generation) {
                        return;
                    }
                    match request_fullscreen() {
                        Ok(fs) => {
                            PUBLIC.with_borrow_mut(|p| p.own_fullscreen = true);
                            let epoch = bump_fs_epoch();
                            let fs = fs.unwrap_or_else(|| Promise::resolve(&JsValue::UNDEFINED));
                            lock_after_fullscreen(generation, epoch, target, fs).await;
                        }
                        Err(_) => public_rollback(None),
                    }
                });
                return Ok(());
            }
            let fs = fullscreen();
            let pending = PUBLIC.with_borrow(|p| p.pending);
            // 確定前の別の要求があるときは省略しない（記録はまだ前の向きを指している）。
            if fs == Some(true) && !pending && recorded() == Some(target) {
                return Ok(());
            }
            if fs == Some(true) {
                let before = recorded();
                let pr = lock_js(target)
                    .map_err(|_| ScreenOrientationError::Internal("screen-orientation lock"))?;
                let generation = begin_public();
                wasm_bindgen_futures::spawn_local(settle_lock(
                    generation,
                    target,
                    before,
                    lock_seq(),
                    pr,
                ));
                return Ok(());
            }
            // 全画面でなければ記録は効いていない（依頼前は未固定）。全画面への切り替えはここ（同期）で呼ぶ。
            let fs = request_fullscreen()
                .map_err(|_| ScreenOrientationError::Internal("screen-orientation fullscreen"))?;
            let epoch = bump_fs_epoch();
            let generation = begin_public();
            PUBLIC.with_borrow_mut(|p| p.own_fullscreen = true);
            // Promise を返さない古い実装は、すぐ全画面になったものとして lock() へ進む（画面と同じ）。
            let fs = fs.unwrap_or_else(|| Promise::resolve(&JsValue::UNDEFINED));
            wasm_bindgen_futures::spawn_local(lock_after_fullscreen(generation, epoch, target, fs));
            Ok(())
        }
    }

    /// 公開入口の固定の要求を始める（世代を進め、確定前にする）。
    fn begin_public() -> u64 {
        PUBLIC.with_borrow_mut(|p| {
            p.generation += 1;
            p.pending = true;
            p.generation
        })
    }

    /// `driver::platform_screen_orientation` の wasm32 分岐が返す実装。
    pub(crate) fn implementation() -> Arc<dyn ScreenOrientation> {
        Arc::new(WebScreenOrientation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_codes() {
        assert_eq!(orientation_code(Some("portrait-primary")), 1);
        assert_eq!(orientation_code(Some("portrait-secondary")), 1);
        assert_eq!(orientation_code(Some("landscape-primary")), 2);
        assert_eq!(orientation_code(Some("landscape-secondary")), 2);
        assert_eq!(orientation_code(Some("diagonal")), 0);
        assert_eq!(orientation_code(Some("portrait")), 0);
        assert_eq!(orientation_code(None), 0);
    }

    #[test]
    fn lock_is_none_outside_fullscreen() {
        let p = Some(Orientation::Portrait);
        assert_eq!(lock_code(p, Some(true)), 1);
        assert_eq!(lock_code(Some(Orientation::Landscape), Some(true)), 2);
        assert_eq!(lock_code(p, Some(false)), 0);
        assert_eq!(lock_code(p, None), 0);
        assert_eq!(lock_code(None, Some(true)), 0);
    }

    #[test]
    fn lock_support_needs_all_three() {
        assert!(decide_lock_support(true, true, true));
        assert!(!decide_lock_support(false, true, true));
        assert!(!decide_lock_support(true, false, true));
        assert!(!decide_lock_support(true, true, false));
    }

    #[test]
    fn only_not_supported_is_unsupported() {
        assert!(matches!(
            error_from_lock_name("NotSupportedError"),
            ScreenOrientationError::Unsupported(_)
        ));
        for n in ["SecurityError", "AbortError", "TypeError", ""] {
            assert!(matches!(
                error_from_lock_name(n),
                ScreenOrientationError::Internal(_)
            ));
        }
    }

    #[test]
    fn restore_abort_is_not_failure() {
        assert!(!restore_rejection_is_failure("AbortError"));
        for n in ["NotSupportedError", "SecurityError", "TypeError", ""] {
            assert!(restore_rejection_is_failure(n));
        }
    }

    #[test]
    fn expiry_is_conservative() {
        let t = Duration::from_secs(3);
        assert!(!expired(100.0, 2_999.0 + 100.0, t));
        assert!(expired(100.0, 3_100.0, t));
        assert!(expired(100.0, 50.0, t));
        assert!(expired(f64::NAN, 10.0, t));
        assert!(expired(0.0, f64::INFINITY, t));
    }

    #[test]
    fn fullscreen_release_follows_epoch() {
        assert!(fullscreen_release_allowed(3, 3));
        assert!(!fullscreen_release_allowed(3, 4));
    }

    #[test]
    fn lock_type_strings() {
        assert_eq!(lock_type_str(Orientation::Portrait), "portrait");
        assert_eq!(lock_type_str(Orientation::Landscape), "landscape");
    }
}

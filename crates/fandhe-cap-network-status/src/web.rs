//! network-status の Web 経路（親 #1130、Issue #1285。#1456 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ [`read`] を使う。
//! - 同期の入口 [`WebNetworkStatus`]: `driver::platform_network_status()` の wasm32 分岐が返す。`#[fandhe::main]`
//!   （egui の canvas）のアプリが effect から毎フレーム読む
//! - 画面側 [`start_screen`]: `driver` の wasm32 版 `network_status_show_effect`（DOM 出力の `mount_with_effect`）が呼び、
//!   マウントごとに `setInterval(READ_INTERVAL)` で読み直して、最初の値と変化だけを渡す
//!
//! 値は `navigator.onLine` と（Chromium の一部のみ）`navigator.connection.type`。写像は `web_snapshot`
//! （ブラウザに触れない純関数）に置く。`online` / `offline` は購読しない（bfcache 復帰で取り逃した古い値も
//! 次の読み取りで直る。反映遅れは最大 1 秒、背景タブではブラウザの間引きでさらに遅れる）。従量制を示す API は無いので常に不明。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: `onLine=false` は接続なし、`type="none"` は矛盾するので接続ありにせず不明、
//! タイマー登録失敗は失敗、マウント破棄で `clearInterval` と closure を解放する（`on_mount_release`）。
//! 守らない: インターネット到達性、反映遅れ、複数タブ間の食い違い。
//!
//! 取得した文字列は固定の列挙値と照合するだけで DOM・ログへ出さない（security.md A03/A09）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use fandhe_platform_web::{is_live, on_mount_release};
use wasm_bindgen::prelude::*;

use crate::contract::{NetworkSnapshot, NetworkStatus, READ_INTERVAL};
use crate::error::NetworkStatusError;
use crate::web_snapshot::snapshot_from;

type ReadResult = Result<NetworkSnapshot, NetworkStatusError>;

/// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
pub(crate) struct WebNetworkStatus;

impl NetworkStatus for WebNetworkStatus {
    fn read(&self) -> ReadResult {
        read()
    }
}

/// `window` の無い環境（Worker 等）は非対応。`connection` が無い・`type` が文字列でないときは種別を不明にする。
fn read() -> ReadResult {
    let window = web_sys::window().ok_or(NetworkStatusError::Unsupported("network_status"))?;
    let nav = window.navigator();
    let conn_type = js_sys::Reflect::get(&nav, &JsValue::from_str("connection"))
        .ok()
        .filter(|c| c.is_object())
        .and_then(|c| js_sys::Reflect::get(&c, &JsValue::from_str("type")).ok())
        .and_then(|t| t.as_string());
    Ok(snapshot_from(nav.on_line(), conn_type.as_deref()))
}

/// `Entry` が `None` のマウントは登録失敗済み。再描画のたびに effect が走り直しても
/// 失敗を繰り返し届けないための印。
struct Entry {
    handle: i32,
    // 破棄まで closure を生存させるために保持する。
    _closure: Closure<dyn FnMut()>,
}

thread_local! {
    /// マウントごとのタイマー（1 マウント 1 本）。
    static TIMERS: RefCell<HashMap<u64, Option<Entry>>> = RefCell::new(HashMap::new());
}

/// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）にタイマーを止め、closure を解放する。
fn release_mount(mount_id: u64) {
    if let Some(Some(entry)) = TIMERS.with(|t| t.borrow_mut().remove(&mount_id))
        && let Some(w) = web_sys::window()
    {
        w.clear_interval_with_handle(entry.handle);
    }
}

/// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
pub(crate) fn register_release() {
    on_mount_release("network_status", release_mount);
}

/// マウントごとに 1 度だけタイマーを張る（2 回目以降は何もしない）。`deliver` は登録の成否が決まったときに
/// 最初の値（登録失敗なら `Internal`）で 1 度、以後は値が変わったときだけ呼ぶ。破棄済みのマウントには届けない。
pub(crate) fn start_screen(mount_id: u64, deliver: impl Fn(ReadResult) + 'static) {
    if TIMERS.with(|t| t.borrow().contains_key(&mount_id)) {
        return;
    }
    let deliver = Rc::new(deliver);
    let initial = read();
    let last = Cell::new(initial);

    let tick_deliver = deliver.clone();
    let closure = Closure::<dyn FnMut()>::new(move || {
        if !is_live(mount_id) {
            return;
        }
        let now = read();
        if last.replace(now) != now {
            tick_deliver(now);
        }
    });

    let handle = web_sys::window().and_then(|w| {
        w.set_interval_with_callback_and_timeout_and_arguments_0(
            closure.as_ref().unchecked_ref(),
            READ_INTERVAL.as_millis() as i32,
        )
        .ok()
    });
    match handle {
        Some(handle) => {
            TIMERS.with(|t| {
                t.borrow_mut().insert(
                    mount_id,
                    Some(Entry {
                        handle,
                        _closure: closure,
                    }),
                );
            });
            deliver(initial);
        }
        // 最初の値を出し続けず失敗にする（嘘の成功を避ける）。
        None => {
            TIMERS.with(|t| t.borrow_mut().insert(mount_id, None));
            deliver(Err(NetworkStatusError::Internal("network_status timer")));
        }
    }
}

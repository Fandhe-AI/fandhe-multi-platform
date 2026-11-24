//! clipboard の Web 経路（`navigator.clipboard` の `readText` / `writeText`。旧 #859、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`start`]）を使う。
//! - 公開入口: `driver::begin_clipboard` が [`begin_op`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `clipboard_text_effect`（DOM 出力の画面）が [`start`] を呼び、結果を画面へ返す
//!
//! 契約（写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。
//! クリップボードの内容は返すだけで、`console`・保存・送信へ出さない。例外の `message` は読まない
//! （内容が載り得るため、security.md A09）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、失敗を成功へ畳まないこと、
//! Promise の確定まで次の開始を断ること。
//! 守らない: ブラウザごとの読み取りの許可 UI（Safari のペースト確認・Firefox の操作要求）、他アプリ・他タブが
//! 同時に内容を書き換えること、Promise が確定しない場合の期限。

use js_sys::{Function, Promise, Reflect};
use wasm_bindgen::prelude::*;

use crate::contract::ClipboardOp;
use crate::driver::bridge::{self, Outcome};
use crate::error::ClipboardError;

/// `readText()` / `writeText()` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。
/// 呼ぶ前の失敗（`navigator.clipboard` が無い・同期例外・Promise でない戻り値）は `Err` で返し、`on_done` は呼ばない。
/// 利用者の操作の中から呼ばれてもよいよう、呼び出しの前に await を挟まない。
pub(crate) fn start(
    op: ClipboardOp,
    on_done: impl FnOnce(Outcome) + 'static,
) -> Result<(), ClipboardError> {
    let window = web_sys::window().ok_or(ClipboardError::Unsupported)?;
    let navigator: JsValue = window.navigator().into();
    // secure context の外では `navigator.clipboard` が `undefined` になる。
    let clipboard =
        Reflect::get(&navigator, &JsValue::from_str("clipboard")).unwrap_or(JsValue::UNDEFINED);
    if !clipboard.is_object() {
        return Err(ClipboardError::Unsupported);
    }
    let (method, arg, failed) = match &op {
        ClipboardOp::Read => ("readText", None, "clipboard read"),
        ClipboardOp::Write(text) => (
            "writeText",
            Some(JsValue::from_str(text)),
            "clipboard write",
        ),
    };
    let f = Reflect::get(&clipboard, &JsValue::from_str(method)).unwrap_or(JsValue::UNDEFINED);
    if !f.is_function() {
        return Err(ClipboardError::Unsupported);
    }
    let f: Function = f.unchecked_into();
    let called = match arg {
        Some(a) => f.call1(&clipboard, &a),
        None => f.call0(&clipboard),
    };
    let promise = called
        .ok()
        .and_then(|p| p.dyn_into::<Promise>().ok())
        .ok_or(ClipboardError::Internal(failed))?;
    let is_read = matches!(op, ClipboardOp::Read);
    wasm_bindgen_futures::spawn_local(async move {
        let result = match wasm_bindgen_futures::JsFuture::from(promise).await {
            Ok(v) if is_read => Ok(v.as_string().filter(|t| !t.is_empty())),
            Ok(_) => Ok(None),
            Err(_) => Err(ClipboardError::Internal(failed)),
        };
        on_done(result);
    });
    Ok(())
}

/// 公開入口の OS 呼び出し（`driver::begin_clipboard` から）。結果は id で照合して slot へ置き
/// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
pub(crate) fn begin_op(request_id: u64, op: ClipboardOp) -> Result<(), ClipboardError> {
    start(op, move |result| {
        bridge::SLOT.deliver(request_id, result);
        fandhe_runtime::request_repaint();
    })
}

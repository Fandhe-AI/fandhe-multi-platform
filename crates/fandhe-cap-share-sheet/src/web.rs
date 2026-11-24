//! share-sheet の Web 経路（Web Share API の `navigator.share()`。旧 #900、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`start`]）を使う。
//! - 公開入口: `driver::begin_share_sheet` が [`begin_share`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `share_text_effect`（DOM 出力の画面）が [`start`] を呼び、結果を画面へ返す
//!
//! 契約（写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。例外は `name` だけ読み、
//! `message` は読まない（共有する内容が載り得るため、security.md A09）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、失敗を成功へ畳まないこと、
//! Promise の確定まで次の開始を断ること。
//! 守らない: 共有先アプリが実際に送ったか、Promise が確定しない場合の期限、共有 UI を閉じること（API が無い）。

use crate::contract::ShareOutcome;
use crate::error::ShareSheetError;

/// `share()` の reject の `DOMException.name` を契約の結果へ写す純関数（`contract.rs` の「Web（wasm32）」の表）。
/// 取り消し（`AbortError`）は失敗ではない。名前が読めない reject は `Internal`。
pub(crate) fn outcome_from_error_name(name: Option<&str>) -> Result<ShareOutcome, ShareSheetError> {
    match name {
        Some("AbortError") => Ok(ShareOutcome::Cancelled),
        Some("DataError" | "TypeError") => Err(ShareSheetError::InvalidInput),
        _ => Err(ShareSheetError::Internal),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_share, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;

    use super::outcome_from_error_name;
    use crate::contract::{ShareOutcome, ShareRequest};
    use crate::driver::bridge::{self, Outcome};
    use crate::error::ShareSheetError;

    fn method(target: &JsValue, name: &str) -> Option<Function> {
        Reflect::get(target, &JsValue::from_str(name))
            .ok()
            .filter(JsValue::is_function)
            .map(JsCast::unchecked_into)
    }

    /// `navigator.share(data)` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。
    /// 呼ぶ前の失敗（`share` が無い・`canShare()` が `false`・同期例外・Promise でない戻り値）は `Err` で返し、`on_done` は呼ばない。
    /// transient activation を使うため、呼び出しの前に await を挟まない。
    pub(crate) fn start(
        request: &ShareRequest,
        on_done: impl FnOnce(Outcome) + 'static,
    ) -> Result<(), ShareSheetError> {
        let window = web_sys::window().ok_or(ShareSheetError::Unsupported)?;
        let navigator: JsValue = window.navigator().into();
        // secure context の外・非対応のブラウザでは `share` が無い。
        let share = method(&navigator, "share").ok_or(ShareSheetError::Unsupported)?;
        let data = Object::new();
        let set =
            |k: &str, v: &str| Reflect::set(&data, &JsValue::from_str(k), &JsValue::from_str(v));
        set("text", request.text()).map_err(|_| ShareSheetError::Internal)?;
        if let Some(url) = request.url() {
            set("url", url).map_err(|_| ShareSheetError::Internal)?;
        }
        // `canShare` は無いブラウザもある（そのときは `share` の reject に任せる）。
        if let Some(can_share) = method(&navigator, "canShare") {
            let ok = can_share
                .call1(&navigator, &data)
                .map_err(|_| ShareSheetError::Internal)?;
            if !ok.is_truthy() {
                return Err(ShareSheetError::InvalidInput);
            }
        }
        let promise = share
            .call1(&navigator, &data)
            .ok()
            .and_then(|p| p.dyn_into::<Promise>().ok())
            .ok_or(ShareSheetError::Internal)?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(_) => Ok(ShareOutcome::Shared),
                Err(e) => {
                    let name = Reflect::get(&e, &JsValue::from_str("name"))
                        .ok()
                        .and_then(|n| n.as_string());
                    outcome_from_error_name(name.as_deref())
                }
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の呼び出し（`driver::begin_share_sheet` から）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_share(
        request_id: u64,
        request: &ShareRequest,
    ) -> Result<(), ShareSheetError> {
        start(request, move |result| {
            bridge::deliver(request_id, result);
            fandhe_runtime::request_repaint();
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_reject_names_per_contract() {
        assert_eq!(
            outcome_from_error_name(Some("AbortError")),
            Ok(ShareOutcome::Cancelled)
        );
        for n in ["DataError", "TypeError"] {
            assert_eq!(
                outcome_from_error_name(Some(n)),
                Err(ShareSheetError::InvalidInput)
            );
        }
        for n in [Some("NotAllowedError"), Some("InvalidStateError"), None] {
            assert_eq!(outcome_from_error_name(n), Err(ShareSheetError::Internal));
        }
    }
}

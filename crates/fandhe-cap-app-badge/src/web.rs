//! app-badge の Web 経路（Badging API の `navigator.setAppBadge(n)`。旧 #1363、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（`browser::start`）を使う。
//! - 公開入口: `driver::begin_app_badge` の wasm32 分岐が [`begin_set`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `app_badge_set_effect`（DOM 出力の画面）が `start` を呼び、結果を画面へ返す
//!
//! 契約（結果の写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた要求・古い要求の結果を新しい要求へ結びつけない）、失敗を成功へ畳まないこと、
//! Promise の確定まで次の開始を断ること。例外の `message` は読まない（security.md A09）。
//! 守らない: PWA 未インストール時の無表示、UA による 99+ 等への丸め、複数タブ間の一致、
//! OS や利用者がバッジを消したときの表示値との食い違い、Promise が確定しない場合の期限。

use crate::contract::BadgeOutcome;
use crate::error::AppBadgeError;

/// `setAppBadge` の Promise が reject したときの結果。例外の `name` だけを見る。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn result_from_reject(name: Option<&str>) -> Result<BadgeOutcome, AppBadgeError> {
    match name {
        Some("NotAllowedError") => Err(AppBadgeError::PermissionDenied),
        Some("SecurityError") => Err(AppBadgeError::Unsupported),
        _ => Err(AppBadgeError::Internal),
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;

    use super::result_from_reject;
    use crate::contract::{BadgeOutcome, BadgeValue};
    use crate::driver::bridge;
    use crate::error::AppBadgeError;

    /// `setAppBadge(n)` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。
    /// 呼ぶ前の失敗（API が無い・同期例外・Promise でない戻り値）は `Err` で返し、`on_done` は呼ばない。
    /// 利用者の操作の中から呼ばれてもよいよう、呼び出しの前に await を挟まない。
    pub(crate) fn start(
        value: BadgeValue,
        on_done: impl FnOnce(Result<BadgeOutcome, AppBadgeError>) + 'static,
    ) -> Result<(), AppBadgeError> {
        let window = web_sys::window().ok_or(AppBadgeError::Unsupported)?;
        let navigator: JsValue = window.navigator().into();
        let f = Reflect::get(&navigator, &JsValue::from_str("setAppBadge"))
            .unwrap_or(JsValue::UNDEFINED);
        if !f.is_function() {
            return Err(AppBadgeError::Unsupported);
        }
        let promise = f
            .unchecked_into::<Function>()
            .call1(&navigator, &JsValue::from_f64(f64::from(value.get())))
            .ok()
            .and_then(|p| p.dyn_into::<Promise>().ok())
            .ok_or(AppBadgeError::Internal)?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(_) => Ok(BadgeOutcome::Submitted),
                Err(e) => {
                    let name = Reflect::get(&e, &JsValue::from_str("name"))
                        .ok()
                        .and_then(|n| n.as_string());
                    result_from_reject(name.as_deref())
                }
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の OS 呼び出し（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_set(request_id: u64, value: BadgeValue) -> Result<(), AppBadgeError> {
        start(value, move |result| {
            bridge::deliver(request_id, value.get(), result);
            fandhe_runtime::request_repaint();
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_set, start};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_maps_by_name_and_never_to_success() {
        assert_eq!(
            result_from_reject(Some("NotAllowedError")),
            Err(AppBadgeError::PermissionDenied)
        );
        assert_eq!(
            result_from_reject(Some("SecurityError")),
            Err(AppBadgeError::Unsupported)
        );
        for n in [Some("InvalidStateError"), Some("x"), None] {
            assert_eq!(result_from_reject(n), Err(AppBadgeError::Internal));
        }
    }
}

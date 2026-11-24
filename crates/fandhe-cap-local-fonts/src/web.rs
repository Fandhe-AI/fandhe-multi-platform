//! local-fonts の Web 経路（`window.queryLocalFonts()`。旧 #1379、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ読み取り（`browser::start`）を使う。
//! - 公開入口: `driver::begin_local_fonts` が [`begin_read`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `local_fonts_show_effect`（DOM 出力の画面）が `start` を呼び、結果を画面へ返す
//!
//! 契約（写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # 読み取り方
//!
//! - `queryLocalFonts()` は呼び出しの同期区間で呼ぶ（transient activation が要る。`spawn_local` の中では呼ばない）
//! - 各 `FontData` から `family` だけを `Reflect` で読む。`fullName` / `postscriptName` / `style` は読まず、
//!   `blob()` も呼ばない（フィンガープリントに使える情報を取らない）
//! - `FontData` は書体単位なので件数は要素数で数え、同じファミリーの重複は除く（[`require_named`] と [`families_from`]）
//! - Chrome は許可をブロックしても reject せず空配列で resolve するため、0 要素のときだけ
//!   `permissions.query({name: "local-fonts"})` を見て `denied` なら `PermissionDenied`。query が無い・名前を
//!   受け付けない環境は状態不明として確定の 0 件（この確認にも期限は設けない）
//! - 例外の `message` と名前は返さない・ログに出さない（security.md A09）
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、0 件と失敗の区別、切り捨ての明示、
//! 許可拒否と失敗の区別、名前をログに出さないこと、Promise の確定まで次の開始を断ること。
//! 守らない: Chromium 以外（非対応）、許可ダイアログの応答待ちの期限（ダイアログを読む利用者を失敗にしないため設けない）、
//! 読み取り後のフォント追加・削除（再取得まで）、複数タブ、ブラウザ間・OS 間の一覧の一致。

use crate::contract::{LocalFontFamilies, families_from, require_named};
use crate::error::LocalFontsError;

/// `FontData` の要素数 `total` と各 `family` から結果を作る純関数。0 要素は呼び出し側が [`zero_result`] で扱う。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn result_from_names(
    total: usize,
    names: Vec<String>,
) -> Result<LocalFontFamilies, LocalFontsError> {
    require_named(total, families_from(names))
}

/// 0 要素で resolve したときの結果。許可状態（`permissions.query` の `state`）が `denied` なら
/// `PermissionDenied`（Chrome は拒否でも空配列で resolve する）、それ以外・不明は確定の 0 件。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn zero_result(state: Option<&str>) -> Result<LocalFontFamilies, LocalFontsError> {
    match state {
        Some("denied") => Err(LocalFontsError::PermissionDenied),
        _ => Ok(LocalFontFamilies::default()),
    }
}

/// 例外の `name` から失敗の種類を決める純関数。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn error_from_name(name: Option<&str>) -> LocalFontsError {
    match name {
        Some("NotAllowedError") => LocalFontsError::PermissionDenied,
        Some("SecurityError") => LocalFontsError::Unsupported,
        _ => LocalFontsError::Internal,
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Array, Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;

    use super::{error_from_name, result_from_names, zero_result};
    use crate::driver::bridge::{self, Outcome};
    use crate::error::LocalFontsError;

    fn get(target: &JsValue, name: &str) -> JsValue {
        Reflect::get(target, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    fn error_of(e: &JsValue) -> LocalFontsError {
        error_from_name(get(e, "name").as_string().as_deref())
    }

    /// `queryLocalFonts()` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。
    /// 呼ぶ前の失敗（`window` が無い・secure context でない・API が無い・同期例外・Promise でない戻り値）は
    /// `Err` で返し、`on_done` は呼ばない。transient activation を失わないよう、呼び出しの前に await を挟まない。
    pub(crate) fn start(on_done: impl FnOnce(Outcome) + 'static) -> Result<(), LocalFontsError> {
        let window = web_sys::window().ok_or(LocalFontsError::Unsupported)?;
        if !window.is_secure_context() {
            return Err(LocalFontsError::Unsupported);
        }
        let w: JsValue = window.into();
        let f = get(&w, "queryLocalFonts");
        if !f.is_function() {
            return Err(LocalFontsError::Unsupported);
        }
        let promise = f
            .unchecked_into::<Function>()
            .call0(&w)
            .map_err(|e| error_of(&e))?
            .dyn_into::<Promise>()
            .map_err(|_| LocalFontsError::Internal)?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(list) if Array::is_array(&list) => {
                    let arr = Array::from(&list);
                    if arr.length() == 0 {
                        let status = fandhe_platform_web::query_permission("local-fonts").await;
                        let state = status.and_then(|s| get(&s, "state").as_string());
                        zero_result(state.as_deref())
                    } else {
                        let names = arr
                            .iter()
                            .filter_map(|d| get(&d, "family").as_string())
                            .collect();
                        result_from_names(arr.length() as usize, names)
                    }
                }
                Ok(_) => Err(LocalFontsError::Internal),
                Err(e) => Err(error_of(&e)),
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の読み取り（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_read(request_id: u64) -> Result<(), LocalFontsError> {
        start(move |result| {
            bridge::SLOT.deliver(request_id, result);
            fandhe_runtime::request_repaint();
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_read, start};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::MAX_FAMILIES;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn zero_result_denied_is_permission_denied_others_are_empty_success() {
        assert_eq!(
            zero_result(Some("denied")),
            Err(LocalFontsError::PermissionDenied)
        );
        for st in [Some("granted"), Some("prompt"), None] {
            assert_eq!(zero_result(st), Ok(LocalFontFamilies::default()));
        }
    }

    #[test]
    fn all_unnamed_is_failure_not_zero() {
        assert_eq!(
            result_from_names(3, s(&["", "\u{0}"])),
            Err(LocalFontsError::Internal)
        );
    }

    #[test]
    fn dedups_cleans_and_sorts() {
        let r = result_from_names(4, s(&["B", " A\u{0} ", "A", "B"])).unwrap();
        assert_eq!(r.families, ["A", "B"]);
        assert!(!r.truncated);
    }

    #[test]
    fn truncates_over_max() {
        let names: Vec<String> = (0..=MAX_FAMILIES).map(|i| format!("f{i:05}")).collect();
        let r = result_from_names(names.len(), names).unwrap();
        assert!(r.truncated);
        assert_eq!(r.families.len(), MAX_FAMILIES);
    }

    #[test]
    fn classifies_exception_names() {
        assert_eq!(
            error_from_name(Some("NotAllowedError")),
            LocalFontsError::PermissionDenied
        );
        assert_eq!(
            error_from_name(Some("SecurityError")),
            LocalFontsError::Unsupported
        );
        for n in [Some(""), Some("TypeError"), None] {
            assert_eq!(error_from_name(n), LocalFontsError::Internal);
        }
    }
}

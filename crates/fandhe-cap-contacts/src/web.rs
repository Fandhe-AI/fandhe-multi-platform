//! contacts の Web 経路（Contact Picker API の `navigator.contacts.select()`。旧 #1223、#1511 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`start`]）を使う。
//! - 公開入口: `driver::begin_contacts` が [`begin_public`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `contact_pick_effect`（DOM 出力の画面）が [`mark_dispatched`] と [`start`] を呼び、
//!   結果を画面へ返す
//!
//! 契約（入口・開始の失敗・結果の写像・busy・discard）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! # ブラウザ側の制約
//!
//! - `select()` は transient activation を要するため、ボタン押下から続く同期区間で呼ぶ（前に `await` を挟まない）
//! - secure context・Android Chrome 系のみ。`navigator.contacts` / `select` の実在は `Reflect` で境界で確かめる（security.md A03）
//! - `select()` は `AbortSignal` を受けず、ページからピッカーを閉じられない。期限は張らない
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、キャンセル・失敗を成功へ畳まないこと、
//! Promise の確定まで次の開始を断ること。守らない: Android Chrome 系以外、複数タブの同時操作、bfcache 退避中のピッカー
//! （ブラウザが閉じる前提）、名前以外の属性。
//!
//! 読むのは `name` だけ。名前・例外の `message` は `console` 出力・送信・永続化をしない（security.md A09）。

use crate::contract::{PickedContact, validate_contact_name};
use crate::error::ContactsError;

/// 要求の組み立て・同期例外・Promise でない戻り値（公開入口。画面は「呼び出しに失敗」の案内）。
pub(crate) const START_FAILED: ContactsError = ContactsError::Internal("contact_picker start");
/// reject（公開入口は `SecurityError` を含めすべてこれ）。
pub(crate) const FAILED: ContactsError = ContactsError::Internal("contact_picker failed");
/// 画面だけが見分ける `SecurityError`（移す前の「ボタン操作・https が必要」の案内を保つ）。公開入口へは
/// [`for_public`] が [`FAILED`] に畳むため、`poll_contacts` からは返らない。
pub(crate) const SECURITY_FAILED: ContactsError =
    ContactsError::Internal("contact_picker security");

/// 例外の `name` を失敗へ写す（画面用）。どの名前でも `Cancelled` にはしない。`message` は受け取らない。
pub(crate) fn error_from_name(name: Option<&str>) -> ContactsError {
    match name {
        Some("SecurityError") => SECURITY_FAILED,
        _ => FAILED,
    }
}

/// 画面用の失敗を公開入口の契約へ寄せる（`SecurityError` を区別しない。権限ダイアログが無いため `PermissionDenied` も作らない）。
pub(crate) fn for_public(
    result: Result<PickedContact, ContactsError>,
) -> Result<PickedContact, ContactsError> {
    result.map_err(|e| if e == SECURITY_FAILED { FAILED } else { e })
}

/// resolve 値の写像。`len` は配列の長さ（配列でなければ `None`）、`first_name` は先頭の `name[0]` が文字列のときだけ `Some`。
/// 空配列（ピッカーを閉じた）は `Cancelled`。名前は加工しない（空白だけは [`validate_contact_name`] が `Internal`）。
pub(crate) fn outcome_from_selection(
    len: Option<usize>,
    first_name: Option<String>,
) -> Result<PickedContact, ContactsError> {
    match (len, first_name) {
        (None, _) => Err(ContactsError::Internal("contact_picker outcome")),
        (Some(0), _) => Err(ContactsError::Cancelled),
        (Some(_), None) => Err(ContactsError::Internal("contact_picker name")),
        (Some(_), Some(name)) => validate_contact_name(name),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_public, mark_dispatched, register_release, start};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    use super::{START_FAILED, error_from_name, for_public, outcome_from_selection};
    use crate::contract::PickedContact;
    use crate::driver::bridge;
    use crate::error::ContactsError;

    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "contacts";

    thread_local! {
        /// DOM 出力の画面のマウントごとの発送済み世代。`mark_picking` はマイクロタスクへ退避されるため、その前の再描画
        /// （連打）でも同じ要求を観測する。同じ世代を二重に発送しない（2 回目の busy が本物の結果を上書きする）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    }

    /// マウント破棄時に発送済みの記録だけを解放する。進行中の要求は取り消さない（契約。ページから閉じられない）。
    fn release_mount(mount_id: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(RELEASE_KEY, release_mount);
    }

    /// 画面の `(mount_id, generation)` を発送済みにする。既に同じ世代を発送していれば `false`（何もしない）。
    pub(crate) fn mark_dispatched(mount_id: u64, generation: u64) -> bool {
        DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation)) != Some(generation)
    }

    fn get(target: &JsValue, name: &str) -> Option<JsValue> {
        Reflect::get(target, &JsValue::from_str(name))
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
    }

    fn error_name(err: &JsValue) -> Option<String> {
        get(err, "name").and_then(|v| v.as_string())
    }

    /// resolve 値（`[{ name: [string] }]`）の型を確かめて写す。
    fn outcome_from_value(value: &JsValue) -> Result<PickedContact, ContactsError> {
        if !Array::is_array(value) {
            return outcome_from_selection(None, None);
        }
        let list: Array = value.clone().unchecked_into();
        let len = list.length() as usize;
        let first_name = (len > 0)
            .then(|| get(&list.get(0), "name"))
            .flatten()
            .filter(Array::is_array)
            .and_then(|n| n.unchecked_into::<Array>().get(0).as_string());
        outcome_from_selection(Some(len), first_name)
    }

    /// `navigator.contacts.select(['name'], { multiple: false })` を同期で呼び、確定したら `on_done` を 1 度だけ呼ぶ
    /// （`spawn_local` の中から）。呼ぶ前の失敗は `Err` で返し、`on_done` は呼ばない: 非対応・secure context の外は
    /// `Unsupported`、要求の組み立て・Promise でない戻り値は [`START_FAILED`]、同期例外は [`error_from_name`]（画面の表）。
    pub(crate) fn start(
        on_done: impl FnOnce(Result<PickedContact, ContactsError>) + 'static,
    ) -> Result<(), ContactsError> {
        let window = web_sys::window().ok_or(ContactsError::Unsupported)?;
        let navigator: JsValue = window.navigator().into();
        let contacts = get(&navigator, "contacts");
        let select = contacts
            .as_ref()
            .and_then(|c| get(c, "select"))
            .and_then(|f| f.dyn_into::<Function>().ok());
        let (Some(contacts), Some(select), true) = (contacts, select, window.is_secure_context())
        else {
            return Err(ContactsError::Unsupported);
        };
        let props = Array::of1(&JsValue::from_str("name"));
        let options = Object::new();
        Reflect::set(&options, &JsValue::from_str("multiple"), &JsValue::FALSE)
            .map_err(|_| START_FAILED)?;
        // 押下の同期チェーン内での呼び出し（transient activation の要件）。ここより前に await しない。
        let promise = select
            .call2(&contacts, &props, &options)
            .map_err(|e| error_from_name(error_name(&e).as_deref()))?
            .dyn_into::<Promise>()
            .map_err(|_| START_FAILED)?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = match JsFuture::from(promise).await {
                Ok(v) => outcome_from_value(&v),
                Err(e) => Err(error_from_name(error_name(&e).as_deref())),
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の呼び出し（`driver::begin_contacts` から）。開始の失敗は `Unsupported` 以外を [`START_FAILED`] に寄せる。
    /// 結果は id で照合して slot へ置き（discard 済みなら置かずに slot を空ける。[`bridge::settle_public`]）、
    /// `#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす（捨てた要求の確定でも起こすので、
    /// busy だった begin が次フレームで通る）。
    pub(crate) fn begin_public(request_id: u64) -> Result<(), ContactsError> {
        start(move |result| {
            bridge::settle_public(request_id, for_public(result));
            fandhe_runtime::request_repaint();
        })
        .map_err(|e| {
            if e == ContactsError::Unsupported {
                e
            } else {
                START_FAILED
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_maps_per_contract() {
        assert_eq!(
            outcome_from_selection(None, Some("A".into())),
            Err(ContactsError::Internal("contact_picker outcome"))
        );
        // 空配列はキャンセル。0 件の成功には畳まない。
        assert_eq!(
            outcome_from_selection(Some(0), None),
            Err(ContactsError::Cancelled)
        );
        assert_eq!(
            outcome_from_selection(Some(1), None),
            Err(ContactsError::Internal("contact_picker name"))
        );
        assert_eq!(
            outcome_from_selection(Some(1), Some(" ".into())),
            Err(ContactsError::Internal("contact_picker empty name"))
        );
        assert_eq!(
            outcome_from_selection(Some(2), Some(" A ".into())),
            Ok(PickedContact {
                display_name: " A ".into()
            })
        );
    }

    #[test]
    fn rejects_are_failures_and_public_hides_security() {
        for n in [
            Some("SecurityError"),
            Some("InvalidStateError"),
            Some("X"),
            None,
        ] {
            let e = error_from_name(n);
            assert!(matches!(e, ContactsError::Internal(_)));
            assert_eq!(for_public(Err(e)), Err(FAILED));
        }
        assert_eq!(error_from_name(Some("SecurityError")), SECURITY_FAILED);
        for e in [
            ContactsError::Cancelled,
            ContactsError::Unsupported,
            START_FAILED,
        ] {
            assert_eq!(for_public(Err(e)), Err(e));
        }
    }
}

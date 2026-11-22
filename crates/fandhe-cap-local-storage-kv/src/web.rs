//! local-storage-kv の Web 経路（Issue #987、親 #986。#1490 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 同期の入口 [`WebLocalStorage`]: `platform_local_storage_kv()` の wasm32 分岐が返し、ブラウザの `localStorage`（同期 API）で
//! [`Storage`](crate::Storage) を実装する。`#[fandhe::main]`（egui の canvas）のアプリと、DOM 出力のノート保存の画面
//! （`driver::storage_note_state`）の両方が使う。契約は `contract` のモジュール doc（#1492）。
//!
//! `web_sys::Storage`（JS の値。`Send` / `Sync` ではない）を保持すると `Storage: Send + Sync` を満たせないため、
//! フィールドを持たない型にして、呼び出しのたびに `window().localStorage` から取り直す。
//!
//! # キー
//!
//! キーは他の OS と同じく `validate_key` を通し、[`storage_key`] で `fandhe.storage.` を接頭辞にする
//! （desktop の `$HOME/.fandhe/` 配下に対応する名前空間）。
//!
//! # 失敗の写像（契約表 6「嘘の成功」）
//!
//! [`error_from_dom_name`] が `DOMException` の `name` を写す（`message` は転送しない、security.md A09）。
//! `window`・`localStorage` が無い・`SecurityError` は `Unsupported`、容量超過は固定文言の `Io`、その他は汎用の `Io`。
//! 未保存（`get_item` が `None`）は `Ok(None)` で失敗にしない。
//!
//! # バイト列（契約表 8「入力どおりに保存」）
//!
//! `localStorage` は文字列しか持てない。書き込みは `String::from_utf8` で厳密に変換し、非 UTF-8 は lossy 変換で黙って
//! 書き換えず `Io`（`InvalidData`）にする。値の trim・正規化はしない。
//!
//! # セキュリティ注意（A02）
//!
//! `localStorage` は平文で同一オリジンの任意のスクリプトから読める。秘密値の保存先には使わない（`fandhe-cap-secure-credential`）。

use fandhe_device::storage::StorageError;

/// `localStorage` キーの接頭辞。
const KEY_PREFIX: &str = "fandhe.storage.";
/// 非対応（`window`・`localStorage` が無い・ブラウザ設定で使えない）のときの識別子。
const UNSUPPORTED: &str = "localStorage";
/// 保存容量超過のときの案内。
const QUOTA_EXCEEDED: &str = "保存容量の上限を超えました";
/// 種別を特定できない失敗の汎用案内。
const GENERIC_FAILURE: &str = "localStorage の操作に失敗しました";

/// 検証済みのキーを実際の `localStorage` キーへ変換する純関数。
pub(crate) fn storage_key(key: &str) -> String {
    format!("{KEY_PREFIX}{key}")
}

/// 例外オブジェクトの `name` を [`StorageError`] へ写す純関数（`message` は転送しない）。
pub(crate) fn error_from_dom_name(name: Option<&str>) -> StorageError {
    match name {
        Some("QuotaExceededError") | Some("NS_ERROR_DOM_QUOTA_REACHED") => {
            StorageError::Io(std::io::Error::other(QUOTA_EXCEEDED))
        }
        Some("SecurityError") => StorageError::Unsupported(UNSUPPORTED),
        _ => StorageError::Io(std::io::Error::other(GENERIC_FAILURE)),
    }
}

/// 書き込む値を `localStorage` の文字列へ変換する純関数。非 UTF-8 は lossy に書き換えず `Io`（`InvalidData`）。
pub(crate) fn value_from_bytes(bytes: &[u8]) -> Result<String, StorageError> {
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        StorageError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "保存値が UTF-8 として不正です",
        ))
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::WebLocalStorage;

#[cfg(target_arch = "wasm32")]
mod browser {
    use fandhe_device::storage::{Storage, StorageError, validate_key};
    use js_sys::Reflect;
    use wasm_bindgen::JsValue;

    use super::{UNSUPPORTED, error_from_dom_name, storage_key, value_from_bytes};

    /// 同期の入口の Web 実装。フィールドを持たない（モジュール doc）。
    pub(crate) struct WebLocalStorage;

    /// 例外オブジェクトから `name` を取り出す（取り出せなければ汎用失敗へ倒す）。
    fn name_of(err: &JsValue) -> Option<String> {
        Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    /// 呼び出しごとに `localStorage` を取り直す。
    fn local_storage() -> Result<web_sys::Storage, StorageError> {
        web_sys::window()
            .ok_or(StorageError::Unsupported(UNSUPPORTED))?
            .local_storage()
            .map_err(|e| error_from_dom_name(name_of(&e).as_deref()))?
            .ok_or(StorageError::Unsupported(UNSUPPORTED))
    }

    impl Storage for WebLocalStorage {
        fn read(&self, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
            validate_key(key)?;
            let raw = local_storage()?
                .get_item(&storage_key(key))
                .map_err(|e| error_from_dom_name(name_of(&e).as_deref()))?;
            Ok(raw.map(String::into_bytes))
        }

        fn write(&self, key: &str, bytes: &[u8]) -> Result<(), StorageError> {
            validate_key(key)?;
            let value = value_from_bytes(bytes)?;
            local_storage()?
                .set_item(&storage_key(key), &value)
                .map_err(|e| error_from_dom_name(name_of(&e).as_deref()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io_message(e: StorageError) -> String {
        match e {
            StorageError::Io(io) => io.to_string(),
            other => panic!("Io ではない: {other:?}"),
        }
    }

    #[test]
    fn quota_exceeded_maps_to_io_error() {
        assert_eq!(
            io_message(error_from_dom_name(Some("QuotaExceededError"))),
            QUOTA_EXCEEDED
        );
        assert_eq!(
            io_message(error_from_dom_name(Some("NS_ERROR_DOM_QUOTA_REACHED"))),
            QUOTA_EXCEEDED
        );
    }

    #[test]
    fn security_error_maps_to_unsupported() {
        assert!(matches!(
            error_from_dom_name(Some("SecurityError")),
            StorageError::Unsupported(UNSUPPORTED)
        ));
    }

    #[test]
    fn unknown_or_missing_name_is_generic_io_error() {
        assert_eq!(io_message(error_from_dom_name(None)), GENERIC_FAILURE);
        assert_eq!(
            io_message(error_from_dom_name(Some("SomethingElse"))),
            GENERIC_FAILURE
        );
    }

    #[test]
    fn storage_key_has_fandhe_prefix() {
        assert_eq!(
            storage_key("storage_note.txt"),
            "fandhe.storage.storage_note.txt"
        );
    }

    #[test]
    fn value_keeps_whitespace_and_rejects_non_utf8() {
        let value = "  前後に空白 \n改行入り  ";
        assert_eq!(value_from_bytes(value.as_bytes()).unwrap(), value);
        match value_from_bytes(&[0xff, 0xfe]) {
            Err(StorageError::Io(io)) => assert_eq!(io.kind(), std::io::ErrorKind::InvalidData),
            other => panic!("{other:?}"),
        }
    }
}

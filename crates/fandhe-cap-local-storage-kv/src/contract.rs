//! local-storage-kv の契約。キー・値の保存口（`Storage`）・ファイル実装（`FsStorage`）・保存先（`DataDir`）は、
//! secure-credential・file-watch・quick-settings-tile・wallpaper-set など OS に触れずに複数機能が使うため
//! `fandhe-device` に置いたままで、ここから再公開する（`consumer-app-structure.md` §8）。
//! 保存先の解決（OS ごとの既定の場所）は [`crate::data_dir`] が持つ。
//!
//! # 公開入口の型（#1490 で変えた）
//!
//! [`crate::platform_local_storage_kv`] は全 OS とも `Result<Box<dyn Storage>, LocalStorageKvError>` を返す
//! （#1490 で `Result<FsStorage, _>` から変えた。破壊的変更）。OS ごとに具体型を変えず、利用者のコードを全 OS で同じに書けるようにする。
//! 呼び出し側は [`Storage`] の `read` / `write` だけを使う。
//!
//! # Web（`localStorage`、#1490。実装は `web.rs`）
//!
//! - [`Storage`] は `Send + Sync` のまま緩めない。Web の実装は `web_sys::Storage`（JS の値）を保持せず、フィールドを持たない型にして
//!   呼び出しごとに `window().localStorage` を取り直す
//! - キーは他の OS と同じく [`validate_key`] を通し、`fandhe.storage.` を接頭辞にして `localStorage` のキーにする
//! - `localStorage` は文字列しか持てないため、値は UTF-8 の文字列として保存する。非 UTF-8 の値の書き込みは `Err` にし、
//!   lossy に書き換えて成功にしない（読み出しは保存した文字列のバイト列を返す）
//! - 未保存は `Ok(None)`。`window` や `localStorage` が取れない（プライベートモード・ブラウザ設定の `SecurityError` 等）は
//!   `Unsupported`、容量超過（`QuotaExceededError`）・その他の例外は `Io` にし、成功へ畳まない。例外の `message` と値は
//!   画面・ログへ出さない（security.md A09）
//! - `localStorage` は平文で同一オリジンの任意のスクリプトから読める。秘密値の保存先には使わない（`fandhe-cap-secure-credential`）

pub use fandhe_device::DataDir;
pub use fandhe_device::storage::{FsStorage, Storage, validate_key};

//! cloud-kv-sync（iCloud のキー値同期）の機能 crate（REQ-21 / TASK-21.4）。iOS は `NSUbiquitousKeyValueStore`。
//! macOS は対応表で保留、ほかの OS は対象外で `Unsupported` を返す。
//! 呼び出し元は `fandhe-gallery` の画面登録（effect `cloud_kv_sync_edit_effect`）。契約は `contract`。
//! 画面の状態型を参照してよいのは `driver` だけ。

// unsafe は iOS の FFI（`ios.rs`）に限る。
#![cfg_attr(not(target_os = "ios"), forbid(unsafe_code))]
#![cfg_attr(target_os = "ios", deny(unsafe_code))]

mod contract;
pub mod driver;
mod error;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_os = "ios", test))]
mod keys_wire;

pub use contract::*;
pub use driver::platform_cloud_kv_sync;
pub use error::CloudKvSyncError;

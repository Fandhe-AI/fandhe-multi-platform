//! cloud-kv-sync（iCloud のキー値同期）の機能 crate（REQ-21 / TASK-21.4）。
//! iOS・macOS は対応表で保留、ほかの OS は対象外で、どの OS も `Unsupported` を返す。
//! 呼び出し元は `fandhe-gallery` の画面登録（effect `cloud_kv_sync_edit_effect`）。契約は `contract`。
//! 画面の状態型を参照してよいのは `driver` だけ。

#![forbid(unsafe_code)]

mod contract;
pub mod driver;
mod error;

pub use contract::*;
pub use driver::platform_cloud_kv_sync;
pub use error::CloudKvSyncError;

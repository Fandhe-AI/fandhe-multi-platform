//! Android 向けファイルの関連付け受信のスタブ（Issue #451）。
//! `crates/fandhe-cap-file-association/src/driver.rs::platform` の Android 経路から呼ばれ、今は `Unsupported` を返す
//! （成功を装うダミーにはしない）。
//!
//! 実装の形は `docs/architecture/android-file-association-read.md` が正。別プロセスの読み手が読み、本体は
//! 名前・サイズ・先頭だけを受けて `FileInbox::record_read`・`record_failure` で記録する（fd を Rust へ渡さない）。
//! 本ファイルの `implementation()` のシグネチャは変えない（dispatch は触らない）。

use crate::contract::{FileAssociation, UnsupportedFileAssociation};

/// Android の実装を返す。実装が入るまで `Unsupported`。
pub(crate) fn implementation() -> &'static dyn FileAssociation {
    &UnsupportedFileAssociation
}

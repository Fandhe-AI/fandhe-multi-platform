//! environment-sensors の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ。
//! 表示文言に OS の文言を持たない（ログ・`Debug` に出さない契約）。

/// environment-sensors の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EnvironmentSensorsError {}

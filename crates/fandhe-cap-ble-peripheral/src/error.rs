//! ble-peripheral の失敗の種類。画面の状態型に依存しないよう、機能 crate ごとに持つ。
//! 表示文言は固定で、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// ble-peripheral の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BlePeripheralError {
    /// 内部エラー。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// このプラットフォームでは使えない。
    #[error("このプラットフォームでは未対応です: ble-peripheral")]
    Unsupported,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                BlePeripheralError::Internal("ble-peripheral"),
                "内部エラーが発生しました: ble-peripheral",
            ),
            (
                BlePeripheralError::Unsupported,
                "このプラットフォームでは未対応です: ble-peripheral",
            ),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

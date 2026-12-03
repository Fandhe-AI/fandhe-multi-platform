//! tilt-motion の失敗の種類。画面の状態型にも `fandhe-device` にも依存しないよう、機能 crate ごとに持つ（Issue #1183）。
//! 表示文言は移行前の `DeviceError` と同じ書き出しで、OS の文言は持たない（ログ・`Debug` に出さない契約）。

/// tilt-motion の失敗。使うバリアントだけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TiltMotionError {
    /// `DeviceError::Unsupported` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
    /// `DeviceError::Internal` に相当する。呼び出し側が固定の識別子を渡す。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
    /// 値がまだ届いていない（購読の直後・ページが非表示の間・Android の `Activity` が前面に無い間・iOS の背景との行き来の直後・
    /// Windows のセンサが値を返さない間）。
    /// 少し後に読み直せば値が返りうる。返す条件は [`crate::Motion`] の doc の「Web（wasm32）」「Android」「iOS」「Windows」節。
    #[error("傾きの値がまだ届いていません")]
    NoReading,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_fixed() {
        for (e, expected) in [
            (
                TiltMotionError::Unsupported("motion"),
                "このプラットフォームでは未対応です: motion",
            ),
            (
                TiltMotionError::Internal("motion"),
                "内部エラーが発生しました: motion",
            ),
            (TiltMotionError::NoReading, "傾きの値がまだ届いていません"),
        ] {
            assert_eq!(e.to_string(), expected);
        }
    }
}

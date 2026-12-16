//! 集中モード・おやすみモードの状態の契約。「いま集中モード中か」を
//! 1 つの `bool` で取得するための橋渡しで、機能 crate の
//! `driver.rs` が間隔つきで [`FocusStatusSource::read`] を呼ぶ
//! （pull 型。OS の変更通知は購読しない）。
//!
//! # 契約
//!
//! - 結果は `bool` か `FocusModeStatusError`。失敗・非対応・許可の待ち・拒否で
//!   「オフ」を返さない（`device-bridge-contracts.md`「6. 嘘の成功」）
//! - **三値**（契約表 10）: 「読めた」「非対応（`Unsupported`）」「失敗（`Internal`）」。
//!   許可の要る OS（iOS）は失敗に「拒否」「応答待ち」を足す（下の「許可」）。利用者のキャンセルは無い
//! - driver・画面は購読・保留中の要求・世代を持たないので、古い世代の完了・期限・キャンセルの
//!   問題は構造上起きない（契約表 1・2・3 は該当なし）
//! - 集中モードの状態は在席状況にあたるため、ログへ出さない
//! - 「変更に追従」は最大 [`READ_INTERVAL`] + 1 フレームで反映される、と読み替える
//!
//! # 許可（iOS）
//!
//! 集中モードと通知の 2 つの許可を 1 つとして扱う（OS が両方を求める。欠けたままの `false` は信じない）。
//! どちらかが拒否なら「拒否」、どちらかが未決定なら下の「要求」「応答待ち」に従う。
//! どちらの許可も `read` のたびに OS から読み、写しを持たない（設定アプリでの変更は次の `read` に出る）。
//! 通知の許可は OS の応答を上限つき（200 ms）で待ち、上限までに応答が無ければ `Internal`（古い値で成功にしない）。
//!
//! - 要求: 許可が未決定のときの最初の `read` が OS の要求を非同期に出し、すぐ戻る。
//!   要求はプロセス全体で一度だけで、拒否の後も出し直さない（設定アプリへ案内する）
//! - 応答を待つ間の `read`: 「応答待ち」の失敗を返す。画面は読み取り中と出す
//! - 応答の後の `read`: 許可なら状態、拒否・制限なら「拒否」。応答後も未決定なら `Internal`
//! - 画面を離れても要求は取り消さない（OS に取り消しが無い）。要求の状態は driver・画面ではなく
//!   ネイティブ側の一度きりの印だけが持ち、戻った後の `read` は OS の現在の許可状態を読み直す。
//!   戻っても要求は出し直さない。設定アプリでの変更も次の `read` で反映される
//!
//! # 守る範囲と守らない範囲（契約表 11）
//!
//! 守る: 嘘の「オフ」を出さないこと（失敗・非対応・前回値の使い回しをしない）、1 プロセス内の取得。
//! 守らない: 反映の遅れ（最大 1 秒 + 1 フレーム。許可の応答の反映も同じ）、OS 間で「集中モード」の意味が違うこと
//! （Android は割り込みフィルタ、Windows は Focus セッション、iOS はアプリから見た値で、集中モードがこのアプリの通知を
//! 許していれば「オフ」）、フィルタの種類の区別、
//! 複数プロセス間の食い違い。

use std::time::Duration;

use crate::error::FocusModeStatusError;

/// 画面側が OS を読み直す間隔。
pub const READ_INTERVAL: Duration = Duration::from_secs(1);

/// 集中モードの状態を 1 回読む。UI スレッドで同期に呼ばれるため短時間で戻ること。
pub trait FocusStatusSource: Send + Sync {
    /// 現在、集中モードがオンなら `true`。失敗後に直前の値を返し続けてはならない。
    fn read(&self) -> Result<bool, FocusModeStatusError>;
}

/// 常に非対応を返す実装（Windows・Android・iOS 以外の dispatch 先）。
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedFocusStatus;

impl FocusStatusSource for UnsupportedFocusStatus {
    fn read(&self) -> Result<bool, FocusModeStatusError> {
        Err(FocusModeStatusError::Unsupported)
    }
}

/// ネイティブ層（Android の JNI・iOS の C ABI）が返す `i32` を契約の値へ写す。SSOT。
///
/// - `0`: オフ / `1`: オン
/// - `-2`: この OS 版では取れない（`Unsupported`）
/// - `-3`: 許可なし（`PermissionDenied`）。iOS だけが返す（許可待ちは `ios.rs` が決める）
/// - `-1` とそれ以外（未定義コード）: `Internal`（成功にしない）
pub fn focus_from_code(code: i32) -> Result<bool, FocusModeStatusError> {
    match code {
        0 => Ok(false),
        1 => Ok(true),
        -2 => Err(FocusModeStatusError::Unsupported),
        -3 => Err(FocusModeStatusError::PermissionDenied),
        _ => Err(FocusModeStatusError::Internal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_never_succeeds() {
        assert!(matches!(
            UnsupportedFocusStatus.read(),
            Err(FocusModeStatusError::Unsupported)
        ));
    }

    #[test]
    fn codes_map_to_bool() {
        assert!(!focus_from_code(0).unwrap());
        assert!(focus_from_code(1).unwrap());
    }

    #[test]
    fn sentinel_and_undefined_codes_never_succeed() {
        assert!(matches!(
            focus_from_code(-2),
            Err(FocusModeStatusError::Unsupported)
        ));
        assert!(matches!(
            focus_from_code(-3),
            Err(FocusModeStatusError::PermissionDenied)
        ));
        for c in [-1, 2, -4, -5, i32::MIN, i32::MAX] {
            assert!(
                matches!(focus_from_code(c), Err(FocusModeStatusError::Internal)),
                "{c}"
            );
        }
    }
}

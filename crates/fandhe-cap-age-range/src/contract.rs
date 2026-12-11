//! 年齢区分の確認の契約（対応表 `docs/device/capabilities/age-range.json`）。
//!
//! 区切りの年齢 [`AGE_GATES`] で OS に年齢区分の共有を 1 回求め、返った区分（下限・上限）と申告の方法を返す。
//! 生年月日・年齢そのもの・結果の保存・保護者の承認依頼・同意撤回の受信は扱わない。
//! [`AgeRange::request`] は OS の共有確認に利用者が答えるまでブロックし、期限を掛けない（推測タイマーを置かない）。
//! 呼び出し側（`driver`）はワーカースレッドから呼ぶ。
//!
//! - 成功: 共有された（[`AgeRangeOutcome::Shared`]）。下限・上限の `None` を埋めない
//! - キャンセル: 共有されなかった（[`AgeRangeOutcome::NotShared`]。`declinedSharing`・`notAvailable`・`declinedOnboarding`）
//! - 非対応: [`AgeRangeError::Unsupported`]。失敗: [`AgeRangeError::Internal`]（OS のエラー名）
//!
//! 守らない範囲: 地域の法令による区切りの上書きの解釈、共有確認の表示有無、結果を出した後の区分の変化、複数プロセス。

use crate::error::AgeRangeError;

/// 問い合わせる区切りの年齢（最大 3 つ・各幅 2 年以上は OS の制約）。
pub const AGE_GATES: [u8; 3] = [13, 16, 18];

/// 申告の方法。方法は後から足しうる（Android の Play Age Signals の `ageRangeSource` など）ため `non_exhaustive`。
/// crate の外の `match` には `_` の腕が要る。
///
/// ```compile_fail,E0004
/// use fandhe_cap_age_range::Declaration;
/// fn text(d: Declaration) -> &'static str {
///     match d {
///         Declaration::SelfDeclared => "本人",
///         Declaration::GuardianDeclared => "保護者",
///         Declaration::Confirmed => "確認済み",
///         Declaration::Unknown => "不明",
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Declaration {
    /// 本人の申告。
    SelfDeclared,
    /// 保護者の申告。
    GuardianDeclared,
    /// OS が確認済み（本人確認書類・支払い方法などの別の方法）。
    Confirmed,
    /// OS が方法を返さなかった、または未知の方法。
    Unknown,
}

/// 問い合わせの結果。結果は後から足しうる（Android の「保護者の承認待ち」・地域の法令による追加の確認など、
/// 共有とも拒否とも言えない区分）ため `non_exhaustive`。crate の外の `match` には `_` の腕が要る。
/// 区切りの年齢は利用者が選ぶ形にせず [`AGE_GATES`] で固定する（対応表の note と同じ範囲）。
///
/// ```compile_fail,E0004
/// use fandhe_cap_age_range::AgeRangeOutcome;
/// fn shared(o: AgeRangeOutcome) -> bool {
///     match o {
///         AgeRangeOutcome::Shared { .. } => true,
///         AgeRangeOutcome::NotShared(_) => false,
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AgeRangeOutcome {
    /// 共有された。`None` は OS が境界を返さなかったこと。
    Shared {
        /// 下限の年齢。
        lower: Option<u8>,
        /// 上限の年齢。
        upper: Option<u8>,
        /// 申告の方法。
        declaration: Declaration,
    },
    /// 共有されなかった（キャンセル）。中身は OS の理由の名前。
    NotShared(&'static str),
}

/// 年齢区分を 1 回問い合わせる。ワーカースレッドから呼ぶ（利用者の応答までブロックする）。
pub trait AgeRange: Send + Sync {
    /// [`AGE_GATES`] で 1 回問い合わせる。
    fn request(&self) -> Result<AgeRangeOutcome, AgeRangeError>;
}

/// 非対応環境用。常に `Unsupported`。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedAgeRange;

impl AgeRange for UnsupportedAgeRange {
    fn request(&self) -> Result<AgeRangeOutcome, AgeRangeError> {
        Err(AgeRangeError::Unsupported)
    }
}

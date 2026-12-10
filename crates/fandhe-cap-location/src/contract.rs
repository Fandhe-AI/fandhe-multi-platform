//! 位置情報（測位）の抽象。
//!
//! `Motion` と同じ継続 push 型（束 `continuous-push`）で、最新の測位結果だけを
//! 保持する共有状態 [`SharedLocation`] を持つ。「まだ 1 度も測位できていない」と
//! 「(0, 0) に測位できた」は型で区別する契約とし、既定値としての `(0.0, 0.0)` は
//! 一切持たない（実在座標のため、`Motion` の `(0.0, 0.0)` 初期値と違って偽装の
//! 余地を作らない）。
//!
//! 書き手（OS ごとの実測位）が [`SharedLocation::push_fix`] / [`SharedLocation::push_failure`] を呼ぶ。
//! 読み手は [`Location::last_fix`] のみで、OS ごとの差異を意識しない。書き手は OS ごとに次のとおり。
//!
//! - Windows: 本 crate の `windows.rs`（プロセス内の `Geolocator`。ワーカーが世代つきで書く `push_at`）
//! - iOS・macOS: 本 crate の `apple.rs`（CoreLocation の delegate から push する）
//! - Android: 本 crate の `android.rs`（`LocationManager` の JNI コールバックから push する）
//! - Linux: 本 crate の `driver.rs` が初回に `push_failure(LocationFailure::Unsupported)` を 1 回入れる
//!   （ダミー座標へフォールバックしない）
//! - wasm32: 本 crate の `web.rs` が
//!   `navigator.geolocation.watchPosition` の結果を push する（購読はページに 1 本で、DOM 出力の画面と共有する）。
//!   `PositionError.code` は 1 → `PermissionDenied`、3 → `Timeout`、2・その他 → `Failed` へ写し、`geolocation` が無い・
//!   非 secure context・`watchPosition` の起動失敗は `Unsupported` を入れる。Web には位置情報サービスの無効を区別する
//!   API が無いため `ServiceDisabled` は入れない。`pagehide` で購読を外して「取得中」へ戻し（最後の座標を返し続けない）、
//!   `pageshow` で購読し直す

use std::sync::{Arc, Mutex};
use std::time::Duration;

use web_time::Instant;

use crate::error::LocationError;

/// 測位結果。緯度・経度は WGS84 の度、`accuracy_m` は水平精度（メートル）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fix {
    /// 緯度（度、`-90.0..=90.0`）。
    pub latitude_deg: f64,
    /// 経度（度、`-180.0..=180.0`）。
    pub longitude_deg: f64,
    /// 水平精度（メートル、有限かつ `0.0` 以上）。
    pub accuracy_m: f64,
}

/// 測位が失敗した理由。`LocationError` への写像は `failure_to_device_error` が持ち、
/// [`Location::last_fix`] がそれを通して返す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationFailure {
    /// ユーザー・OS が位置情報の利用を拒否した。
    PermissionDenied,
    /// OS 設定で位置情報サービス自体が無効化されている。
    ServiceDisabled,
    /// 測位がタイムアウトした。
    Timeout,
    /// 現在のプラットフォームでは未対応。
    Unsupported,
    /// 上記以外の失敗（初期化不能・OS の操作の失敗等）。
    Failed,
}

/// 位置情報の契約（`Motion` と同じくスレッド間で共有されうるため `Send + Sync`）。
pub trait Location: Send + Sync {
    /// 最新の測位結果を返す。**まだ 1 度も測位できていなければ `Ok(None)`**
    /// （`(0.0, 0.0)` を「未取得」の代用にしない、モジュール doc 参照）。
    ///
    /// 期限は持たない。OS から何も届かなければ `Ok(None)` が続く（Windows だけは測位 1 回ごとに
    /// 30 秒の期限を持ち、超えると `Err(LocationError::Timeout)` になって測位を続ける）。
    /// 待ちは呼び出し側の経過時間で測る。受信からの鮮度は [`SharedLocation::fix_age`] で見る。
    /// 1 回だけ取るなら [`crate::begin_location`] を使う（期限つき）。
    fn last_fix(&self) -> Result<Option<Fix>, LocationError>;
}

/// 測位状態。「未取得」「測位できた」「失敗した」を型で区別する
/// （[`SharedLocation`] の内部表現）。
#[derive(Debug, Clone, Copy, PartialEq)]
enum LocationStatus {
    Waiting,
    /// 測位できた結果と、受け取った時刻（経過時間の表示用、[`SharedLocation::fix_age`]）。
    Fixed(Fix, Instant),
    Failed(LocationFailure),
}

/// 最新の測位結果だけを保持する共有状態（`DummyMotion` の `Arc<Mutex<..>>` と同型）。
/// 書き手（OS 別の実装）は [`push_fix`](Self::push_fix) / [`push_failure`](Self::push_failure)
/// を、読み手は [`Location`] 経由で [`last_fix`](Location::last_fix) のみを呼ぶ。
#[derive(Clone)]
pub struct SharedLocation(Arc<Mutex<Inner>>);

struct Inner {
    status: LocationStatus,
    /// 1 回取得（`driver.rs` の `begin_location`）の見張り。`Some` の間、最初に届いた有効な `Fix` と受信時刻を
    /// 中に残す（後の `Fix` で上書きされても、期限内に届いた最初の値を返すため）。
    first_fix: Option<Option<(Fix, Instant)>>,
    /// 書き手の世代（Windows だけが使う、`docs/architecture/windows-location.md` 3.1）。
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    epoch: u64,
}

impl SharedLocation {
    /// 初期状態は「未取得」（`Waiting`）。
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Inner {
            status: LocationStatus::Waiting,
            first_fix: None,
            epoch: 0,
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // 他所の panic に由来する poison を呼び出し側へ伝播させない
        // （coding-rust.md: unwrap/expect を本実装コードで使わない方針）。
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 1 回取得の見張りを始め直す（前の見張りで残した `Fix` は捨てる）。`driver.rs` の begin が slot のロックの内側で呼ぶ。
    pub(crate) fn watch_first_fix(&self) {
        self.lock().first_fix = Some(None);
    }

    /// 1 回取得の判定材料。見張り始めてから届いた最初の `Fix` と受信時刻があればそれ、なければ現在の失敗か `Ok(None)`。
    pub(crate) fn first_fix_or_failure(&self) -> Result<Option<(Fix, Instant)>, LocationError> {
        let inner = self.lock();
        match (inner.first_fix, inner.status) {
            (Some(Some(first)), _) => Ok(Some(first)),
            (_, LocationStatus::Failed(failure)) => Err(failure_to_device_error(failure)),
            _ => Ok(None),
        }
    }

    /// 測位結果を書き込む。範囲外・非有限値は保存せず [`LocationFailure::Failed`] へ
    /// 倒す（`DummyMotion::set` の `clamp_finite` と同じ fail-safe。OS・橋渡し側が
    /// 異常値を push しても下流へそのまま伝播させない、security.md A08）。
    pub fn push_fix(&self, fix: Fix) {
        self.lock().set_fix(fix);
    }

    /// 失敗を書き込む。保持していた `Fix` は破棄する（権限拒否後に古い座標を
    /// 返さないため、モジュール doc・§3.1 参照）。
    pub fn push_failure(&self, failure: LocationFailure) {
        self.lock().status = LocationStatus::Failed(failure);
    }

    /// 世代を 1 進めて「取得中」へ戻し、新しい世代を返す（Windows の開始・再起動）。
    #[cfg(any(target_os = "windows", test))]
    pub(crate) fn begin_epoch(&self) -> u64 {
        let mut inner = self.lock();
        inner.epoch += 1;
        inner.status = LocationStatus::Waiting;
        inner.epoch
    }

    /// 世代を 1 進めるだけ（Windows の停止）。戻った後、前の世代の結果は書かれない。
    #[cfg(any(target_os = "windows", test))]
    pub(crate) fn advance_epoch(&self) {
        self.lock().epoch += 1;
    }

    /// `epoch` が今の世代のときだけ書き、書いたかを返す（照合と書き込みは同じロックの内側）。
    #[cfg(any(target_os = "windows", test))]
    pub(crate) fn push_at(&self, epoch: u64, result: Result<Fix, LocationFailure>) -> bool {
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return false;
        }
        match result {
            Ok(fix) => inner.set_fix(fix),
            Err(failure) => inner.status = LocationStatus::Failed(failure),
        }
        true
    }

    /// 「未取得」へ戻す。明示的な再試行でドライバを再起動する直前に呼ぶ契約
    /// （本 crate の `driver.rs::restart_location` の Android・Apple の経路参照。
    /// 古い失敗・座標を保持したまま再起動すると、新ドライバが初回結果を出す前に
    /// 画面が旧結果へ一瞬戻ってしまうため、先に「取得中」へ倒す）。
    pub fn reset_to_waiting(&self) {
        self.lock().status = LocationStatus::Waiting;
    }

    /// 現在の `Fix` を受け取ってからの経過時間。`Fix` を持たない（未取得・失敗）ときは `None`。
    /// 画面が「位置の受信: N 秒前」を出すための値（鮮度の判定には使わない）。
    pub fn fix_age(&self) -> Option<Duration> {
        match self.lock().status {
            LocationStatus::Fixed(_, at) => Some(at.elapsed()),
            _ => None,
        }
    }
}

impl Inner {
    fn set_fix(&mut self, fix: Fix) {
        self.status = if is_valid_fix(fix) {
            let now = Instant::now();
            if let Some(first @ None) = &mut self.first_fix {
                *first = Some((fix, now));
            }
            LocationStatus::Fixed(fix, now)
        } else {
            LocationStatus::Failed(LocationFailure::Failed)
        };
    }
}

/// 緯度・経度・精度が実在しうる範囲内かつ有限であるかを検証する純関数。
///
/// Web 経路（本 crate の `web.rs`）も `navigator.geolocation` から
/// 得た座標を同じ基準で検証するため `pub` にする（検証ロジックの SSOT を本関数に一本化する）。
pub fn is_valid_fix(fix: Fix) -> bool {
    fix.latitude_deg.is_finite()
        && (-90.0..=90.0).contains(&fix.latitude_deg)
        && fix.longitude_deg.is_finite()
        && (-180.0..=180.0).contains(&fix.longitude_deg)
        && fix.accuracy_m.is_finite()
        && fix.accuracy_m >= 0.0
}

impl Default for SharedLocation {
    fn default() -> Self {
        Self::new()
    }
}

/// [`LocationFailure`] を [`LocationError`] へ写す（[`Location::last_fix`] が返す失敗の写像の SSOT）。
fn failure_to_device_error(failure: LocationFailure) -> LocationError {
    match failure {
        LocationFailure::PermissionDenied => LocationError::PermissionDenied,
        LocationFailure::ServiceDisabled => LocationError::Disabled("location"),
        LocationFailure::Timeout => LocationError::Timeout,
        LocationFailure::Unsupported => LocationError::Unsupported,
        LocationFailure::Failed => LocationError::Internal("location"),
    }
}

impl Location for SharedLocation {
    fn last_fix(&self) -> Result<Option<Fix>, LocationError> {
        match self.lock().status {
            LocationStatus::Waiting => Ok(None),
            LocationStatus::Fixed(fix, _) => Ok(Some(fix)),
            LocationStatus::Failed(failure) => Err(failure_to_device_error(failure)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_fix() -> Fix {
        Fix {
            latitude_deg: 35.0,
            longitude_deg: 139.0,
            accuracy_m: 10.0,
        }
    }

    #[test]
    fn initial_last_fix_is_ok_none() {
        let shared = SharedLocation::new();
        assert_eq!(shared.last_fix().unwrap(), None);
    }

    #[test]
    fn push_fix_then_last_fix_returns_fix() {
        let shared = SharedLocation::new();
        shared.push_fix(valid_fix());
        assert_eq!(shared.last_fix().unwrap(), Some(valid_fix()));
    }

    #[test]
    fn push_failure_permission_denied_maps_and_discards_fix() {
        let shared = SharedLocation::new();
        shared.push_fix(valid_fix());
        shared.push_failure(LocationFailure::PermissionDenied);
        assert!(matches!(
            shared.last_fix(),
            Err(LocationError::PermissionDenied)
        ));
    }

    #[test]
    fn push_failure_service_disabled_maps_to_disabled() {
        let shared = SharedLocation::new();
        shared.push_failure(LocationFailure::ServiceDisabled);
        assert!(matches!(
            shared.last_fix(),
            Err(LocationError::Disabled("location"))
        ));
    }

    #[test]
    fn push_failure_timeout_maps_to_timeout() {
        let shared = SharedLocation::new();
        shared.push_failure(LocationFailure::Timeout);
        assert!(matches!(shared.last_fix(), Err(LocationError::Timeout)));
    }

    #[test]
    fn first_fix_is_kept_while_later_fixes_overwrite_status() {
        let shared = SharedLocation::new();
        shared.push_fix(valid_fix());
        // 見張る前の Fix は 1 回取得の結果にしない。
        shared.watch_first_fix();
        assert!(matches!(shared.first_fix_or_failure(), Ok(None)));
        shared.push_fix(valid_fix());
        let Ok(Some((_, first_at))) = shared.first_fix_or_failure() else {
            panic!("見張り後の最初の Fix が残る");
        };
        shared.push_fix(Fix {
            latitude_deg: 1.0,
            ..valid_fix()
        });
        assert!(
            matches!(shared.first_fix_or_failure(), Ok(Some((f, at))) if f == valid_fix() && at == first_at)
        );
    }

    #[test]
    fn push_failure_unsupported_does_not_become_success_or_waiting() {
        let shared = SharedLocation::new();
        shared.push_failure(LocationFailure::Unsupported);
        assert!(matches!(shared.last_fix(), Err(LocationError::Unsupported)));
    }

    #[test]
    fn push_fix_rejects_out_of_range_and_nan() {
        let shared = SharedLocation::new();
        shared.push_fix(Fix {
            latitude_deg: 999.0,
            longitude_deg: 0.0,
            accuracy_m: 0.0,
        });
        assert!(matches!(shared.last_fix(), Err(LocationError::Internal(_))));

        let shared = SharedLocation::new();
        shared.push_fix(Fix {
            latitude_deg: f64::NAN,
            longitude_deg: 0.0,
            accuracy_m: 0.0,
        });
        assert!(matches!(shared.last_fix(), Err(LocationError::Internal(_))));

        let shared = SharedLocation::new();
        shared.push_fix(Fix {
            latitude_deg: 0.0,
            longitude_deg: 0.0,
            accuracy_m: -1.0,
        });
        assert!(matches!(shared.last_fix(), Err(LocationError::Internal(_))));
    }

    #[test]
    fn zero_zero_fix_is_distinguishable_from_waiting() {
        // 受入 2: 「未取得」と「(0, 0)」を型で区別する。
        let shared = SharedLocation::new();
        assert_eq!(shared.last_fix().unwrap(), None);
        shared.push_fix(Fix {
            latitude_deg: 0.0,
            longitude_deg: 0.0,
            accuracy_m: 5.0,
        });
        assert_eq!(
            shared.last_fix().unwrap(),
            Some(Fix {
                latitude_deg: 0.0,
                longitude_deg: 0.0,
                accuracy_m: 5.0
            })
        );
    }

    #[test]
    fn reset_to_waiting_clears_fix_and_failure() {
        let shared = SharedLocation::new();
        shared.push_fix(valid_fix());
        shared.reset_to_waiting();
        assert_eq!(shared.last_fix().unwrap(), None);

        shared.push_failure(LocationFailure::PermissionDenied);
        shared.reset_to_waiting();
        assert_eq!(shared.last_fix().unwrap(), None);
    }
}

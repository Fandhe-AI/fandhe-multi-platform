//! notification の Web 経路（Web Notifications API の `Notification`。旧 #1007、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（`browser::start`）を使う。
//! - 公開入口: `driver::begin_notification` の wasm32 分岐が [`begin_notify`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `notification_send_effect`（DOM 出力の画面）が `start` を呼び、結果を画面へ返す
//!
//! 契約（権限状態ごとの流れ・結果の写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。
//!
//! - `requestPermission()` は押下に続く同期区間で呼ぶ（user activation 要件。前に `await` を挟まない）
//! - `Shown` は返さない。`new Notification` の生成成功はブラウザが OS へ渡したことしか表さず、`show` イベントも
//!   OS の通知設定（集中モード等）での抑止を確かめられないため `Submitted` に留める（iOS 実装と同じ判断）
//! - 権限ダイアログに期限は張らない。`pagehide` やタブ切り替えで閉じられても Promise は `default` 等で確定する
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた要求・古い要求の結果を新しい要求へ結びつけない）、捨てた要求・破棄済みマウントの要求は
//! 後から許可されても通知を作らないこと、失敗を成功へ畳まないこと、Promise の確定まで次の開始を断ること。
//! タイトル・本文・例外の `message` はログにも画面にも出さない（security.md A09。例外は `name` だけを見る）。
//! 守らない: 通知が実際に表示されたか、複数タブ間の一致、権限の Promise が確定しない場合の期限。

use crate::contract::NotifyOutcome;
use crate::error::NotificationError;

/// 結果（`driver::bridge::Outcome` と同じ形）。
pub(crate) type Outcome = Result<NotifyOutcome, NotificationError>;

/// `requestPermission()` が解決した値を結果へ写す。`granted` は通知の作成へ進む合図として `None`。
/// 未知の値は成功にもキャンセルにも倒さず失敗にする。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn outcome_from_permission(value: &str) -> Option<Outcome> {
    match value {
        "granted" => None,
        "denied" => Some(Err(NotificationError::PermissionDenied("notification"))),
        "default" => Some(Ok(NotifyOutcome::Cancelled)),
        _ => Some(Err(NotificationError::Internal("notification permission"))),
    }
}

/// `new Notification(..)` が投げた例外の `name` を失敗へ写す（`message` は読まない）。
/// 対応していない環境（Chrome Android 等）は `TypeError: Illegal constructor` を投げる。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn error_from_construct_name(name: Option<&str>) -> NotificationError {
    match name {
        Some("TypeError") => NotificationError::Unsupported("notification"),
        _ => NotificationError::Internal("notification show"),
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Promise, Reflect};
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Notification, NotificationOptions, NotificationPermission};

    use super::{Outcome, error_from_construct_name, outcome_from_permission};
    use crate::contract::{NotificationRequest, NotifyOutcome};
    use crate::driver::bridge;
    use crate::error::NotificationError;

    /// `target[name]` が呼び出し可能な関数として実在するか（型に現れない JS 側の実態を境界で確かめる、security.md A03）。
    fn has_function(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name)).is_ok_and(|v| v.is_function())
    }

    /// `new Notification` を作る。成功は `Submitted`（モジュール doc）、例外は `name` で写す。
    fn show(request: &NotificationRequest) -> Outcome {
        let options = NotificationOptions::new();
        options.set_body(request.body());
        match Notification::new_with_options(request.title(), &options) {
            Ok(_) => Ok(NotifyOutcome::Submitted),
            Err(err) => {
                let name = Reflect::get(&err, &JsValue::from_str("name"))
                    .ok()
                    .and_then(|v| v.as_string());
                Err(error_from_construct_name(name.as_deref()))
            }
        }
    }

    /// 呼び出し時点の `Notification.permission` で分けて通知を 1 件依頼し、確定したら `on_done` を 1 度だけ呼ぶ。
    /// `granted`・`denied` はその場で、`default` は `requestPermission()` の解決後に `spawn_local` の中から呼ぶ。
    /// 解決が `granted` でも `wanted()` が偽（捨てた要求・破棄済みマウント）なら通知を作らず `Ok(Cancelled)` で確定する
    /// （受け取り手はいない。slot を確定させて次の開始を通すため）。
    /// 呼ぶ前の失敗（secure context でない・API が無い・同期例外・Promise を返さない実装）は `Err` で返し、`on_done` は呼ばない。
    pub(crate) fn start(
        request: &NotificationRequest,
        wanted: impl FnOnce() -> bool + 'static,
        on_done: impl FnOnce(Outcome) + 'static,
    ) -> Result<(), NotificationError> {
        let unsupported = NotificationError::Unsupported("notification");
        let window = web_sys::window().ok_or(unsupported)?;
        // 未確認のまま `Notification::permission()` を呼ぶと、存在しないグローバルの参照で例外になる。
        if !window.is_secure_context() || !has_function(&window.clone().into(), "Notification") {
            return Err(unsupported);
        }
        match Notification::permission() {
            NotificationPermission::Granted => on_done(show(request)),
            // 拒否済みは再ダイアログを出せない（ブラウザ仕様）。
            NotificationPermission::Denied => {
                on_done(Err(NotificationError::PermissionDenied("notification")))
            }
            // `default` と、web-sys が `non_exhaustive` で生成する未知の値は権限を尋ねる。
            _ => {
                let promise: JsValue = Notification::request_permission()
                    .map_err(|_| NotificationError::Internal("notification permission"))?
                    .into();
                // 旧 Safari 等、コールバック版しか持たない実装は Promise を返さない。
                if !has_function(&promise, "then") {
                    return Err(unsupported);
                }
                let request = request.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = match JsFuture::from(Promise::from(promise)).await {
                        Ok(value) => {
                            match outcome_from_permission(&value.as_string().unwrap_or_default()) {
                                None if wanted() => show(&request),
                                None => Ok(NotifyOutcome::Cancelled),
                                Some(result) => result,
                            }
                        }
                        Err(_) => Err(NotificationError::Internal("notification permission")),
                    };
                    on_done(result);
                });
            }
        }
        Ok(())
    }

    /// 公開入口の OS 呼び出し（`bridge::begin_public` の `start`）。捨てた要求（持ち主の印が外れた）は許可後も通知を作らない。
    /// 結果は id で照合して slot へ置き（捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも
    /// poll できるよう次フレームを起こす。
    pub(crate) fn begin_notify(
        request_id: u64,
        request: &NotificationRequest,
    ) -> Result<(), NotificationError> {
        start(
            request,
            move || bridge::PUBLIC.owner().current() == request_id,
            move |result| {
                bridge::deliver(request_id, result);
                fandhe_runtime::request_repaint();
            },
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_notify, start};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_maps_to_three_values_and_never_to_success() {
        assert_eq!(outcome_from_permission("granted"), None);
        assert_eq!(
            outcome_from_permission("denied"),
            Some(Err(NotificationError::PermissionDenied("notification")))
        );
        assert_eq!(
            outcome_from_permission("default"),
            Some(Ok(NotifyOutcome::Cancelled))
        );
        for v in ["prompt", ""] {
            assert_eq!(
                outcome_from_permission(v),
                Some(Err(NotificationError::Internal("notification permission")))
            );
        }
    }

    #[test]
    fn construct_error_maps_by_name() {
        assert_eq!(
            error_from_construct_name(Some("TypeError")),
            NotificationError::Unsupported("notification")
        );
        for n in [None, Some("SomethingElse")] {
            assert_eq!(
                error_from_construct_name(n),
                NotificationError::Internal("notification show")
            );
        }
    }
}

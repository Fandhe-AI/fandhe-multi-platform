//! external-app-launch の Web 経路（Issue #864、親 #176。#1490 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebExternalAppLaunch`]: `driver::platform_external_app_launch()` の wasm32 分岐が返し、
//!   `window.location.href` へ固定の `tel:` / `geo:`（[`PHONE_URI`] / [`GEO_URI`]）を代入する。外部入力から URL を
//!   組み立てる経路は無い。`#[fandhe::main]`（egui の canvas）のアプリと、`driver` の wasm32 版の画面 effect（DOM 出力）の
//!   両方が使う
//! - 画面側の発送記録 [`first_dispatch`]: DOM 出力の画面 effect が要求の世代ごとに 1 回だけ遷移するための記録
//!
//! # 結果の写像
//!
//! - `window` が無い: `Unsupported`
//! - `set_href` が成功: `HandedOff`（ブラウザへ渡した、まで。ハンドラの有無は取れない）
//! - `set_href` が例外（sandbox iframe の遷移拒否等）: `Internal`。例外の `message` と URL は画面にも `console` にも
//!   出さない（security.md A09）
//!
//! `NoHandler` / `Cancelled` / `TargetUnavailable` は返さない（ハンドラが無くても例外は出ない）。
//! 呼び出しは同期。クリックから effect まで同期に繋がる中で遷移させる。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 1 マウント内の要求と完了の順序（発送済み世代の記録と `finish_launch` の世代照合）、
//! 例外を成功に畳まないこと、固定値以外を開かないこと、マウント破棄時の記録解放。
//! 守らない: ハンドラの有無、ブラウザ差によるページ遷移扱い・無反応、PC ブラウザでの無反応、複数タブ。

use crate::contract::{GEO_URI, LaunchOutcome, LaunchTarget, PHONE_URI};
use crate::error::ExternalAppLaunchError;

/// 操作に対応する固定 URI。
pub(crate) fn uri_for(target: LaunchTarget) -> &'static str {
    match target {
        LaunchTarget::Phone => PHONE_URI,
        LaunchTarget::Map => GEO_URI,
    }
}

/// `set_href` の結果の写像。
pub(crate) fn outcome_from_navigate(
    r: Result<(), ()>,
) -> Result<LaunchOutcome, ExternalAppLaunchError> {
    match r {
        Ok(()) => Ok(LaunchOutcome::HandedOff),
        Err(()) => Err(ExternalAppLaunchError::Internal(
            "external-app-launch navigate",
        )),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebExternalAppLaunch, first_dispatch};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_platform_web::on_mount_release;

    use super::{outcome_from_navigate, uri_for};
    use crate::contract::{ExternalAppLaunch, LaunchOutcome, LaunchTarget};
    use crate::error::ExternalAppLaunchError;

    /// 同期の入口の Web 実装。状態を持たない（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebExternalAppLaunch;

    impl ExternalAppLaunch for WebExternalAppLaunch {
        fn launch(&self, target: LaunchTarget) -> Result<LaunchOutcome, ExternalAppLaunchError> {
            let w = web_sys::window()
                .ok_or(ExternalAppLaunchError::Unsupported("external-app-launch"))?;
            outcome_from_navigate(w.location().set_href(uri_for(target)).map_err(|_| ()))
        }
    }

    thread_local! {
        /// マウントごとの発送済み世代（同じ世代を二重に遷移させない）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）に発送記録を解放する。
    fn release_mount(mount_id: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
    }

    /// このマウントで `generation` を初めて発送するなら記録して真を返す（再描画で effect が走り直しても二重に遷移しない）。
    pub(crate) fn first_dispatch(mount_id: u64, generation: u64) -> bool {
        on_mount_release("external_app_launch", release_mount);
        DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation) != Some(generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_is_fixed_per_target() {
        assert_eq!(uri_for(LaunchTarget::Phone), PHONE_URI);
        assert!(uri_for(LaunchTarget::Phone).starts_with("tel:"));
        assert_eq!(uri_for(LaunchTarget::Map), GEO_URI);
        assert!(uri_for(LaunchTarget::Map).starts_with("geo:"));
    }

    #[test]
    fn navigate_maps_without_faking_success() {
        assert_eq!(outcome_from_navigate(Ok(())), Ok(LaunchOutcome::HandedOff));
        assert!(matches!(
            outcome_from_navigate(Err(())),
            Err(ExternalAppLaunchError::Internal(_))
        ));
    }
}

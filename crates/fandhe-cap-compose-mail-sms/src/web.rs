//! compose-mail-sms の Web 経路（Issue #1387、親 #1142。#1490 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebComposeMailSms`]: `driver::platform_compose_mail_sms()` の wasm32 分岐が返し、検査済みの
//!   [`ComposeRequest`](crate::ComposeRequest) の `to_url()`（`mailto:` / `sms:`）へ `window.location.href` を遷移させる。
//!   `#[fandhe::main]`（egui の canvas）のアプリと、`driver` の wasm32 版の画面 effect（DOM 出力）の両方が使う
//! - 画面側の発送記録 [`first_dispatch`]: DOM 出力の画面 effect が要求の世代ごとに 1 回だけ遷移するための記録
//!
//! # 結果の写像
//!
//! - `window` が無い・添付付き（URL は添付を持てない）: `Unsupported`（添付を黙って落として開かない）
//! - `set_href` が成功: `HandedOff`（ブラウザへ渡した、まで。ハンドラの有無・送信は取れない）
//! - `set_href` が例外（sandbox iframe の遷移拒否等）: `Internal`。例外の `message` と宛先・件名・本文・URL は
//!   画面にも `console` にも出さない（security.md A09）
//!
//! `Queued` / `Saved` / `Cancelled` / `NoHandler` は返さない（ハンドラが無くても例外は出ない）。
//! 呼び出しは同期。クリックから effect まで同期に繋がる中で遷移させる。入力の検査は呼び出し側が
//! `ComposeRequest` を作る時点で済む（URL への注入防止の SSOT は `contract`）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 1 マウント内の要求と完了の順序（発送済み世代の記録と `finish_compose` の世代照合）、
//! `HandedOff` を送信済みと見せないこと、マウント破棄時の記録解放。
//! 守らない: ハンドラの有無、作成画面を開いた後の利用者の操作、ブラウザ差によるページ遷移扱い、
//! デスクトップでの `sms:` の無反応、複数タブ。

use crate::contract::{ComposeOutcome, NAVIGATE};
use crate::error::ComposeMailSmsError;

/// `set_href` の結果の写像。
pub(crate) fn outcome_from_navigate(
    r: Result<(), ()>,
) -> Result<ComposeOutcome, ComposeMailSmsError> {
    match r {
        Ok(()) => Ok(ComposeOutcome::HandedOff),
        Err(()) => Err(ComposeMailSmsError::Internal(NAVIGATE)),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebComposeMailSms, first_dispatch};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_platform_web::on_mount_release;

    use super::outcome_from_navigate;
    use crate::contract::{ComposeMailSms, ComposeOutcome, ComposeRequest};
    use crate::error::ComposeMailSmsError;

    /// 同期の入口の Web 実装。状態を持たない（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebComposeMailSms;

    impl ComposeMailSms for WebComposeMailSms {
        fn compose(&self, req: &ComposeRequest) -> Result<ComposeOutcome, ComposeMailSmsError> {
            let w = web_sys::window().ok_or(ComposeMailSmsError::Unsupported("compose"))?;
            // 添付付きは `to_url` が `Unsupported("compose attachment")` を返す（mailto: は添付を持てない）。
            let url = req.to_url()?;
            outcome_from_navigate(w.location().set_href(&url).map_err(|_| ()))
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
        on_mount_release("compose_mail_sms", release_mount);
        DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation) != Some(generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigate_maps_without_faking_success() {
        assert_eq!(outcome_from_navigate(Ok(())), Ok(ComposeOutcome::HandedOff));
        assert_eq!(
            outcome_from_navigate(Err(())),
            Err(ComposeMailSmsError::Internal(NAVIGATE))
        );
    }
}

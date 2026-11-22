//! display-refresh-hdr の Web 経路（Issue #873、親 #177。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。
//! - 同期の入口 [`WebDisplayRefreshHdr`]: `driver::platform_display_refresh_hdr()` の wasm32 分岐が返し、
//!   `#[fandhe::main]`（egui の canvas）のアプリと、`driver` の wasm32 版の画面 effect（DOM 出力）の両方が使う
//! - 画面側の発送記録 [`first_dispatch`]: DOM 出力の画面 effect が要求の世代ごとに 1 回だけ読むための記録
//!
//! # 読み方
//!
//! - HDR: `(dynamic-range: high)`（否定側は `standard`）
//! - 広色域: `(color-gamut: p3)`（否定側は `srgb`）
//! - 今の Hz・最大 Hz: 標準 API が無いため常に `None`。`requestAnimationFrame` の間隔から推定しない
//!
//! 肯定・否定の両方が偽、または `"not all"` / null は「取れない」（`fandhe_platform_web::media_pref`）。
//!
//! # 結果の写像
//!
//! - `window` が無い: `Unsupported`
//! - `match_media` が例外: `Internal`（例外の `message` は画面にも `console` にも出さない。security.md A09）
//! - HDR・広色域がともに取れない: `Internal`（嘘の成功の禁止。[`require_any`](crate::require_any)）
//!
//! 呼び出しは同期。クエリは固定リテラルのみで、外部入力から組み立てない（A03）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 1 マウント内の要求と完了の順序（発送済み世代の記録と `finish_read` の世代照合）、
//! 取れない・いいえ・失敗・非対応の区別、Hz を推定しないこと、呼ばれるたびに読み直すこと、
//! マウント破棄時の記録解放。
//! 守らない: 読んだ後の変化の追従（`change` は購読しない）、窓が複数画面にまたがるときの画面の選び方、
//! ブラウザと出力機器の組による「HDR」「広色域」の意味の差、複数タブ。

use fandhe_platform_web::media_pref;

use crate::contract::{DisplayCapabilities, require_any};
use crate::error::DisplayRefreshHdrError;

/// `matchMedia` の `(media(), matches())` 4 本を表示能力へ写す純関数。native からもテストできるよう
/// `wasm32` gate の外に置く。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn caps_from_raw(
    hdr_high: Option<(&str, bool)>,
    hdr_standard: Option<(&str, bool)>,
    gamut_p3: Option<(&str, bool)>,
    gamut_srgb: Option<(&str, bool)>,
) -> Result<DisplayCapabilities, DisplayRefreshHdrError> {
    require_any(DisplayCapabilities {
        current_hz: None,
        max_hz: None,
        hdr: media_pref(hdr_high, hdr_standard),
        wide_gamut: media_pref(gamut_p3, gamut_srgb),
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebDisplayRefreshHdr, first_dispatch};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_platform_web::on_mount_release;

    use super::caps_from_raw;
    use crate::contract::{DisplayCapabilities, DisplayRefreshHdr};
    use crate::error::DisplayRefreshHdrError;

    const READ_FAILED: DisplayRefreshHdrError =
        DisplayRefreshHdrError::Internal("display_refresh_hdr read");

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebDisplayRefreshHdr;

    impl DisplayRefreshHdr for WebDisplayRefreshHdr {
        fn read(&self) -> Result<DisplayCapabilities, DisplayRefreshHdrError> {
            let w = web_sys::window().ok_or(DisplayRefreshHdrError::Unsupported)?;
            let a = mq(&w, "(dynamic-range: high)")?;
            let b = mq(&w, "(dynamic-range: standard)")?;
            let c = mq(&w, "(color-gamut: p3)")?;
            let d = mq(&w, "(color-gamut: srgb)")?;
            caps_from_raw(borrow(&a), borrow(&b), borrow(&c), borrow(&d))
        }
    }

    fn mq(w: &web_sys::Window, q: &str) -> Result<Option<(String, bool)>, DisplayRefreshHdrError> {
        let mql = w.match_media(q).map_err(|_| READ_FAILED)?;
        Ok(mql.map(|m| (m.media(), m.matches())))
    }

    fn borrow(x: &Option<(String, bool)>) -> Option<(&str, bool)> {
        x.as_ref().map(|(s, v)| (s.as_str(), *v))
    }

    thread_local! {
        /// マウントごとの発送済み世代（同じ世代を二重に読まない）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）に発送記録を解放する。
    fn release_mount(mount_id: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
    }

    /// このマウントで `generation` を初めて発送するなら記録して真を返す（再描画で effect が走り直しても二重に読まない）。
    pub(crate) fn first_dispatch(mount_id: u64, generation: u64) -> bool {
        on_mount_release("display_refresh_hdr", release_mount);
        DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation) != Some(generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIGH: &str = "(dynamic-range: high)";
    const STD: &str = "(dynamic-range: standard)";
    const P3: &str = "(color-gamut: p3)";
    const SRGB: &str = "(color-gamut: srgb)";

    fn failed() -> Result<DisplayCapabilities, DisplayRefreshHdrError> {
        Err(DisplayRefreshHdrError::Internal("display_refresh_hdr read"))
    }

    #[test]
    fn hz_is_always_none_and_true_maps_to_yes() {
        let r = caps_from_raw(
            Some((HIGH, true)),
            Some((STD, true)),
            Some((P3, true)),
            Some((SRGB, true)),
        )
        .unwrap();
        assert_eq!((r.current_hz, r.max_hz), (None, None));
        assert_eq!((r.hdr, r.wide_gamut), (Some(true), Some(true)));
    }

    #[test]
    fn standard_only_is_no() {
        let r = caps_from_raw(
            Some((HIGH, false)),
            Some((STD, true)),
            Some((P3, false)),
            Some((SRGB, true)),
        )
        .unwrap();
        assert_eq!((r.hdr, r.wide_gamut), (Some(false), Some(false)));
    }

    #[test]
    fn unknown_on_one_side_still_ok() {
        let r = caps_from_raw(
            Some((HIGH, true)),
            Some((STD, true)),
            Some(("not all", false)),
            None,
        )
        .unwrap();
        assert_eq!((r.hdr, r.wide_gamut), (Some(true), None));
    }

    #[test]
    fn nothing_readable_is_failure() {
        assert_eq!(caps_from_raw(None, None, None, None), failed());
        // 両方偽（特性未対応・sRGB 未満）は「取れない」。
        assert_eq!(
            caps_from_raw(
                Some((HIGH, false)),
                Some((STD, false)),
                Some((P3, false)),
                Some((SRGB, false)),
            ),
            failed()
        );
    }
}

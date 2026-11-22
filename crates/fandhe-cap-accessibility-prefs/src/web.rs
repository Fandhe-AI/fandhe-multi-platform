//! accessibility-prefs の Web 経路（親 #1132、Issue #1311。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ [`read`] を使う。
//! - 同期の入口 [`WebAccessibilityPrefs`]: `driver::platform_accessibility_prefs()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが effect から読む
//! - 画面側 [`start_ticker`]: `driver` の wasm32 版 `accessibility_prefs_show_effect`（DOM 出力の `mount_with_effect`）が
//!   マウントごとに `setInterval(FRAME_MS)` を 1 本張り、tick ごとに丸の位相を進め、[`READ_INTERVAL`](crate::READ_INTERVAL)
//!   ごとに読み直す
//!
//! 値は `matchMedia('(prefers-reduced-motion: reduce)')` と `matchMedia('(prefers-contrast: more)')`。
//! `change` は購読しない（bfcache 復帰で古い値が残らない）。未対応の判定は `fandhe_platform_web::media_pref`
//! （肯定・否定の両方が偽、`"not all"`・null はその項目を `None`）。経過時間は単調時計 `performance.now()` で測る。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 嘘の「オン」「オフ」を出さない（未対応・取得不能は不明）、`window` が無ければ `Unsupported`、
//! `matchMedia` の例外は `Internal`、タイマー登録失敗は失敗、マウント破棄で `clearInterval` と closure を解放する
//! （`on_mount_release`）。
//! 守らない: 反映の遅れ（最大 `READ_INTERVAL` + 1 tick。背景タブでは間引きでさらに遅れる）、複数タブ間の食い違い、
//! `forced-colors` / `prefers-contrast: custom` の扱い、OS 間で設定の意味が一致すること。
//!
//! メディアクエリは定数のみ。`media()` は `"not all"` と比べるだけで DOM・ログへ出さない（security.md A03/A09）。

/// 前回の読み取りから `interval_ms` 以上たったか（初回は常に真）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn read_due(last_read_ms: Option<f64>, now_ms: f64, interval_ms: f64) -> bool {
    last_read_ms.is_none_or(|p| now_ms - p >= interval_ms)
}

/// 前回の tick からの経過秒を `[0, max]` に収める。初回は `default`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn frame_dt(prev_ms: Option<f64>, now_ms: f64, default: f32, max: f32) -> f32 {
    match prev_ms {
        Some(p) => (((now_ms - p) / 1000.0) as f32).clamp(0.0, max),
        None => default,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebAccessibilityPrefs, now_ms, read, start_ticker, ticking};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_platform_web::{is_live, media_pref, on_mount_release};
    use wasm_bindgen::prelude::*;

    use crate::contract::{AccessibilityPrefs, AccessibilityPrefsSource};
    use crate::error::AccessibilityPrefsError;

    /// tick 間隔（約 60fps。止まっているあいだも空振りの tick は走る）。
    // ponytail: 停止中も 16ms ごとに空振り。電池が問題なら rAF へ切り替えるか停止中は間隔を延ばす。
    const FRAME_MS: i32 = 16;

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebAccessibilityPrefs;

    impl AccessibilityPrefsSource for WebAccessibilityPrefs {
        fn read(&self) -> Result<AccessibilityPrefs, AccessibilityPrefsError> {
            read()
        }
    }

    fn mq(
        window: &web_sys::Window,
        q: &str,
    ) -> Result<Option<(String, bool)>, AccessibilityPrefsError> {
        let mql = window
            .match_media(q)
            .map_err(|_| AccessibilityPrefsError::Internal)?;
        Ok(mql.map(|m| (m.media(), m.matches())))
    }

    fn query(
        window: &web_sys::Window,
        pos: &str,
        neg: &str,
    ) -> Result<Option<bool>, AccessibilityPrefsError> {
        let p = mq(window, pos)?;
        let n = mq(window, neg)?;
        Ok(media_pref(
            p.as_ref().map(|(s, b)| (s.as_str(), *b)),
            n.as_ref().map(|(s, b)| (s.as_str(), *b)),
        ))
    }

    /// `window` の無い環境（Worker 等）は非対応。
    pub(crate) fn read() -> Result<AccessibilityPrefs, AccessibilityPrefsError> {
        let window = web_sys::window().ok_or(AccessibilityPrefsError::Unsupported)?;
        Ok(AccessibilityPrefs {
            reduce_motion: query(
                &window,
                "(prefers-reduced-motion: reduce)",
                "(prefers-reduced-motion: no-preference)",
            )?,
            increase_contrast: query(
                &window,
                "(prefers-contrast: more)",
                "(prefers-contrast: no-preference)",
            )?,
        })
    }

    /// 単調時計（ミリ秒）。取得不能なら `None`（呼び出し側は毎 tick 読み取り、dt は既定値にする）。
    pub(crate) fn now_ms() -> Option<f64> {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
    }

    /// `Entry` が `None` のマウントは登録失敗済み。再描画のたびに effect が走り直しても
    /// 失敗表示を繰り返さないための印。
    struct Entry {
        handle: i32,
        // 破棄まで closure を生存させるために保持する。
        _closure: Closure<dyn FnMut()>,
    }

    thread_local! {
        /// マウントごとのタイマー（1 マウント 1 本）。
        static TIMERS: RefCell<HashMap<u64, Option<Entry>>> = RefCell::new(HashMap::new());
    }

    /// マウント破棄時（`fandhe_platform_web::on_mount_release` 経由）にタイマーを止め、closure を解放する。
    fn release_mount(mount_id: u64) {
        if let Some(Some(entry)) = TIMERS.with(|t| t.borrow_mut().remove(&mount_id))
            && let Some(w) = web_sys::window()
        {
            w.clear_interval_with_handle(entry.handle);
        }
    }

    /// このマウントのタイマーの登録を試みたか（成否を問わない）。effect は真なら何もしない。
    pub(crate) fn ticking(mount_id: u64) -> bool {
        TIMERS.with(|t| t.borrow().contains_key(&mount_id))
    }

    /// `setInterval(FRAME_MS)` を張り、破棄済みでない間 `tick` を呼ぶ。登録できたかを返す（失敗も記録し、
    /// 以後の [`ticking`] は真）。同じマウントで 2 度目以降は張らず、初回の成否を返す。
    pub(crate) fn start_ticker(mount_id: u64, mut tick: impl FnMut() + 'static) -> bool {
        on_mount_release("accessibility_prefs", release_mount);
        // 2 度目の登録で古い closure を drop すると、止まっていない `setInterval` が解放済みの closure を呼ぶ。
        if let Some(entry) = TIMERS.with(|t| t.borrow().get(&mount_id).map(Option::is_some)) {
            return entry;
        }
        let closure = Closure::<dyn FnMut()>::new(move || {
            if is_live(mount_id) {
                tick();
            }
        });
        let handle = web_sys::window().and_then(|w| {
            w.set_interval_with_callback_and_timeout_and_arguments_0(
                closure.as_ref().unchecked_ref(),
                FRAME_MS,
            )
            .ok()
        });
        let entry = handle.map(|handle| Entry {
            handle,
            _closure: closure,
        });
        let ok = entry.is_some();
        TIMERS.with(|t| t.borrow_mut().insert(mount_id, entry));
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_due_boundary() {
        assert!(read_due(None, 0.0, 1000.0));
        assert!(!read_due(Some(0.0), 999.0, 1000.0));
        assert!(read_due(Some(0.0), 1000.0, 1000.0));
    }

    #[test]
    fn dt_clamped() {
        assert_eq!(frame_dt(None, 5.0, 0.5, 0.1), 0.5);
        assert_eq!(frame_dt(Some(0.0), 50.0, 0.5, 0.1), 0.05);
        assert_eq!(frame_dt(Some(0.0), 5000.0, 0.5, 0.1), 0.1);
        assert_eq!(frame_dt(Some(100.0), 0.0, 0.5, 0.1), 0.0);
    }
}

//! system-accent-color の Web 経路（親 #103、Issue #423。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ [`read`] を使う。
//! - 同期の入口 [`WebAccentColor`]: `driver::platform_system_accent_color()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが effect から読む
//! - 画面側 [`start_screen`]: `driver` の wasm32 版 `system_accent_color_show_effect`（DOM 出力の `mount_with_effect`）が
//!   呼び、マウントごとに `setInterval(READ_INTERVAL)` で読み直して、最初の値と変化だけを渡す
//!
//! 値は CSS システムカラー `AccentColor` を非表示の探り用要素の `color` に指定し、`getComputedStyle` で読み戻す。
//! `AccentColor` を解さないブラウザではインライン指定が捨てられ空になる。その場合に継承色（黒など）を読むと
//! 嘘の成功になるため、先に非対応として弾く。探り用の要素は読むたびに作り、読んだ直後に除去する。
//! `change` 系は購読しない（bfcache 復帰で古い値が残らない）。経過時間は測らない（間隔は `setInterval` 任せ）。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 嘘の色を出さない（`window`・`document`・`body` が無い・`AccentColor` 非対応は `Unsupported`、
//! 要素の作成・解析の失敗は `Internal`）、破棄時に `clearInterval` と closure を解放する（`on_mount_release`）、
//! 色を `console` やエラー文言へ出さない。
//! 守らない: 反映の遅れ（最大 `READ_INTERVAL` + 1 フレーム。背景タブではさらに遅れる）、
//! ブラウザが返す固定値（青）を本物と区別しないこと（Safari 16.5+・Firefox 103+ 等）、
//! 複数タブ間の食い違い、`forced-colors` / `color-scheme` による値の違い。

use crate::contract::Rgb;
use crate::error::SystemAccentColorError;

/// `getComputedStyle` の `color`（`rgb(R, G, B)` / `rgba(R, G, B, A)`）を解析する純関数。
/// 成分は 0..=255 の整数だけ受け、アルファは捨てる。それ以外（`color(srgb ...)` 等）は `None`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn rgb_from_computed(value: &str) -> Option<Rgb> {
    let v = value.trim();
    let (body, has_alpha) = match v.strip_prefix("rgba(") {
        Some(b) => (b, true),
        None => (v.strip_prefix("rgb(")?, false),
    };
    let body = body.strip_suffix(')')?;
    let parts: Vec<&str> = body
        .split([',', ' ', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    // `rgba` は 4 成分、`rgb` は 3 成分（`rgb(r g b / a)` の 4 成分も許す）。
    let ok = if has_alpha {
        parts.len() == 4
    } else {
        parts.len() == 3 || parts.len() == 4
    };
    if !ok {
        return None;
    }
    let ch = |s: &str| s.parse::<u8>().ok();
    Some(Rgb {
        r: ch(parts[0])?,
        g: ch(parts[1])?,
        b: ch(parts[2])?,
    })
}

/// インライン指定の読み戻し（`inline`）と計算済みの色（`computed`）を読み取り結果へ写す。
/// `inline` が空なら `AccentColor` を解さない環境なので、`computed`（継承色）は見ずに非対応。解析できなければ `Internal`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn classify(
    inline: &str,
    computed: Option<&str>,
) -> Result<Rgb, SystemAccentColorError> {
    if inline.trim().is_empty() {
        return Err(SystemAccentColorError::Unsupported);
    }
    computed
        .and_then(rgb_from_computed)
        .ok_or(SystemAccentColorError::Internal)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebAccentColor, start_screen};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_platform_web::{is_live, on_mount_release};
    use wasm_bindgen::prelude::*;

    use super::classify;
    use crate::contract::{AccentColorSource, READ_INTERVAL, Rgb};
    use crate::error::SystemAccentColorError;

    type ReadResult = Result<Rgb, SystemAccentColorError>;

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebAccentColor;

    impl AccentColorSource for WebAccentColor {
        fn read(&self) -> ReadResult {
            read()
        }
    }

    /// 探り用の要素を作って読み、結果にかかわらず除去する。
    fn read() -> ReadResult {
        let window = web_sys::window().ok_or(SystemAccentColorError::Unsupported)?;
        let document = window
            .document()
            .ok_or(SystemAccentColorError::Unsupported)?;
        let body = document.body().ok_or(SystemAccentColorError::Unsupported)?;
        let probe = document
            .create_element("span")
            .map_err(|_| SystemAccentColorError::Internal)?
            .dyn_into::<web_sys::HtmlElement>()
            .map_err(|_| SystemAccentColorError::Internal)?;
        let style = probe.style();
        if style.set_property("display", "none").is_err()
            || style.set_property("color", "AccentColor").is_err()
            || body.append_child(&probe).is_err()
        {
            probe.remove();
            return Err(SystemAccentColorError::Internal);
        }
        let inline = style.get_property_value("color").unwrap_or_default();
        let computed = window
            .get_computed_style(&probe)
            .ok()
            .flatten()
            .and_then(|s| s.get_property_value("color").ok());
        probe.remove();
        classify(&inline, computed.as_deref())
    }

    /// `Entry` が `None` のマウントは登録失敗済み。再描画のたびに effect が走り直しても
    /// 失敗を繰り返し届けないための印。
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

    /// マウントごとに 1 度だけタイマーを張る（2 回目以降は何もしない）。`deliver` は登録の成否が決まったときに
    /// 最初の値（登録失敗なら `Internal`）で 1 度、以後は値が変わったときだけ呼ぶ。破棄済みのマウントには届けない。
    pub(crate) fn start_screen(mount_id: u64, deliver: impl Fn(ReadResult) + 'static) {
        on_mount_release("system_accent_color", release_mount);
        if TIMERS.with(|t| t.borrow().contains_key(&mount_id)) {
            return;
        }
        let deliver = Rc::new(deliver);
        let initial = read();
        let last = RefCell::new(initial);

        let tick_deliver = deliver.clone();
        let closure = Closure::<dyn FnMut()>::new(move || {
            if !is_live(mount_id) {
                return;
            }
            let now = read();
            if last.replace(now) != now {
                tick_deliver(now);
            }
        });

        let handle = web_sys::window().and_then(|w| {
            w.set_interval_with_callback_and_timeout_and_arguments_0(
                closure.as_ref().unchecked_ref(),
                READ_INTERVAL.as_millis() as i32,
            )
            .ok()
        });
        match handle {
            Some(handle) => {
                TIMERS.with(|t| {
                    t.borrow_mut().insert(
                        mount_id,
                        Some(Entry {
                            handle,
                            _closure: closure,
                        }),
                    );
                });
                deliver(initial);
            }
            // 最初の値を出し続けず失敗にする（嘘の成功を避ける）。
            None => {
                TIMERS.with(|t| t.borrow_mut().insert(mount_id, None));
                deliver(Err(SystemAccentColorError::Internal));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }

    #[test]
    fn parses_rgb_and_rgba() {
        assert_eq!(
            rgb_from_computed("rgb(10, 132, 255)"),
            Some(rgb(10, 132, 255))
        );
        assert_eq!(
            rgb_from_computed("rgba(10, 132, 255, 0.5)"),
            Some(rgb(10, 132, 255))
        );
        assert_eq!(
            rgb_from_computed("rgb(10 132 255)"),
            Some(rgb(10, 132, 255))
        );
        assert_eq!(
            rgb_from_computed("rgb(10 132 255 / 0.5)"),
            Some(rgb(10, 132, 255))
        );
    }

    #[test]
    fn rejects_malformed() {
        for v in [
            "",
            "rgb(256, 0, 0)",
            "rgb(-1, 0, 0)",
            "rgb(1.5, 0, 0)",
            "rgb(1, 2)",
            "rgb(1, 2, 3, 4, 5)",
            "rgba(1, 2, 3)",
            "color(srgb 0.1 0.2 0.3)",
        ] {
            assert_eq!(rgb_from_computed(v), None, "{v}");
        }
    }

    #[test]
    fn classify_three_way() {
        // 非対応: インライン指定が捨てられた環境の継承色は読まない。
        assert_eq!(
            classify("", Some("rgb(0, 0, 0)")),
            Err(SystemAccentColorError::Unsupported)
        );
        assert_eq!(
            classify("AccentColor", None),
            Err(SystemAccentColorError::Internal)
        );
        assert_eq!(
            classify("AccentColor", Some("x")),
            Err(SystemAccentColorError::Internal)
        );
        assert_eq!(
            classify("accentcolor", Some("rgb(10, 132, 255)")),
            Ok(rgb(10, 132, 255))
        );
    }
}

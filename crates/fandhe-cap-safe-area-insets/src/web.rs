//! safe-area-insets の Web 経路（親 #105、Issue #447。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ [`read`] を使う。
//! - 同期の入口 [`WebSafeArea`]: `driver::platform_safe_area_insets()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが effect から読む
//! - 画面側 [`start_screen`]: `driver` の wasm32 版 `safe_area_insets_show_effect`（DOM 出力の `mount_with_effect`）が
//!   呼び、マウントごとに `setInterval(READ_INTERVAL)` で読み直して、最初の値と変化だけを渡す
//!
//! 値は CSS `env()` の `safe-area-inset-*` を非表示の探り用要素の `padding` に指定し、`getComputedStyle` で読み戻す。
//! `env()` を解さないブラウザではインライン指定が捨てられ空になる。その場合に計算値（0px）を読むと嘘の成功に
//! なるため、先に非対応として弾く。探り用の要素は読むたびに作り、読んだ直後に除去する。経過時間は測らない。
//! ホストのページ（DOM 出力なら `fandhe-web-dom` の `web/index.html`）に `viewport-fit=cover` が無いと iPhone Safari でも 0 になる
//! （ページが安全領域の内側に置かれるので、0 は嘘の値ではない）。
//! 値域検査は契約の `insets_from_raw`（SSOT）を通す。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 非対応・解析不能を 0 に倒さない（`window`・`document`・`body` が無い・`env()` 非対応は `Unsupported`、
//! 要素の作成・style 設定・計算済みスタイルの取得と解析の失敗、値域外は `Internal`。クランプしない）、破棄時に `clearInterval` と closure を解放する
//! （探り用の要素は読むたびに除去する）、値を `console` やエラー文言へ出さない。
//! 守らない範囲: 反映の遅れ（最大 `READ_INTERVAL` + 1 フレーム。背景タブではさらに遅れる）、
//! viewport の `env()` を見ること、zoom が 1 でないときのずれ、複数タブ間の食い違い。

use crate::contract::{Insets, insets_from_raw};
use crate::error::SafeAreaInsetsError;

const INTERNAL: SafeAreaInsetsError = SafeAreaInsetsError::Internal("safe_area_insets read");

/// `getComputedStyle` の長さ（`"12.5px"`）を数値にする純関数。単位なし・別単位・空は `None`。
pub(crate) fn px_from_computed(value: &str) -> Option<f64> {
    value.trim().strip_suffix("px")?.trim().parse::<f64>().ok()
}

/// 4 辺（top / right / bottom / left）のインライン指定の読み戻しと計算値を読み取り結果へ写す。
/// どれかのインライン指定が空なら `env()` を解さない環境なので、計算値は見ずに非対応。
pub(crate) fn classify(
    inline: [&str; 4],
    computed: Option<[String; 4]>,
) -> Result<Option<Insets>, SafeAreaInsetsError> {
    if inline.iter().any(|s| s.trim().is_empty()) {
        return Err(SafeAreaInsetsError::Unsupported("safe_area_insets"));
    }
    let computed = computed.ok_or(INTERNAL)?;
    let mut raw = [0.0; 4];
    for (r, c) in raw.iter_mut().zip(computed.iter()) {
        *r = px_from_computed(c).ok_or(INTERNAL)?;
    }
    insets_from_raw(0, raw).map(Some)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebSafeArea, start_screen};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_platform_web::{is_live, on_mount_release};
    use wasm_bindgen::prelude::*;

    use super::{INTERNAL, classify};
    use crate::contract::{Insets, READ_INTERVAL, SafeAreaSource};
    use crate::error::SafeAreaInsetsError;

    type ReadResult = Result<Option<Insets>, SafeAreaInsetsError>;

    /// 探り用要素に指定する (padding のプロパティ名, env 変数)。top / right / bottom / left の順。
    const SIDES: [(&str, &str); 4] = [
        ("padding-top", "env(safe-area-inset-top)"),
        ("padding-right", "env(safe-area-inset-right)"),
        ("padding-bottom", "env(safe-area-inset-bottom)"),
        ("padding-left", "env(safe-area-inset-left)"),
    ];

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    /// 1 回の読み取りで探り用の要素を足して外すため、毎フレームではなく `READ_INTERVAL` ごとに呼ぶ。
    pub(crate) struct WebSafeArea;

    impl SafeAreaSource for WebSafeArea {
        fn read(&self) -> ReadResult {
            read()
        }
    }

    /// 探り用の要素を作って読み、結果にかかわらず除去する。
    fn read() -> ReadResult {
        let unsupported = SafeAreaInsetsError::Unsupported("safe_area_insets");
        let window = web_sys::window().ok_or(unsupported)?;
        let document = window.document().ok_or(unsupported)?;
        let body = document.body().ok_or(unsupported)?;
        let probe = document
            .create_element("div")
            .map_err(|_| INTERNAL)?
            .dyn_into::<web_sys::HtmlElement>()
            .map_err(|_| INTERNAL)?;
        let style = probe.style();
        let mut ok = style.set_property("display", "none").is_ok();
        for (prop, value) in SIDES {
            ok = ok && style.set_property(prop, value).is_ok();
        }
        if !ok || body.append_child(&probe).is_err() {
            probe.remove();
            return Err(INTERNAL);
        }
        let inline = SIDES.map(|(p, _)| style.get_property_value(p).unwrap_or_default());
        let computed = window
            .get_computed_style(&probe)
            .ok()
            .flatten()
            .and_then(|s| {
                let mut out: [String; 4] = Default::default();
                for (o, (p, _)) in out.iter_mut().zip(SIDES) {
                    *o = s.get_property_value(p).ok()?;
                }
                Some(out)
            });
        probe.remove();
        classify([&inline[0], &inline[1], &inline[2], &inline[3]], computed)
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
        on_mount_release("safe_area_insets", release_mount);
        if TIMERS.with(|t| t.borrow().contains_key(&mount_id)) {
            return;
        }
        let deliver = Rc::new(deliver);
        let initial = read();
        let last = Cell::new(initial);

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
                deliver(Err(INTERNAL));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(v: [&str; 4]) -> Option<[String; 4]> {
        Some(v.map(String::from))
    }

    #[test]
    fn parses_px() {
        assert_eq!(px_from_computed("12.5px"), Some(12.5));
        assert_eq!(px_from_computed(" 0px "), Some(0.0));
        for v in ["", "auto", "1em", "12", "px"] {
            assert_eq!(px_from_computed(v), None, "{v}");
        }
    }

    #[test]
    fn unsupported_when_any_inline_empty() {
        let z = c(["0px"; 4]);
        assert_eq!(
            classify(["env(a)", "env(b)", "", "env(d)"], z),
            Err(SafeAreaInsetsError::Unsupported("safe_area_insets"))
        );
    }

    #[test]
    fn failed_on_unparsable_or_out_of_range() {
        let inl = ["e"; 4];
        assert!(matches!(
            classify(inl, None),
            Err(SafeAreaInsetsError::Internal(_))
        ));
        for bad in ["auto", "1em", "", "-3px", "NaNpx", "3000px"] {
            assert!(
                matches!(
                    classify(inl, c(["0px", "0px", bad, "0px"])),
                    Err(SafeAreaInsetsError::Internal(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn reads_in_trbl_order_and_real_zero_is_success() {
        let inl = ["e"; 4];
        assert_eq!(
            classify(inl, c(["47px", "0px", "34px", "1px"])),
            Ok(Some(Insets {
                top: 47.0,
                right: 0.0,
                bottom: 34.0,
                left: 1.0
            }))
        );
        assert_eq!(
            classify(inl, c(["0px"; 4])),
            Ok(Some(Insets {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0
            }))
        );
    }
}

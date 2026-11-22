//! foldable-posture の Web 経路（親 #141、Issue #724。#1485 で `fandhe-web-dom` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ [`read`] を使う。
//! - 同期の入口 [`WebFoldablePosture`]: `driver::platform_foldable_posture()` の wasm32 分岐が返す。
//!   `#[fandhe::main]`（egui の canvas）のアプリが effect から読む
//! - 画面側 [`start_screen`]: `driver` の wasm32 版 `foldable_posture_show_effect`（DOM 出力の `mount_with_effect`）が
//!   呼び、マウントごとに `setInterval(READ_INTERVAL)` で読み直して、最初の値と変化だけを渡す
//!
//! 値は Device Posture API（`navigator.devicePosture.type`）と Viewport Segments API（`window.viewport.segments`）を
//! `js_sys::Reflect` で読む（web-sys に型が無い）。写像は契約の `reading_from_raw`（SSOT）を通す。`change` は購読しない
//! （非表示の文書には届かず、bfcache から戻ると古い値が残るため）。経過時間は測らない。
//! 姿勢 API が無ければ区画は見ずに非対応にする。Web では値が常に読めるので `Ok(None)`（未受信）は返さない。
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 非対応・壊れた値を「平ら」や折れ目なしへ倒さない（`window`・姿勢 API が無ければ `Unsupported`、型の違い・
//! 壊れた値・プロパティの読み取り例外は `Internal`）、クランプしない、破棄時と登録失敗時に `clearInterval` と closure を
//! 解放する（`on_mount_release`）、値を `console` やエラー文言へ出さない。
//! 守らない範囲: 反映の遅れ（最大 `READ_INTERVAL` + 1 フレーム。背景タブではさらに遅れる）、
//! 折りたためない端末と広げた端末の区別、複数タブ間の食い違い、zoom が 1 でないときの位置のずれ。

use crate::contract::{PostureReading, SegmentRect, reading_from_raw};
use crate::error::FoldablePostureError;

const INTERNAL: FoldablePostureError = FoldablePostureError::Internal("foldable_posture read");

/// `navigator.devicePosture` から読んだ生の姿勢。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RawPosture {
    /// `devicePosture` が無い・undefined・null。
    Missing,
    /// オブジェクトはあるが `type` が文字列でない。
    NotString,
    /// `type` の文字列。
    Type(String),
}

/// `window.viewport.segments` から読んだ生の区画。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RawSegments {
    /// `viewport` が無い、または `segments` が null・undefined。
    Missing,
    /// `segments` が配列でない。
    NotArray,
    /// 区画の矩形。数値でない成分は `f64::NAN`（値域検査で失敗にする）。
    List(Vec<SegmentRect>),
}

/// 生の値を契約の結果へ写す純関数。姿勢 API が無いときは区画を見ずに非対応、
/// 型の違い・壊れた値は `Internal`（「平ら」や折れ目なしへ倒さない）。
pub(crate) fn classify(
    posture: RawPosture,
    segments: RawSegments,
) -> Result<Option<PostureReading>, FoldablePostureError> {
    let type_str = match posture {
        RawPosture::Missing => return Err(FoldablePostureError::Unsupported("foldable_posture")),
        RawPosture::NotString => return Err(INTERNAL),
        RawPosture::Type(s) => s,
    };
    let list = match &segments {
        RawSegments::Missing => None,
        RawSegments::NotArray => return Err(INTERNAL),
        RawSegments::List(v) => Some(v.as_slice()),
    };
    reading_from_raw(&type_str, list).map(Some)
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebFoldablePosture, start_screen};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use fandhe_platform_web::{is_live, on_mount_release};
    use js_sys::Reflect;
    use wasm_bindgen::prelude::*;

    use super::{INTERNAL, RawPosture, RawSegments, classify};
    use crate::contract::{FoldablePostureSource, PostureReading, READ_INTERVAL, SegmentRect};
    use crate::error::FoldablePostureError;

    type ReadResult = Result<Option<PostureReading>, FoldablePostureError>;

    /// 同期の入口の Web 実装。状態を持たず、呼ばれるたびにブラウザの値を読む（JS の値を保持しないので `Send + Sync`）。
    pub(crate) struct WebFoldablePosture;

    impl FoldablePostureSource for WebFoldablePosture {
        fn read(&self) -> ReadResult {
            read()
        }
    }

    fn get(target: &JsValue, key: &str) -> Result<JsValue, FoldablePostureError> {
        Reflect::get(target, &JsValue::from_str(key)).map_err(|_| INTERNAL)
    }

    fn is_nullish(v: &JsValue) -> bool {
        v.is_undefined() || v.is_null()
    }

    fn read_posture(window: &web_sys::Window) -> Result<RawPosture, FoldablePostureError> {
        let nav: JsValue = window.navigator().into();
        let dp = get(&nav, "devicePosture")?;
        if is_nullish(&dp) {
            return Ok(RawPosture::Missing);
        }
        Ok(match get(&dp, "type")?.as_string() {
            Some(s) => RawPosture::Type(s),
            None => RawPosture::NotString,
        })
    }

    fn read_segments(window: &web_sys::Window) -> Result<RawSegments, FoldablePostureError> {
        let w: &JsValue = window.as_ref();
        let vp = get(w, "viewport")?;
        if is_nullish(&vp) {
            return Ok(RawSegments::Missing);
        }
        let segs = get(&vp, "segments")?;
        if is_nullish(&segs) {
            return Ok(RawSegments::Missing);
        }
        if !js_sys::Array::is_array(&segs) {
            return Ok(RawSegments::NotArray);
        }
        let mut out = Vec::new();
        for item in js_sys::Array::from(&segs).iter() {
            let num = |k: &str| -> Result<f64, FoldablePostureError> {
                Ok(get(&item, k)?.as_f64().unwrap_or(f64::NAN))
            };
            out.push(SegmentRect {
                x: num("x")?,
                y: num("y")?,
                width: num("width")?,
                height: num("height")?,
            });
        }
        Ok(RawSegments::List(out))
    }

    /// 姿勢 API の有無を先に判定し、無ければ区画は読まない。値は `console` へ出さない。
    fn read() -> ReadResult {
        let window =
            web_sys::window().ok_or(FoldablePostureError::Unsupported("foldable_posture"))?;
        let posture = read_posture(&window)?;
        if posture == RawPosture::Missing {
            return Err(FoldablePostureError::Unsupported("foldable_posture"));
        }
        let segments = read_segments(&window)?;
        classify(posture, segments)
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
        on_mount_release("foldable_posture", release_mount);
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
    use crate::contract::{FoldInfo, FoldOrientation, Posture};

    fn seg(x: f64, y: f64, w: f64, h: f64) -> SegmentRect {
        SegmentRect {
            x,
            y,
            width: w,
            height: h,
        }
    }
    fn ty(s: &str) -> RawPosture {
        RawPosture::Type(s.to_string())
    }
    fn is_failed(r: &Result<Option<PostureReading>, FoldablePostureError>) -> bool {
        matches!(r, Err(FoldablePostureError::Internal(_)))
    }

    #[test]
    fn missing_posture_is_unsupported_even_with_broken_segments() {
        assert_eq!(
            classify(RawPosture::Missing, RawSegments::NotArray),
            Err(FoldablePostureError::Unsupported("foldable_posture"))
        );
    }

    #[test]
    fn not_string_posture_fails() {
        assert!(is_failed(&classify(
            RawPosture::NotString,
            RawSegments::Missing
        )));
    }

    #[test]
    fn continuous_without_segments_is_flat_unknown() {
        let r = classify(ty("continuous"), RawSegments::Missing)
            .unwrap()
            .unwrap();
        assert_eq!(r.posture, Posture::Flat);
        assert_eq!(r.fold, FoldInfo::Unknown);
    }

    #[test]
    fn folded_with_side_by_side_segments_is_vertical() {
        let segs = RawSegments::List(vec![
            seg(0.0, 0.0, 400.0, 800.0),
            seg(420.0, 0.0, 400.0, 800.0),
        ]);
        let r = classify(ty("folded"), segs).unwrap().unwrap();
        assert_eq!(r.posture, Posture::Folded);
        match r.fold {
            FoldInfo::Known(f) => {
                assert_eq!(f.orientation, FoldOrientation::Vertical);
                assert_eq!(f.start, 400.0);
                assert_eq!(f.thickness, 20.0);
                assert_eq!(f.extent, 820.0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn stacked_segments_are_horizontal() {
        let segs = RawSegments::List(vec![
            seg(0.0, 0.0, 800.0, 400.0),
            seg(0.0, 420.0, 800.0, 400.0),
        ]);
        let r = classify(ty("folded"), segs).unwrap().unwrap();
        assert!(matches!(
            r.fold,
            FoldInfo::Known(f) if f.orientation == FoldOrientation::Horizontal
        ));
    }

    #[test]
    fn broken_segments_fail() {
        assert!(is_failed(&classify(ty("folded"), RawSegments::NotArray)));
        let nan = RawSegments::List(vec![
            seg(f64::NAN, 0.0, 400.0, 800.0),
            seg(420.0, 0.0, 400.0, 800.0),
        ]);
        assert!(is_failed(&classify(ty("folded"), nan)));
        assert!(is_failed(&classify(
            ty("folded"),
            RawSegments::List(vec![])
        )));
    }

    #[test]
    fn unknown_type_fails() {
        for t in ["closed", " folded", ""] {
            assert!(is_failed(&classify(ty(t), RawSegments::Missing)), "{t:?}");
        }
    }

    #[test]
    fn one_or_three_segments_are_unknown() {
        let one = RawSegments::List(vec![seg(0.0, 0.0, 400.0, 800.0)]);
        assert_eq!(
            classify(ty("continuous"), one).unwrap().unwrap().fold,
            FoldInfo::Unknown
        );
        let three = RawSegments::List(vec![
            seg(0.0, 0.0, 100.0, 800.0),
            seg(110.0, 0.0, 100.0, 800.0),
            seg(220.0, 0.0, 100.0, 800.0),
        ]);
        assert_eq!(
            classify(ty("continuous"), three).unwrap().unwrap().fold,
            FoldInfo::Unknown
        );
    }
}

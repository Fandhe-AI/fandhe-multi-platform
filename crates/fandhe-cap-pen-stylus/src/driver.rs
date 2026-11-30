//! Phase 11 の拡充ループ（親 #95、Issue #355）「ペン・筆圧入力」の effect ドライバ。
//! `fandhe_core::screens::pen_draw`（端末依存ゼロ）のキャンバス上のポインタ位置を egui から取り
//! （`HostView::canvas_pointer`）、押下中だけ `crate::contract::PenStylus::latest`
//! で種類・筆圧・傾きを pull して結果を注入する（`registry.rs` の `effect` 区画から毎フレーム同期に
//! 呼ばれる）。位置は egui、種類・筆圧・傾きは OS 層、という分担は winit / egui-winit がそれらを
//! 渡さないため。
//!
//! **押下中の pull**: 押下中は `request_repaint_after` で次フレームを必ず予約する。送信を省く
//! 分岐でも予約する（入力が無いと egui が描画せず、静止したままの筆圧変化を拾えなくなる、契約表 4）。
//! 離したら `end_stroke` を 1 回だけ送る（画面側の表示値の有無で判定するため繰り返さない）。
//! 失敗（非対応・読み取り失敗）は画面の状態が `Failure` になった後は何もしない（ループさせない）。
//!
//! dispatch（[`platform_pen_stylus`]）は全対象 OS の最終形。macOS は `macos.rs`、iOS は `ios.rs`（#356）、
//! Android は `android.rs`（#357）、Windows は `windows.rs`（#359）、
//! Web は `web.rs`、Linux は非対応。
//!
//! Web（wasm32）は [`platform_pen_stylus`] の wasm32 分岐が `web.rs` の `WebPen` を返す（#1521 で `fandhe-web-dom` から移した）。
//! DOM 出力の画面は同名の wasm32 版 `pen_draw_effect`（`fandhe_platform_web::Applier` を受け取る）が動かし、本ファイルの
//! ネイティブ版の effect（egui の `HostView` から位置を取る）は wasm32 では外す（`contract` の「Web（wasm32）」）。

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_os = "windows",
    target_arch = "wasm32"
)))]
use crate::contract::UnsupportedPenStylus;
use crate::contract::{PenSample, PenStylus, PointerKind};
#[cfg(not(target_arch = "wasm32"))]
use crate::error::PenStylusError;
use fandhe_core::screens::pen_draw::{
    CANVAS_SIZE, PenDrawState, PenSampleView, PointerKindView, apply_sample, end_stroke,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_core::screens::pen_draw::{PenFailureView, PenStatus, apply_failure};

#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

/// 押下中に OS を読み直す間隔（約 60Hz）。
#[cfg(not(target_arch = "wasm32"))]
const POLL_INTERVAL: Duration = Duration::from_millis(16);

/// 現在のプラットフォームに応じた実装を返す（プロセスで 1 個。OS 側の登録を二重に作らないため
/// `OnceLock` で保持する）。画面の状態型に依存しないため、フレームワークの外のアプリも使える。
pub fn platform_pen_stylus() -> Arc<dyn PenStylus> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Arc<dyn PenStylus>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                crate::macos::implementation()
            }
            #[cfg(target_os = "ios")]
            {
                crate::ios::implementation()
            }
            #[cfg(target_os = "android")]
            {
                crate::android::implementation()
            }
            #[cfg(target_os = "windows")]
            {
                crate::windows::implementation()
            }
            #[cfg(target_arch = "wasm32")]
            {
                crate::web::implementation()
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "windows",
                target_arch = "wasm32"
            )))]
            {
                Arc::new(UnsupportedPenStylus)
            }
        })
        .clone()
}

/// 契約の値を画面の入力へ写す。OS 固有の値は画面へ漏らさない（security.md A09）。
fn to_view(s: PenSample) -> PenSampleView {
    PenSampleView {
        kind: match s.kind {
            PointerKind::Pen => PointerKindView::Pen,
            PointerKind::Touch => PointerKindView::Touch,
            PointerKind::Mouse => PointerKindView::Mouse,
            PointerKind::Unknown => PointerKindView::Unknown,
        },
        pressure: s.pressure,
        altitude_deg: s.altitude_deg,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn to_failure(e: &PenStylusError) -> PenFailureView {
    match e {
        PenStylusError::Unsupported => PenFailureView::Unsupported,
        _ => PenFailureView::Failed,
    }
}

/// 直前に送った入力（同じ入力の送信を省くための記憶）。`Some((位置, None))` は「押下中に OS 側が
/// 接触なしを返し、線を終え済み」を表す（離したときに点を足し直さないため）。
#[cfg(not(target_arch = "wasm32"))]
type Last = Option<((f32, f32), Option<PenSample>)>;

#[cfg(not(target_arch = "wasm32"))]
static LAST: Mutex<Last> = Mutex::new(None);

/// 本体（テストから実装とポインタ位置を差し込めるよう切り出す）。
#[cfg(not(target_arch = "wasm32"))]
fn drive(
    state: &PenDrawState,
    sender: &CompletionSender<PenDrawState>,
    pen: &dyn PenStylus,
    pointer: Option<(f32, f32)>,
    new_contact: bool,
    released: Option<(f32, f32)>,
    last: &mut Last,
) {
    if matches!(state.status, PenStatus::Failure(_)) {
        return;
    }
    let generation = state.generation;
    let Some(pos) = pointer else {
        // 前のフレームまでにこの接触を見ていたか（見ていれば `Some`）と、そのときの値。
        let seen = last.take();
        // 接触前に OS 側の登録（macOS の NSEvent モニタ等、main thread で 1 回）を済ませる。
        // 最初の押下が未登録のまま通過して種類・筆圧を落とさないため。非対応・登録失敗は
        // ここで画面へ出す（押下を待たずに失敗を見せる）。
        let latest = match pen.latest() {
            Ok(sample) => sample,
            Err(e) => {
                let f = to_failure(&e);
                let _ = sender.send(Box::new(move |s: &mut PenDrawState| apply_failure(s, f)));
                return;
            }
        };
        // このフレームで接触が終わった: 最後の 1 点を描いてから線を終える。1 フレームに収まった
        // 短いタップでも点を落とさない。OS 側は離した時点で値を消すため、前のフレームの値を優先し、
        // 無ければ一定の太さで描く（嘘の筆圧は作らない）。
        // ただし押下中に OS 側が先に接触なしを返して線を終え済みなら、点を足さない（離れた点が残る）。
        if let Some(pos) = released {
            if seen.is_none() || state.is_stroking() {
                let view = seen.and_then(|(_, sample)| sample).or(latest).map(to_view);
                let _ = sender.send(Box::new(move |s: &mut PenDrawState| {
                    apply_sample(s, generation, pos, view);
                    end_stroke(s, generation);
                }));
            }
            return;
        }
        if state.is_stroking() {
            let _ = sender.send(Box::new(move |s: &mut PenDrawState| {
                end_stroke(s, generation);
            }));
        }
        return;
    };
    match pen.latest() {
        Err(e) => {
            let f = to_failure(&e);
            let _ = sender.send(Box::new(move |s: &mut PenDrawState| apply_failure(s, f)));
        }
        Ok(None) => {
            // 接触なし（キャンセル含む）は最後の値を出し続けず、ストロークを終える。値は捨てるが、
            // この接触を見たことは残す（離したフレームで終え済みの線に点を足し直さないため）。
            *last = Some((pos, None));
            if state.is_stroking() {
                let _ = sender.send(Box::new(move |s: &mut PenDrawState| {
                    end_stroke(s, generation);
                }));
            }
            sender.request_repaint_after(POLL_INTERVAL);
        }
        Ok(sample) => {
            // 同じフレームに「離す → 押す」が届いた（新しい接触）なら、前のストロークを先に終える。
            // 終えないと前の点から新しい点まで補間され、別の線がつながる。
            if new_contact && state.is_stroking() {
                *last = None;
                let _ = sender.send(Box::new(move |s: &mut PenDrawState| {
                    end_stroke(s, generation);
                }));
            }
            if *last != Some((pos, sample)) {
                *last = Some((pos, sample));
                let view = sample.map(to_view);
                let _ = sender.send(Box::new(move |s: &mut PenDrawState| {
                    apply_sample(s, generation, pos, view);
                }));
            }
            sender.request_repaint_after(POLL_INTERVAL);
        }
    }
}

/// `registry.rs` の `effect` 区画から `pen_draw` 画面用に配線される effect ドライバ。
#[cfg(not(target_arch = "wasm32"))]
pub fn pen_draw_effect(state: &PenDrawState, sender: &CompletionSender<PenDrawState>) {
    let view = sender.host_view();
    let pointer = view.canvas_pointer(fandhe_core::screens::pen_draw::CANVAS_ID);
    let pressed = view.canvas_pressed(fandhe_core::screens::pen_draw::CANVAS_ID);
    let released = view.canvas_released(fandhe_core::screens::pen_draw::CANVAS_ID);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    drive(
        state,
        sender,
        platform_pen_stylus().as_ref(),
        pointer,
        pressed,
        released,
        &mut last,
    );
}

/// DOM 出力の画面がキューに積む操作。世代はイベント時点の画面の世代（クリア前の操作は core が捨てる）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Sample {
        generation: u64,
        pos: (f32, f32),
        sample: PenSampleView,
    },
    End {
        generation: u64,
    },
}

/// 画面座標をキャンバスの論理座標（`CANVAS_SIZE` 四方）へ。矩形が潰れている・非有限なら `None`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn canvas_pos(client: (f64, f64), left_top: (f64, f64), size: (f64, f64)) -> Option<(f32, f32)> {
    let (w, h) = size;
    let ok = [client.0, client.1, left_top.0, left_top.1, w, h]
        .iter()
        .all(|v| v.is_finite());
    if !ok || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let k = f64::from(CANVAS_SIZE);
    Some((
        ((client.0 - left_top.0) * k / w) as f32,
        ((client.1 - left_top.1) * k / h) as f32,
    ))
}

/// キューの操作を順に画面へ反映する。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn apply_ops(s: &mut PenDrawState, ops: &[Op]) {
    for op in ops {
        match *op {
            Op::Sample {
                generation,
                pos,
                sample,
            } => apply_sample(s, generation, pos, Some(sample)),
            Op::End { generation } => end_stroke(s, generation),
        }
    }
}

/// DOM 出力の画面の `p`（種類・筆圧・傾き・状態の 4 行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &PenDrawState) -> Vec<String> {
    use fandhe_core::screens::pen_draw::{altitude_text, kind_text, pressure_text, status_text};
    vec![
        kind_text(s),
        pressure_text(s),
        altitude_text(s),
        status_text(s),
    ]
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面が使う wasm32 版の effect（#1521 で `fandhe-web-dom` の
/// `pen_stylus.rs` から移した）。公開入口（`web.rs` の `WebPen`）の購読とは別に、マウント root の Pointer Events を持つ。
///
/// - `mount_with_effect` はイベントのたびに root の子を全部作り直すため、キャンバス要素にはリスナーもポインタキャプチャも
///   置けない。変わらない root 要素に Pointer Events（down / move / up / cancel / lostpointercapture）を 1 度だけ登録し、
///   `pointerdown` の対象が `.fandhe-canvas` の内側のときだけ主ポインタ 1 本を追う
/// - イベントは操作のキューへ積むだけ。画面への反映は `requestAnimationFrame` の 1 本だけが 1 フレーム 1 回の
///   `apply_in_place` でまとめて行う（書き手 1 本）。全再構築すると「消す」の click が描いている間に成立しないため、
///   `p` の文と盤面だけを書き換える（#844）。盤面の要素は残るため、root で追っている pointer の流れも切れない
/// - 離す（終点を積んでから終える。筆圧は最後の接触サンプルを使う）・キャンセル・キャプチャ喪失・`blur`・`pagehide`・
///   非表示で接触なしに戻す
/// - マウントの破棄は `on_mount_release` に登録した `release_mount` でリスナー・rAF・キャプチャを外す
///
/// 守らない: 主ポインタ 1 本以外、coalesced / predicted events、点の上限 2000 と全再構築のコスト（`pen_draw::MAX_POINTS`）、
/// 複数タブ（ほかは `contract` の「Web（wasm32）」）。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use fandhe_core::screens::pen_draw::{PenDrawState, PenFailureView, PenStatus, apply_failure};
    use fandhe_platform_web::{Applier, on_mount_release, root_of};
    use js_sys::Reflect;
    use wasm_bindgen::prelude::*;

    use super::{Op, apply_ops, canvas_pos, paragraphs, to_view};
    use crate::web::sample_from_pointer;

    /// root に登録する Pointer Events。
    const POINTER_EVENTS: [&str; 5] = [
        "pointerdown",
        "pointermove",
        "pointerup",
        "pointercancel",
        "lostpointercapture",
    ];

    /// マウント単位の状態。closure は 1 度だけ作り、drop は `release_mount` だけで行う
    /// （実行中の closure を drop しない。`fandhe-cap-compass-heading` の Web の画面と同じ方針）。
    struct Entry {
        root: web_sys::Element,
        /// 画面の世代（effect が描画のたびに写す）。
        generation: u64,
        /// 追っている pointerId。
        active: Option<i32>,
        /// 最後の接触サンプルの筆圧。`pointerup` は pressure=0 を返すため、終点にはこれを使う。
        last_pressure: f32,
        queue: Vec<Op>,
        /// 予約済みの rAF。
        frame: Option<i32>,
        pointer: Closure<dyn FnMut(web_sys::PointerEvent)>,
        lifecycle: Closure<dyn FnMut()>,
        on_frame: Closure<dyn FnMut()>,
    }

    thread_local! {
        static ENTRIES: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    }

    /// 登録したリスナー・rAF・キャプチャを外し、進行中の追跡とキューを捨てる（冪等）。
    fn teardown(e: &mut Entry) {
        for name in POINTER_EVENTS {
            let _ = e
                .root
                .remove_event_listener_with_callback(name, e.pointer.as_ref().unchecked_ref());
        }
        if let Some(w) = web_sys::window() {
            for name in ["blur", "pagehide"] {
                let _ = w.remove_event_listener_with_callback(
                    name,
                    e.lifecycle.as_ref().unchecked_ref(),
                );
            }
            if let Some(d) = w.document() {
                let _ = d.remove_event_listener_with_callback(
                    "visibilitychange",
                    e.lifecycle.as_ref().unchecked_ref(),
                );
            }
            if let Some(h) = e.frame.take() {
                let _ = w.cancel_animation_frame(h);
            }
        }
        if let Some(id) = e.active.take() {
            let _ = e.root.release_pointer_capture(id);
        }
        e.queue.clear();
    }

    fn schedule(e: &mut Entry) {
        if e.frame.is_some() {
            return;
        }
        e.frame = web_sys::window().and_then(|w| {
            w.request_animation_frame(e.on_frame.as_ref().unchecked_ref())
                .ok()
        });
    }

    /// 追跡を終え、`End` を積む（キャプチャも外す）。
    fn finish(e: &mut Entry) {
        if let Some(id) = e.active.take() {
            let _ = e.root.release_pointer_capture(id);
            e.queue.push(Op::End {
                generation: e.generation,
            });
            schedule(e);
        }
    }

    fn push_sample(e: &mut Entry, ev: &web_sys::PointerEvent, release: bool) {
        let Some(canvas) = e.root.query_selector(".fandhe-canvas").ok().flatten() else {
            return;
        };
        let r = canvas.get_bounding_client_rect();
        let Some(pos) = canvas_pos(
            (f64::from(ev.client_x()), f64::from(ev.client_y())),
            (r.left(), r.top()),
            (r.width(), r.height()),
        ) else {
            return;
        };
        if !release {
            e.last_pressure = ev.pressure();
        }
        let sample = to_view(sample_from_pointer(
            &ev.pointer_type(),
            if release {
                e.last_pressure
            } else {
                ev.pressure()
            },
            ev.tilt_x() as f32,
            ev.tilt_y() as f32,
        ));
        e.queue.push(Op::Sample {
            generation: e.generation,
            pos,
            sample,
        });
        schedule(e);
    }

    fn handle_pointer(e: &mut Entry, ev: &web_sys::PointerEvent) {
        let id = ev.pointer_id();
        match ev.type_().as_str() {
            "pointerdown" => {
                let in_canvas = e.active.is_none()
                    && ev.button() == 0
                    && ev
                        .target()
                        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                        .and_then(|el| el.closest(".fandhe-canvas").ok().flatten())
                        .is_some_and(|c| e.root.contains(Some(&c)));
                if !in_canvas {
                    return;
                }
                e.active = Some(id);
                // 失敗しても続ける（キャプチャ無しでもキャンバス内は追える）。
                let _ = e.root.set_pointer_capture(id);
                ev.prevent_default();
                push_sample(e, ev, false);
            }
            "pointermove" => {
                if e.active == Some(id) {
                    push_sample(e, ev, false);
                }
            }
            // 離した位置を終点として積んでから終える（末尾の線分を失わない）。
            "pointerup" => {
                if e.active == Some(id) {
                    push_sample(e, ev, true);
                    finish(e);
                }
            }
            _ => {
                if e.active == Some(id) {
                    finish(e);
                }
            }
        }
    }

    fn new_entry(
        mount_id: u64,
        root: web_sys::Element,
        applier: &Applier<PenDrawState>,
        generation: u64,
    ) -> Entry {
        let pointer =
            Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
                ENTRIES.with(|m| {
                    if let Some(e) = m.borrow_mut().get_mut(&mount_id) {
                        handle_pointer(e, &ev);
                    }
                });
            });
        let lifecycle = Closure::<dyn FnMut()>::new(move || {
            ENTRIES.with(|m| {
                if let Some(e) = m.borrow_mut().get_mut(&mount_id) {
                    finish(e);
                }
            });
        });
        let frame_applier = applier.clone();
        let on_frame = Closure::<dyn FnMut()>::new(move || {
            // ENTRIES の borrow は apply の前に落とす（apply → effect が再び借りるため）。
            let ops = ENTRIES.with(|m| {
                m.borrow_mut()
                    .get_mut(&mount_id)
                    .map(|e| {
                        e.frame = None;
                        std::mem::take(&mut e.queue)
                    })
                    .unwrap_or_default()
            });
            if !ops.is_empty() {
                let patcher = frame_applier.clone();
                frame_applier.apply_in_place(
                    move |s| apply_ops(s, &ops),
                    move |root, s| {
                        fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
                            && patcher.patch_canvases(root, s)
                    },
                );
            }
        });
        Entry {
            root,
            generation,
            active: None,
            last_pressure: 0.0,
            queue: Vec::new(),
            frame: None,
            pointer,
            lifecycle,
            on_frame,
        }
    }

    /// root・window・document へリスナーを登録する。途中で失敗したら全部外して `Err`。
    fn register(e: &mut Entry) -> Result<(), ()> {
        let w = web_sys::window().ok_or(())?;
        let d = w.document().ok_or(())?;
        let ok = POINTER_EVENTS.iter().all(|n| {
            e.root
                .add_event_listener_with_callback(n, e.pointer.as_ref().unchecked_ref())
                .is_ok()
        }) && ["blur", "pagehide"].iter().all(|n| {
            w.add_event_listener_with_callback(n, e.lifecycle.as_ref().unchecked_ref())
                .is_ok()
        }) && d
            .add_event_listener_with_callback(
                "visibilitychange",
                e.lifecycle.as_ref().unchecked_ref(),
            )
            .is_ok();
        if ok {
            Ok(())
        } else {
            teardown(e);
            Err(())
        }
    }

    /// `mount_with_effect` へ渡す effect。再描画のたびに呼ばれるが、世代を写すだけで `apply` は
    /// 呼ばない（要求が無ければ何もしない。再描画ループを起こさない）。
    pub fn pen_draw_effect(state: &PenDrawState, applier: &Applier<PenDrawState>) {
        on_mount_release("pen-stylus", release_mount);
        let mount_id = applier.mount_id();
        let failed = matches!(state.status, PenStatus::Failure(_));
        let existed = ENTRIES.with(|m| {
            let mut m = m.borrow_mut();
            if let Some(e) = m.get_mut(&mount_id) {
                e.generation = state.generation;
                if failed {
                    teardown(e);
                }
                return true;
            }
            false
        });
        if existed || failed {
            return;
        }
        let Some(root) = root_of(mount_id) else {
            return;
        };
        let supported = web_sys::window()
            .is_some_and(|w| Reflect::has(&w, &JsValue::from_str("PointerEvent")).unwrap_or(false));
        if !supported {
            applier.apply(|s| apply_failure(s, PenFailureView::Unsupported));
            return;
        }
        let registered = ENTRIES.with(|m| {
            let mut e = new_entry(mount_id, root, applier, state.generation);
            let r = register(&mut e);
            m.borrow_mut().insert(mount_id, e);
            r
        });
        if registered.is_err() {
            applier.apply(|s| apply_failure(s, PenFailureView::Failed));
        }
    }

    /// マウント破棄時の解放（`on_mount_release` に登録）。closure はここで drop する。
    fn release_mount(mount_id: u64) {
        let removed = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id));
        if let Some(mut e) = removed {
            teardown(&mut e);
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use web_screen::pen_draw_effect;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::contract::UnsupportedPenStylus as Unsupported;
    use fandhe_core::screens::pen_draw::{PenStatus, clear};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl fandhe_runtime::RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _: Duration) {}
    }

    type Rx = std::sync::mpsc::Receiver<fandhe_runtime::Completion<PenDrawState>>;

    fn channel() -> (CompletionSender<PenDrawState>, Rx) {
        let (tx, rx) = std::sync::mpsc::channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    fn apply_all(rx: &Rx, s: &mut PenDrawState) -> usize {
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            c(s);
            n += 1;
        }
        n
    }

    struct Fake {
        out: fn() -> Result<Option<PenSample>, PenStylusError>,
        calls: AtomicUsize,
    }

    impl PenStylus for Fake {
        fn latest(&self) -> Result<Option<PenSample>, PenStylusError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (self.out)()
        }
    }

    fn fake(out: fn() -> Result<Option<PenSample>, PenStylusError>) -> Fake {
        Fake {
            out,
            calls: AtomicUsize::new(0),
        }
    }

    fn pen_sample() -> Result<Option<PenSample>, PenStylusError> {
        Ok(Some(PenSample::new(
            PointerKind::Pen,
            Some(0.8),
            Some(60.0),
        )))
    }

    #[test]
    fn unsupported_sends_failure_once_and_never_succeeds() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let mut last = None;
        drive(
            &s,
            &tx,
            &Unsupported,
            Some((5.0, 5.0)),
            false,
            None,
            &mut last,
        );
        assert_eq!(apply_all(&rx, &mut s), 1);
        assert_eq!(s.status, PenStatus::Failure(PenFailureView::Unsupported));
        // 失敗後は何も送らない。描画も受け付けない。
        drive(
            &s,
            &tx,
            &Unsupported,
            Some((6.0, 6.0)),
            false,
            None,
            &mut last,
        );
        assert_eq!(apply_all(&rx, &mut s), 0);
        assert_eq!(s.point_count(), 0);
    }

    #[test]
    fn internal_error_becomes_failed() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let f = fake(|| Err(PenStylusError::Internal));
        drive(&s, &tx, &f, Some((5.0, 5.0)), false, None, &mut None);
        apply_all(&rx, &mut s);
        assert_eq!(s.status, PenStatus::Failure(PenFailureView::Failed));
    }

    #[test]
    fn sample_is_drawn_and_duplicates_are_skipped() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let f = fake(pen_sample);
        let mut last = None;
        drive(&s, &tx, &f, Some((5.0, 5.0)), false, None, &mut last);
        assert_eq!(apply_all(&rx, &mut s), 1);
        assert_eq!(s.point_count(), 1);
        drive(&s, &tx, &f, Some((5.0, 5.0)), false, None, &mut last);
        assert_eq!(apply_all(&rx, &mut s), 0);
        drive(&s, &tx, &f, Some((9.0, 5.0)), false, None, &mut last);
        assert_eq!(apply_all(&rx, &mut s), 1);
    }

    #[test]
    fn release_sends_end_stroke_once() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let f = fake(pen_sample);
        let mut last = None;
        drive(&s, &tx, &f, Some((5.0, 5.0)), false, None, &mut last);
        apply_all(&rx, &mut s);
        assert!(s.is_stroking());
        drive(&s, &tx, &f, None, false, None, &mut last);
        assert_eq!(apply_all(&rx, &mut s), 1);
        assert_eq!(s.kind, None);
        drive(&s, &tx, &f, None, false, None, &mut last);
        assert_eq!(apply_all(&rx, &mut s), 0);
    }

    #[test]
    fn no_contact_ends_stroke_instead_of_drawing_unknown() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let mut last = None;
        drive(
            &s,
            &tx,
            &fake(pen_sample),
            Some((5.0, 5.0)),
            false,
            None,
            &mut last,
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.point_count(), 1);
        drive(
            &s,
            &tx,
            &fake(|| Ok(None)),
            Some((9.0, 5.0)),
            false,
            None,
            &mut last,
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.point_count(), 1);
        assert!(!s.is_stroking());
    }

    #[test]
    fn idle_frame_surfaces_unsupported_without_pointer() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        drive(&s, &tx, &Unsupported, None, false, None, &mut None);
        assert_eq!(apply_all(&rx, &mut s), 1);
        assert_eq!(s.status, PenStatus::Failure(PenFailureView::Unsupported));
    }

    #[test]
    fn idle_frame_primes_the_os_layer() {
        let (tx, _rx) = channel();
        let s = PenDrawState::default();
        let f = fake(|| Ok(None));
        drive(&s, &tx, &f, None, false, None, &mut None);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stale_generation_completion_is_dropped() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let f = fake(pen_sample);
        drive(&s, &tx, &f, Some((5.0, 5.0)), false, None, &mut None);
        // 完了が反映される前にクリアされた場合、古い世代の完了は捨てられる。
        clear(&mut s);
        apply_all(&rx, &mut s);
        assert_eq!(s.point_count(), 0);
    }

    #[test]
    fn new_contact_in_same_frame_starts_a_new_stroke() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let f = fake(pen_sample);
        let mut last = None;
        drive(&s, &tx, &f, Some((5.0, 5.0)), false, None, &mut last);
        apply_all(&rx, &mut s);
        assert!(s.is_stroking());
        // 同じフレームに離して別の位置を押した: 前の点から補間せず、新しい点 1 つだけになる。
        drive(&s, &tx, &f, Some((60.0, 5.0)), true, None, &mut last);
        assert_eq!(apply_all(&rx, &mut s), 2);
        assert_eq!(s.point_count(), 2);
        assert!(s.is_stroking());
    }

    #[test]
    fn tap_within_one_frame_draws_one_point() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        // 押下から解放までが 1 フレームに収まった: 押下中の位置は無く、離した位置だけが届く。
        // OS 側は離した時点で値を消しているので、一定の太さの点 1 つを描いて線を終える。
        drive(
            &s,
            &tx,
            &fake(|| Ok(None)),
            None,
            false,
            Some((5.0, 5.0)),
            &mut None,
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.point_count(), 1);
        assert!(!s.is_stroking());
    }

    #[test]
    fn release_draws_last_point_with_previous_sample() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let mut last = None;
        drive(
            &s,
            &tx,
            &fake(pen_sample),
            Some((5.0, 5.0)),
            false,
            None,
            &mut last,
        );
        apply_all(&rx, &mut s);
        let before = s.point_count();
        // 離したフレーム: OS 側の値は消えているが、前のフレームの値で最後の点を描く。
        drive(
            &s,
            &tx,
            &fake(|| Ok(None)),
            None,
            false,
            Some((9.0, 5.0)),
            &mut last,
        );
        apply_all(&rx, &mut s);
        assert!(s.point_count() > before);
        assert!(!s.is_stroking());
    }

    #[test]
    fn release_after_os_ended_stroke_adds_no_point() {
        let (tx, rx) = channel();
        let mut s = PenDrawState::default();
        let mut last = None;
        drive(
            &s,
            &tx,
            &fake(pen_sample),
            Some((5.0, 5.0)),
            false,
            None,
            &mut last,
        );
        apply_all(&rx, &mut s);
        // 押下中に OS 側が先に接触なしを返した: ここで線を終える。
        drive(
            &s,
            &tx,
            &fake(|| Ok(None)),
            Some((9.0, 5.0)),
            false,
            None,
            &mut last,
        );
        apply_all(&rx, &mut s);
        let before = s.point_count();
        assert!(!s.is_stroking());
        // 次のフレームで egui が離した位置を報告しても、離れた点を足さない。
        drive(
            &s,
            &tx,
            &fake(|| Ok(None)),
            None,
            false,
            Some((40.0, 5.0)),
            &mut last,
        );
        apply_all(&rx, &mut s);
        assert_eq!(s.point_count(), before);
    }

    #[test]
    fn canvas_pos_scales_and_rejects_bad_rects() {
        let p = canvas_pos((110.0, 70.0), (10.0, 20.0), (640.0, 640.0)).unwrap();
        assert_eq!(p, (50.0, 25.0));
        assert_eq!(canvas_pos((1.0, 1.0), (0.0, 0.0), (0.0, 10.0)), None);
        assert_eq!(canvas_pos((f64::NAN, 1.0), (0.0, 0.0), (10.0, 10.0)), None);
        assert_eq!(
            canvas_pos((1.0, 1.0), (0.0, 0.0), (f64::INFINITY, 10.0)),
            None
        );
    }

    /// DOM 出力の画面の操作キュー（#1521 で `fandhe-web-dom` の `pen_stylus.rs` から移した）。
    #[test]
    fn ops_draw_then_reset_display_and_drop_stale_generation() {
        let mut s = PenDrawState::default();
        let sample = to_view(crate::web::sample_from_pointer("pen", 0.5, 0.0, 0.0));
        let at = |x: f32| Op::Sample {
            generation: 0,
            pos: (x, 10.0),
            sample,
        };
        apply_ops(&mut s, &[at(10.0), at(30.0)]);
        assert_eq!(s.point_count(), 11);
        assert_eq!(s.status, PenStatus::Live);
        apply_ops(&mut s, &[Op::End { generation: 0 }]);
        assert_eq!(s.kind, None);
        assert_eq!(s.point_count(), 11);
        clear(&mut s);
        apply_ops(&mut s, &[at(10.0)]);
        assert_eq!(s.point_count(), 0);
    }
    /// 1 フレームの操作の反映を `p` と盤面の書き換えだけで済ませても、全再構築と同じ文になり、「消す」の行は反映の前の
    /// まま残る（盤面は `fandhe-web-dom` が全再構築と同じ変換で描き直す、#844）。
    #[test]
    fn ops_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::pen_draw::current_screen;
        let sample = to_view(crate::web::sample_from_pointer("pen", 0.5, 10.0, 0.0));
        let at = |x: f32| Op::Sample {
            generation: 0,
            pos: (x, 10.0),
            sample,
        };
        let mut s = PenDrawState::default();
        let before = render_headless(&current_screen(&s), &s);
        for ops in [vec![at(10.0), at(30.0)], vec![Op::End { generation: 0 }]] {
            apply_ops(&mut s, &ops);
            let mut rest = paragraphs(&s).into_iter();
            let patched: Vec<String> = before
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    if i == 0 || l.starts_with('(') {
                        l.clone()
                    } else {
                        rest.next().unwrap_or_default()
                    }
                })
                .collect();
            assert_eq!(rest.next(), None);
            assert_eq!(render_headless(&current_screen(&s), &s), patched);
        }
    }
}

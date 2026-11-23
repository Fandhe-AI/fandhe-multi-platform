//! nfc の Web（wasm32）実装（Issue #1046、#1508 で `fandhe-web-dom` から移した）。Web NFC（`NDEFReader.scan()`）で
//! 最初にかざした 1 枚の NDEF を読む。契約（写像表の Web 列・期限・守る範囲）の SSOT は `crate::contract` の
//! 「Web（wasm32）」節。
//!
//! 純関数（レコードの写像・上限・例外名・期限）は gate の外に置き、ネイティブのテストで確かめる。ブラウザに触れる部分は
//! wasm32 だけの `browser`。呼び出し元は wasm32 の `driver::platform_web_nfc()`（[`WebNfc`]、ページに 1 本）と、
//! DOM 出力の画面の effect（`driver::nfc_read_effect` の wasm32 版、マウントごと）。どちらも同じ読み取りの部品
//! （`begin` / `cancel`）を使う。画面の状態型（`fandhe_core::screens`）は参照しない（§8.1）。
//!
//! # 期限・ライフサイクル（契約表 1・2・3・9）
//!
//! - `scan()` は押下から続く同期区間で呼ぶ（transient activation と権限プロンプトのため、呼ぶ前に `await` を挟まない）。
//!   リスナーと期限タイマーは `scan()` より先に登録する（`scan()` の直後に届くイベントを落とさない）。
//! - 期限の起点は呼び出しの開始で、`performance.now()`（単調時計）で測る。期限後に届いた読み取りは成功にしない。
//! - 確定は 1 回だけ。確定の前にタイマー・リスナーを外し `abort()` してから結果を届けるので、確定後に届いた
//!   `reading` や `AbortError` は捨てられる。実行中の Closure は次のマイクロタスクで drop する。
//! - ページ非表示（`visibilitychange`）と `pagehide` は `Interrupted`（仕様上、非表示の間は NFC が止まるため期限まで待たない）。
//!
//! # 秘密値（契約表 8）
//!
//! タグの中身・URL・UID（`serialNumber`）・record の `id`・例外の `message` は読まない・出さない。
//! テキストは trim せず、URL は開かない。

use crate::contract::{
    MAX_NDEF_BYTES, NdefRecordView, NfcReadFailure, NfcReadOutcome, READ_DEADLINE, decode_text,
};

/// Web NFC の `NDEFRecord` から必要な値だけを写したもの。`id` と UID は読まない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct WebRecord {
    pub(crate) record_type: String,
    pub(crate) media_type: Option<String>,
    pub(crate) encoding: Option<String>,
    pub(crate) lang: Option<String>,
    pub(crate) data: Vec<u8>,
}

/// タグの中身を出さない Debug（契約表 8）。種類とバイト数だけを出し、`data`・`lang` 等の中身は出さない。
impl std::fmt::Debug for WebRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "WebRecord({}, len={})",
            self.record_type,
            self.data.len()
        )
    }
}

/// ペイロード長の合計が上限を超えるか。中身をコピーする前に `byteLength` だけで判定する。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn exceeds_limit(data_lens: &[usize]) -> bool {
    data_lens
        .iter()
        .try_fold(0usize, |a, &n| a.checked_add(n))
        .is_none_or(|sum| sum > MAX_NDEF_BYTES)
}

fn utf8(b: &[u8]) -> Result<String, NfcReadFailure> {
    std::str::from_utf8(b)
        .map(str::to_string)
        .map_err(|_| NfcReadFailure::Unreadable)
}

/// `text` レコードを `decode_text`（厳格な復号）に通せるペイロードへ組み直す。
fn text_view(r: &WebRecord) -> Result<NdefRecordView, NfcReadFailure> {
    let lang = r.lang.as_deref().unwrap_or("").as_bytes();
    if lang.len() > 0x3F {
        return Err(NfcReadFailure::Unreadable);
    }
    let mut status = lang.len() as u8;
    let mut body = r.data.clone();
    match r.encoding.as_deref().unwrap_or("utf-8") {
        "utf-8" | "" => {}
        // BOM 無しの BE は `decode_text` の既定どおり。
        "utf-16be" | "utf-16" => status |= 0x80,
        "utf-16le" => {
            status |= 0x80;
            if !body.starts_with(&[0xFF, 0xFE]) {
                body.splice(0..0, [0xFF, 0xFE]);
            }
        }
        _ => return Err(NfcReadFailure::Unreadable),
    }
    let mut payload = vec![status];
    payload.extend_from_slice(lang);
    payload.extend_from_slice(&body);
    decode_text(&payload)
}

/// 読んだレコード列を成功値へ写す。未知の型は `Unreadable`（fail-closed）、全件 `empty` なら `EmptyTag`。
/// `Other` の表示は Android の `parse_ndef` に揃える。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn outcome_from_records(
    records: Vec<WebRecord>,
) -> Result<NfcReadOutcome, NfcReadFailure> {
    let mut views = Vec::new();
    for r in &records {
        let len = r.data.len();
        let t = r.record_type.as_str();
        views.push(match t {
            "empty" => continue,
            "text" => text_view(r)?,
            "url" | "absolute-url" => NdefRecordView::Uri(utf8(&r.data)?),
            "mime" => NdefRecordView::Mime {
                type_name: r.media_type.clone().ok_or(NfcReadFailure::Unreadable)?,
                len,
            },
            "smart-poster" => NdefRecordView::Other {
                type_name: "Sp".into(),
                len,
            },
            "unknown" => NdefRecordView::Other {
                type_name: String::new(),
                len,
            },
            _ if t.starts_with(':') => NdefRecordView::Other {
                type_name: t[1..].to_string(),
                len,
            },
            _ if t.contains(':') => NdefRecordView::External {
                type_name: t.to_string(),
                len,
            },
            _ => return Err(NfcReadFailure::Unreadable),
        });
    }
    Ok(NfcReadOutcome::from_records(views))
}

/// 例外の `name` → 失敗。`message` は読まない。どの名前も成功にならない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn failure_from_error_name(name: Option<&str>) -> NfcReadFailure {
    match name {
        Some("NotAllowedError") => NfcReadFailure::PermissionDenied,
        Some("NotSupportedError") => NfcReadFailure::Unsupported,
        Some("AbortError") => NfcReadFailure::Interrupted,
        _ => NfcReadFailure::Failed,
    }
}

/// 開始から期限以上経ったか（`performance.now()` の単調時計、ミリ秒）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn is_late(started_ms: f64, now_ms: f64) -> bool {
    now_ms - started_ms >= READ_DEADLINE.as_secs_f64() * 1000.0
}

#[cfg(target_arch = "wasm32")]
pub use browser::WebNfc;
#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{OnDone, begin, cancel};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use js_sys::{Array, DataView, Function, Reflect, Uint8Array};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::{AbortController, EventTarget};

    use super::{
        NfcReadFailure, NfcReadOutcome, READ_DEADLINE, WebRecord, exceeds_limit,
        failure_from_error_name, is_late, outcome_from_records,
    };

    type Outcome = Result<NfcReadOutcome, NfcReadFailure>;
    type Cb = Closure<dyn FnMut(JsValue)>;
    /// 確定した結果を受け取る。引数は [`begin`] が返した読み取りの id。`begin` の中からは呼ばれない。
    pub(crate) type OnDone = Rc<dyn Fn(u64, Outcome)>;

    /// 飛行中の読み取り 1 件。`teardown` で解除してから drop する。
    struct Active {
        ctrl: AbortController,
        reader: EventTarget,
        on_reading: Cb,
        on_error: Cb,
        on_vis: Cb,
        on_hide: Cb,
        timer_id: i32,
        _timer_cb: Closure<dyn FnMut()>,
        on_done: OnDone,
    }

    thread_local! {
        static ACTIVE: RefCell<HashMap<u64, Active>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    fn get(o: &JsValue, k: &str) -> Option<JsValue> {
        Reflect::get(o, &JsValue::from_str(k))
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
    }

    /// 例外の `name` だけを失敗へ写す（`message` は読まない）。
    fn failure_of(err: &JsValue) -> NfcReadFailure {
        failure_from_error_name(get(err, "name").and_then(|v| v.as_string()).as_deref())
    }

    /// 解除を済ませる。実行中の Closure を自分の中で drop しないよう、drop は次のマイクロタスクへ送る。
    fn teardown(a: Active) {
        if let Some(w) = web_sys::window() {
            w.clear_timeout_with_handle(a.timer_id);
            let _ = w.remove_event_listener_with_callback(
                "pagehide",
                a.on_hide.as_ref().unchecked_ref(),
            );
            if let Some(d) = w.document() {
                let _ = d.remove_event_listener_with_callback(
                    "visibilitychange",
                    a.on_vis.as_ref().unchecked_ref(),
                );
            }
        }
        let _ = a
            .reader
            .remove_event_listener_with_callback("reading", a.on_reading.as_ref().unchecked_ref());
        let _ = a.reader.remove_event_listener_with_callback(
            "readingerror",
            a.on_error.as_ref().unchecked_ref(),
        );
        a.ctrl.abort();
        spawn_local(async move { drop(a) });
    }

    /// 読み取りを 1 回だけ確定する。解除してから結果を届け、次フレームを起こす。確定済み・取り消し済みなら何もしない。
    fn settle(id: u64, r: Outcome) {
        let Some(a) = ACTIVE.with(|m| m.borrow_mut().remove(&id)) else {
            return;
        };
        let on_done = a.on_done.clone();
        teardown(a);
        on_done(id, r);
        fandhe_runtime::request_repaint();
    }

    /// 結果を届けずに解除する（利用者の停止・マウントの破棄）。確定済みなら何もしない。
    pub(crate) fn cancel(id: u64) {
        if let Some(a) = ACTIVE.with(|m| m.borrow_mut().remove(&id)) {
            teardown(a);
        }
    }

    /// `reading` イベントの `message.records` を読む。コピーの前に合計長で上限を判定する。
    fn read_message(ev: &JsValue) -> Outcome {
        let records = get(ev, "message")
            .and_then(|m| get(&m, "records"))
            .and_then(|r| r.dyn_into::<Array>().ok())
            .ok_or(NfcReadFailure::Unreadable)?;
        let views: Vec<(JsValue, Option<DataView>)> = records
            .iter()
            .map(|r| {
                let dv = get(&r, "data").and_then(|d| d.dyn_into::<DataView>().ok());
                (r, dv)
            })
            .collect();
        let lens: Vec<usize> = views
            .iter()
            .map(|(_, dv)| dv.as_ref().map_or(0, |d| d.byte_length()))
            .collect();
        if exceeds_limit(&lens) {
            return Err(NfcReadFailure::TooLarge);
        }
        let mut out = Vec::with_capacity(views.len());
        for (r, dv) in views {
            let s = |k: &str| get(&r, k).and_then(|v| v.as_string());
            let data = dv.map_or_else(Vec::new, |d| {
                Uint8Array::new_with_byte_offset_and_length(
                    &d.buffer(),
                    d.byte_offset() as u32,
                    d.byte_length() as u32,
                )
                .to_vec()
            });
            out.push(WebRecord {
                record_type: s("recordType").ok_or(NfcReadFailure::Unreadable)?,
                media_type: s("mediaType"),
                encoding: s("encoding"),
                lang: s("lang"),
                data,
            });
        }
        outcome_from_records(out)
    }

    /// 1 枚の読み取りを始め、id を返す。結果は後で `on_done` に 1 回だけ届く（[`cancel`] したら届かない）。
    /// リスナー登録前・`scan()` の同期の失敗は `Err` で返し、`on_done` は呼ばない。
    ///
    /// 使える環境かは呼ぶたびに問う（`window` が secure context で `NDEFReader` がある。機種判定は置かない）。
    pub(crate) fn begin(on_done: OnDone) -> Result<u64, NfcReadFailure> {
        let window = web_sys::window().ok_or(NfcReadFailure::Unsupported)?;
        let win: JsValue = window.clone().into();
        let ctor = get(&win, "NDEFReader")
            .filter(|_| window.is_secure_context())
            .and_then(|c| c.dyn_into::<Function>().ok())
            .ok_or(NfcReadFailure::Unsupported)?;
        let started = now();
        let reader =
            Reflect::construct(&ctor, &Array::new()).map_err(|_| NfcReadFailure::Failed)?;
        let ctrl = AbortController::new().map_err(|_| NfcReadFailure::Failed)?;
        let target = reader
            .clone()
            .dyn_into::<EventTarget>()
            .map_err(|_| NfcReadFailure::Failed)?;
        let scan = get(&reader, "scan")
            .and_then(|f| f.dyn_into::<Function>().ok())
            .ok_or(NfcReadFailure::Failed)?;
        let id = NEXT_ID.with(|n| n.replace(n.get() + 1));

        let settle_with = |r: Outcome| move || settle(id, r.clone());
        let on_reading: Cb = Closure::new(move |ev: JsValue| {
            let r = if is_late(started, now()) {
                Err(NfcReadFailure::TimedOut)
            } else {
                read_message(&ev)
            };
            settle(id, r);
        });
        let on_error: Cb = {
            let f = settle_with(Err(NfcReadFailure::Unreadable));
            Closure::new(move |_| f())
        };
        let on_vis: Cb = {
            let f = settle_with(Err(NfcReadFailure::Interrupted));
            Closure::new(move |_| {
                if web_sys::window()
                    .and_then(|w| w.document())
                    .is_some_and(|d| d.hidden())
                {
                    f();
                }
            })
        };
        let on_hide: Cb = {
            let f = settle_with(Err(NfcReadFailure::Interrupted));
            Closure::new(move |_| f())
        };
        let timer_cb: Closure<dyn FnMut()> =
            Closure::new(settle_with(Err(NfcReadFailure::TimedOut)));

        // リスナーと期限タイマーを scan() より先に登録する（契約表 1）。
        let timer_id = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                timer_cb.as_ref().unchecked_ref(),
                READ_DEADLINE.as_millis() as i32,
            )
            .map_err(|_| NfcReadFailure::Failed)?;
        let _ =
            target.add_event_listener_with_callback("reading", on_reading.as_ref().unchecked_ref());
        let _ = target
            .add_event_listener_with_callback("readingerror", on_error.as_ref().unchecked_ref());
        let _ =
            window.add_event_listener_with_callback("pagehide", on_hide.as_ref().unchecked_ref());
        if let Some(d) = window.document() {
            let _ = d.add_event_listener_with_callback(
                "visibilitychange",
                on_vis.as_ref().unchecked_ref(),
            );
        }
        let signal = ctrl.signal();
        ACTIVE.with(|m| {
            m.borrow_mut().insert(
                id,
                Active {
                    ctrl,
                    reader: target,
                    on_reading,
                    on_error,
                    on_vis,
                    on_hide,
                    timer_id,
                    _timer_cb: timer_cb,
                    on_done,
                },
            )
        });

        // transient activation を保つため、ここまでに await を挟まない。
        let opts = js_sys::Object::new();
        let _ = Reflect::set(&opts, &JsValue::from_str("signal"), &signal);
        match scan.call1(&reader, &opts) {
            // resolve は何もしない（イベントを待つ）。reject は名前で確定する。
            Ok(p) => {
                spawn_local(async move {
                    if let Err(e) = JsFuture::from(js_sys::Promise::resolve(&p)).await {
                        settle(id, Err(failure_of(&e)));
                    }
                });
                Ok(id)
            }
            Err(e) => {
                cancel(id);
                Err(failure_of(&e))
            }
        }
    }

    /// ページに 1 本の読み取りの状態。
    enum Page {
        Idle,
        Reading(u64),
        Done(Outcome),
    }

    thread_local! {
        static PAGE: RefCell<Page> = const { RefCell::new(Page::Idle) };
    }

    /// Web NFC の同期の入口（`driver::platform_web_nfc()` が返す、契約は `crate::contract` の「Web（wasm32）」）。
    /// 読み取りはページに 1 本で、どの値から呼んでも同じ読み取りを指す。
    #[derive(Debug, Clone, Copy)]
    pub struct WebNfc(pub(crate) ());

    impl WebNfc {
        /// 前の結果を捨てて、操作 1 回で最初にかざした 1 枚を読み始める。押下に続く同期区間で呼ぶ。
        /// 読み取り中に呼んでも二重に始めない。始められない失敗（非対応等）はすぐ [`WebNfc::read`] に出る。
        pub fn start(&self) {
            crate::driver::register_teardown();
            if PAGE.with(|p| matches!(*p.borrow(), Page::Reading(_))) {
                return;
            }
            let on_done: OnDone = Rc::new(|id, r| {
                PAGE.with(|p| {
                    let mut p = p.borrow_mut();
                    if matches!(*p, Page::Reading(x) if x == id) {
                        *p = Page::Done(r);
                    }
                })
            });
            let next = match begin(on_done) {
                Ok(id) => Page::Reading(id),
                Err(f) => Page::Done(Err(f)),
            };
            PAGE.with(|p| *p.borrow_mut() = next);
        }

        /// 確定した結果。開始前・読み取り中・停止後は `None`。次の `start` か `stop` まで同じ値を返す。
        pub fn read(&self) -> Option<Result<NfcReadOutcome, NfcReadFailure>> {
            crate::driver::register_teardown();
            PAGE.with(|p| match &*p.borrow() {
                Page::Done(r) => Some(r.clone()),
                _ => None,
            })
        }

        /// 読み取り中なら解除と `abort()` を行い、結果を置かずに `None` へ戻す（取り消しは失敗にしない）。
        pub fn stop(&self) {
            crate::driver::register_teardown();
            if let Page::Reading(id) = PAGE.with(|p| p.replace(Page::Idle)) {
                cancel(id);
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use NfcReadFailure as F;

    #[test]
    fn web_record_debug_hides_contents() {
        let r = WebRecord {
            record_type: "text".into(),
            lang: Some("secretlang".into()),
            data: b"secret".to_vec(),
            ..Default::default()
        };
        let s = format!("{r:?}");
        assert!(!s.contains("secret") && !s.contains("115"), "{s}");
        assert!(s.contains("len=6"));
    }

    fn rec(t: &str, data: &[u8]) -> WebRecord {
        WebRecord {
            record_type: t.into(),
            data: data.to_vec(),
            ..Default::default()
        }
    }

    fn text(enc: Option<&str>, lang: Option<&str>, data: &[u8]) -> WebRecord {
        WebRecord {
            record_type: "text".into(),
            encoding: enc.map(Into::into),
            lang: lang.map(Into::into),
            data: data.to_vec(),
            ..Default::default()
        }
    }

    fn one(r: WebRecord) -> Result<NdefRecordView, F> {
        match outcome_from_records(vec![r])? {
            NfcReadOutcome::Read(mut v) if v.len() == 1 => Ok(v.remove(0)),
            o => panic!("1 件のはず: {o:?}"),
        }
    }

    fn t(lang: &str, s: &str) -> NdefRecordView {
        NdefRecordView::Text {
            lang: lang.into(),
            text: s.into(),
        }
    }

    #[test]
    fn text_encodings() {
        assert_eq!(
            one(text(Some("utf-8"), Some("ja"), " あ ".as_bytes())),
            Ok(t("ja", " あ "))
        );
        assert_eq!(one(text(None, None, b"x")), Ok(t("", "x")));
        assert_eq!(
            one(text(Some("utf-16le"), Some("en"), &[b'a', 0, b'b', 0])),
            Ok(t("en", "ab"))
        );
        // BOM が既にあれば二重に足さない。
        assert_eq!(
            one(text(Some("utf-16le"), Some("en"), &[0xFF, 0xFE, b'a', 0])),
            Ok(t("en", "a"))
        );
        assert_eq!(
            one(text(Some("utf-16be"), Some("en"), &[0, b'a'])),
            Ok(t("en", "a"))
        );
    }

    #[test]
    fn text_bad_inputs_are_unreadable() {
        let long = "a".repeat(64);
        for r in [
            text(Some("utf-8"), Some(&long), b"x"),
            text(Some("utf-8"), Some("en"), &[0xFF, 0xFE]),
            text(Some("utf-16le"), Some("en"), b"a"),
            text(Some("utf-16le"), Some("en"), &[0, 0xD8, 0x41, 0]),
            text(Some("latin1"), Some("en"), b"x"),
        ] {
            assert_eq!(one(r), Err(F::Unreadable));
        }
        // lang ちょうど 63 バイトは通る。
        assert!(one(text(None, Some(&"a".repeat(63)), b"x")).is_ok());
    }

    #[test]
    fn record_types() {
        assert_eq!(
            one(rec("url", b"https://a.example/")),
            Ok(NdefRecordView::Uri("https://a.example/".into()))
        );
        assert_eq!(one(rec("absolute-url", &[0xFF])), Err(F::Unreadable));
        let mime = WebRecord {
            media_type: Some("x/y".into()),
            ..rec("mime", b"abc")
        };
        assert_eq!(
            one(mime),
            Ok(NdefRecordView::Mime {
                type_name: "x/y".into(),
                len: 3
            })
        );
        assert_eq!(one(rec("mime", b"abc")), Err(F::Unreadable));
        assert_eq!(
            one(rec("smart-poster", b"ab")),
            Ok(NdefRecordView::Other {
                type_name: "Sp".into(),
                len: 2
            })
        );
        assert_eq!(
            one(rec("unknown", b"a")),
            Ok(NdefRecordView::Other {
                type_name: String::new(),
                len: 1
            })
        );
        assert_eq!(
            one(rec(":xyz", b"a")),
            Ok(NdefRecordView::Other {
                type_name: "xyz".into(),
                len: 1
            })
        );
        assert_eq!(
            one(rec("example.com:t", b"ab")),
            Ok(NdefRecordView::External {
                type_name: "example.com:t".into(),
                len: 2
            })
        );
        assert_eq!(one(rec("bogus", b"")), Err(F::Unreadable));
    }

    #[test]
    fn empty_records() {
        assert_eq!(outcome_from_records(vec![]), Ok(NfcReadOutcome::EmptyTag));
        assert_eq!(
            outcome_from_records(vec![rec("empty", b""), rec("empty", b"")]),
            Ok(NfcReadOutcome::EmptyTag)
        );
        let mixed = outcome_from_records(vec![rec("empty", b""), rec("url", b"u")]).unwrap();
        assert!(matches!(mixed, NfcReadOutcome::Read(v) if v.len() == 1));
    }

    #[test]
    fn size_limit_boundary() {
        assert!(!exceeds_limit(&[]));
        assert!(!exceeds_limit(&[MAX_NDEF_BYTES]));
        assert!(!exceeds_limit(&[MAX_NDEF_BYTES - 1, 1]));
        assert!(exceeds_limit(&[MAX_NDEF_BYTES, 1]));
        assert!(exceeds_limit(&[usize::MAX, 1]));
    }

    #[test]
    fn error_names_never_succeed() {
        assert_eq!(
            failure_from_error_name(Some("NotAllowedError")),
            F::PermissionDenied
        );
        assert_eq!(
            failure_from_error_name(Some("NotSupportedError")),
            F::Unsupported
        );
        assert_eq!(failure_from_error_name(Some("AbortError")), F::Interrupted);
        for n in [
            Some("NotReadableError"),
            Some("InvalidStateError"),
            Some("SecurityError"),
            Some(""),
            None,
        ] {
            assert_eq!(failure_from_error_name(n), F::Failed, "{n:?}");
        }
    }

    #[test]
    fn late_boundary() {
        assert!(!is_late(100.0, 30_099.0));
        assert!(is_late(100.0, 30_100.0));
        assert!(!is_late(100.0, f64::NAN));
    }
}

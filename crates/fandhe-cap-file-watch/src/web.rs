//! file-watch の Web 実装（Chrome 133+ の `FileSystemObserver` + OPFS。旧 #1414、#1514 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。部品を 3 つの使い手が使う。
//! - [`WebFileWatch`]: `driver::platform_file_watch()` の wasm32 分岐が返す [`FileWatch`] の実装（`#[fandhe::main]` の Web）
//! - [`start_scan`]: 公開入口 `begin_file_watch_scan` の非同期の走査（1 本だけ。期限つき）
//! - 部品（[`detect`]・[`open_dir`]・[`Observer`]・[`list_raw`]・[`run_op_locked`]）: `driver` の wasm32 版
//!   `file_watch_show_effect`（DOM 出力の画面。マウントごとに observer を 1 つ持つ）
//!
//! 公開入口と画面は observer も記録も共有しない（片方の `disconnect()` が他方を壊さない）。
//!
//! # 方式（ネイティブ 4 OS と同じ）
//!
//! オブザーバーの通知は「合図」で、`type` 以外（`changedHandle` 等）は読まない。`errored` だけが失敗で、
//! `unknown`・未知の種別は `Changed`（再走査が吸収する）。走査は `dir.entries()` の一覧と `getFile()` の
//! `size`・`lastModified` から [`folder_scan_from`] で作る。
//!
//! # Reflect を使う理由
//!
//! web-sys に `FileSystemObserver` が無く、OPFS の `createWritable` 等も不安定 API のため `js_sys::Reflect` で呼ぶ
//! （`web-sys` の feature は足さない）。
//!
//! 例外の `message`・ファイル名・内容は画面にも console にも出さない（security.md A09）。
//!
//! # 既知の天井
//!
//! ponytail: 走査は全エントリの `getFile()` を逐次待つ。数千件置かれると遅い。アプリ専用領域なので
//! 許容し、問題になれば `getFile` を上位 64 件の名前に絞る。

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::contract::{FileEntry, FolderScan, SCAN_DEADLINE, WatchSignal, folder_scan_from};

/// 一覧取りで得た 1 エントリの生値（JS の値を検証前のまま持つ）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawEntry {
    pub name: String,
    pub is_file: bool,
    pub size: f64,
    pub last_modified: f64,
}

/// 一覧の生値を走査結果へ写す純関数。dot 始まり・ファイル以外・不正な `size` は捨てる。
/// 更新時刻は等値比較にだけ使うので、不正値は `None`。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn scan_from_listing(entries: Vec<RawEntry>) -> FolderScan {
    let files = entries
        .into_iter()
        .filter(|e| e.is_file && !e.name.is_empty() && !e.name.starts_with('.'))
        .filter(|e| e.size.is_finite() && e.size >= 0.0 && e.size.fract() == 0.0)
        .map(|e| FileEntry {
            name: e.name,
            size: e.size as u64,
            modified: (e.last_modified.is_finite() && e.last_modified >= 0.0)
                .then(|| {
                    SystemTime::UNIX_EPOCH
                        .checked_add(Duration::from_millis(e.last_modified as u64))
                })
                .flatten(),
        })
        .collect();
    folder_scan_from(files)
}

/// オブザーバーの `records[].type` から合図を決める。`errored` だけが失敗で、
/// `unknown`・空・未知の種別は `Changed`（再走査で確かめる）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn signal_from_types(types: &[String]) -> WatchSignal {
    if types.iter().any(|t| t == "errored") {
        WatchSignal::Failed
    } else {
        WatchSignal::Changed
    }
}

/// 一覧全体（64 件の窓に依らない）から `sample-N.txt` の最大番号を返す。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn latest_sample(entries: &[RawEntry]) -> Option<u64> {
    entries
        .iter()
        .filter(|e| e.is_file)
        .filter_map(|e| crate::contract::sample_number(&e.name))
        .max()
}

/// 公開入口に届く `dir` を OPFS の根からの相対パスの成分へ分ける。空・絶対パス・`.` / `..`・dot 始まり・
/// UTF-8 でない成分を含むものは `None`（OPFS に触れずに断る。`contract` の「Web（wasm32）」）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn dir_components(dir: &Path) -> Option<Vec<String>> {
    // `components()` は途中・末尾の `.` を正規化で消すため、元の文字列を `/` で分けて調べる。
    let raw = dir.to_str()?;
    if raw.starts_with('/') {
        return None;
    }
    let mut out = Vec::new();
    for s in raw.split('/').filter(|s| !s.is_empty()) {
        if s.starts_with('.') {
            return None;
        }
        out.push(s.to_string());
    }
    (!out.is_empty()).then_some(out)
}

/// 開始から期限以上経ったか（`performance.now()` の単調時計、ミリ秒）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn past_deadline(started_ms: f64, now_ms: f64) -> bool {
    now_ms - started_ms >= SCAN_DEADLINE.as_secs_f64() * 1000.0
}

/// 画面の確認用のサンプル操作（画面の `OpKind` を持ち込まないための写し）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleOp {
    Create,
    Update,
    Delete,
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    Observer, WebFileWatch, detect, list_raw, observe, open_dir, run_op_locked, scan_running,
    start_scan,
};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::path::Path;
    use std::rc::Rc;

    use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use super::{
        RawEntry, SampleOp, dir_components, latest_sample, past_deadline, scan_from_listing,
        signal_from_types,
    };
    use crate::contract::{
        FileWatch, FolderScan, MAX_SAMPLE_BYTES, OnSignal, SAMPLE_INITIAL, SCAN_DEADLINE,
        WatchGuard, WatchSignal, next_sample_body, next_sample_number, sample_name,
    };
    use crate::error::FileWatchError;

    type ObserverCb = Closure<dyn FnMut(JsValue, JsValue)>;
    type EventCb = Closure<dyn FnMut(JsValue)>;

    /// Web Locks の名前（画面のサンプル操作を共有フォルダ単位で排他する）。
    const LOCK_NAME: &str = "file-watch";

    fn get(o: &JsValue, key: &str) -> JsValue {
        Reflect::get(o, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn call(obj: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f: Function = get(obj, method).dyn_into()?;
        let a = Array::new();
        for v in args {
            a.push(v);
        }
        f.apply(obj, &a)
    }

    /// `obj.method(...args)` を呼び、返った Promise を待つ。
    async fn call_await(obj: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let p: Promise = call(obj, method, args)?.dyn_into()?;
        JsFuture::from(p).await
    }

    fn opts(pairs: &[(&str, bool)]) -> JsValue {
        let o = Object::new();
        for (k, v) in pairs {
            let _ = Reflect::set(&o, &JsValue::from_str(k), &JsValue::from_bool(*v));
        }
        o.into()
    }

    fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
            .unwrap_or(f64::NAN)
    }

    /// 機能検出。secure context・`FileSystemObserver`・`navigator.storage.getDirectory` が
    /// 揃うときだけ `(コンストラクタ, storage)`。ブラウザ名では分岐しない。
    pub(crate) fn detect() -> Option<(Function, JsValue)> {
        let window = web_sys::window()?;
        if get(&window, "isSecureContext").as_bool() != Some(true) {
            return None;
        }
        let ctor: Function = get(&window, "FileSystemObserver").dyn_into().ok()?;
        let storage = get(&window.navigator(), "storage");
        get(&storage, "getDirectory")
            .is_function()
            .then_some((ctor, storage))
    }

    /// OPFS の根から `components` を順に開く。`create` なら無い成分を作る（アプリ専用の領域で、他を壊さない）。
    pub(crate) async fn open_dir(
        storage: &JsValue,
        components: &[String],
        create: bool,
    ) -> Result<JsValue, ()> {
        let mut dir = call_await(storage, "getDirectory", &[])
            .await
            .map_err(|_| ())?;
        for name in components {
            dir = call_await(
                &dir,
                "getDirectoryHandle",
                &[JsValue::from_str(name), opts(&[("create", create)])],
            )
            .await
            .map_err(|_| ())?;
        }
        Ok(dir)
    }

    /// 作業フォルダ直下の一覧を生値で取る。エントリ単位の失敗（一覧と `getFile` の間に消えた等）は
    /// そのエントリだけ捨て、一覧自体の失敗は `Err`。
    pub(crate) async fn list_raw(dir: &JsValue) -> Result<Vec<RawEntry>, ()> {
        let it = call(dir, "entries", &[]).map_err(|_| ())?;
        let mut out = Vec::new();
        loop {
            let r = call_await(&it, "next", &[]).await.map_err(|_| ())?;
            if get(&r, "done").as_bool().unwrap_or(true) {
                break;
            }
            let pair = get(&r, "value");
            let name = Reflect::get_u32(&pair, 0).ok().and_then(|n| n.as_string());
            let handle = Reflect::get_u32(&pair, 1).unwrap_or(JsValue::UNDEFINED);
            let Some(name) = name else { continue };
            if get(&handle, "kind").as_string().as_deref() != Some("file") {
                continue;
            }
            let Ok(file) = call_await(&handle, "getFile", &[]).await else {
                continue;
            };
            out.push(RawEntry {
                name,
                is_file: true,
                size: get(&file, "size").as_f64().unwrap_or(f64::NAN),
                last_modified: get(&file, "lastModified").as_f64().unwrap_or(f64::NAN),
            });
        }
        Ok(out)
    }

    /// `FileSystemObserver` 1 つ。drop で `disconnect()` してからコールバックを外す（契約表 9）。
    pub(crate) struct Observer {
        js: JsValue,
        _callback: ObserverCb,
    }

    impl Observer {
        /// observer を作る（まだ `observe` しない）。通知 1 回を合図 1 回にし、`on_signal` はマイクロタスクへ逃がして呼ぶ
        /// （同期に呼ぶと、呼び先が observer を drop して実行中のコールバック自身を壊しうるため）。
        pub(crate) fn new(ctor: &Function, on_signal: Rc<dyn Fn(WatchSignal)>) -> Result<Self, ()> {
            let callback: ObserverCb = Closure::new(move |records: JsValue, _observer: JsValue| {
                let types: Vec<String> = records
                    .dyn_into::<Array>()
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| get(&r, "type").as_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let signal = signal_from_types(&types);
                let f = on_signal.clone();
                spawn_local(async move { f(signal) });
            });
            let args = Array::new();
            args.push(callback.as_ref());
            let js = Reflect::construct(ctor, &args).map_err(|_| ())?;
            Ok(Self {
                js,
                _callback: callback,
            })
        }

        /// `observe` に渡す observer の JS 値。待つ間に drop されても `disconnect` 済みの observer を指すだけ。
        pub(crate) fn handle(&self) -> JsValue {
            self.js.clone()
        }
    }

    /// `observer.observe(dir, { recursive: false })` を待つ。
    pub(crate) async fn observe(observer: &JsValue, dir: &JsValue) -> Result<(), ()> {
        call_await(
            observer,
            "observe",
            &[dir.clone(), opts(&[("recursive", false)])],
        )
        .await
        .map(|_| ())
        .map_err(|_| ())
    }

    impl Drop for Observer {
        fn drop(&mut self) {
            let _ = call(&self.js, "disconnect", &[]);
        }
    }

    /// 例外が `NotFoundError` なら対象無し（`Ok(false)`）、それ以外は失敗。
    fn missing_or_failed(e: &JsValue) -> Result<bool, ()> {
        if get(e, "name").as_string().as_deref() == Some("NotFoundError") {
            Ok(false)
        } else {
            Err(())
        }
    }

    /// `createWritable` で全置換する。`write` / `close` が失敗したら `abort` して swap を残さない。
    async fn write_file(handle: &JsValue, body: &[u8]) -> Result<(), ()> {
        let w = call_await(handle, "createWritable", &[])
            .await
            .map_err(|_| ())?;
        let r = async {
            call_await(&w, "write", &[Uint8Array::from(body).into()]).await?;
            call_await(&w, "close", &[]).await
        }
        .await;
        if r.is_err() {
            let _ = call_await(&w, "abort", &[]).await;
            return Err(());
        }
        Ok(())
    }

    /// 共有フォルダ単位（Web Locks `file-watch`）で [`run_op`] を排他する。マウント間・タブ間で
    /// 「一覧 → 番号選択」「読み取り → 全置換」が交差して追記が消えるのを防ぐ。
    /// Web Locks が無い環境は失敗にする（排他なしで書いて嘘の成功にしない）。
    pub(crate) async fn run_op_locked(dir: JsValue, op: SampleOp) -> Result<bool, ()> {
        let window = web_sys::window().ok_or(())?;
        let locks = get(&window.navigator(), "locks");
        if !get(&locks, "request").is_function() {
            return Err(());
        }
        let cb = Closure::once_into_js(move || {
            wasm_bindgen_futures::future_to_promise(async move {
                run_op(&dir, op)
                    .await
                    .map(JsValue::from_bool)
                    .map_err(|()| JsValue::NULL)
            })
        });
        let p = call(&locks, "request", &[JsValue::from_str(LOCK_NAME), cb]).map_err(|_| ())?;
        let p: Promise = p.dyn_into().map_err(|_| ())?;
        JsFuture::from(p).await.map_err(|_| ())?.as_bool().ok_or(())
    }

    /// 確認用の操作。名前は一覧から得た `sample-N.txt` か `sample_name` で作ったものだけ（A03）。
    async fn run_op(dir: &JsValue, op: SampleOp) -> Result<bool, ()> {
        let raw = list_raw(dir).await?;
        let latest = latest_sample(&raw);
        match op {
            SampleOp::Create => {
                let n = next_sample_number(latest).ok_or(())?;
                let h = call_await(
                    dir,
                    "getFileHandle",
                    &[
                        JsValue::from_str(&sample_name(n)),
                        opts(&[("create", true)]),
                    ],
                )
                .await
                .map_err(|_| ())?;
                write_file(&h, SAMPLE_INITIAL.as_bytes()).await?;
                Ok(true)
            }
            SampleOp::Update => {
                let Some(n) = latest else { return Ok(false) };
                let h =
                    match call_await(dir, "getFileHandle", &[JsValue::from_str(&sample_name(n))])
                        .await
                    {
                        Ok(h) => h,
                        Err(e) => return missing_or_failed(&e),
                    };
                let file = call_await(&h, "getFile", &[]).await.map_err(|_| ())?;
                let size = get(&file, "size").as_f64().ok_or(())?;
                let current = if size <= MAX_SAMPLE_BYTES as f64 {
                    let buf = call_await(&file, "arrayBuffer", &[])
                        .await
                        .map_err(|_| ())?;
                    Some(Uint8Array::new(&buf).to_vec())
                } else {
                    None
                };
                write_file(&h, &next_sample_body(current.as_deref())).await?;
                Ok(true)
            }
            SampleOp::Delete => {
                let Some(n) = latest else { return Ok(false) };
                match call_await(dir, "removeEntry", &[JsValue::from_str(&sample_name(n))]).await {
                    Ok(_) => Ok(true),
                    Err(e) => missing_or_failed(&e),
                }
            }
        }
    }

    // ---- `FileWatch` の実装（`#[fandhe::main]` の Web）-----------------------------------------

    /// [`FileWatch`] の Web 実装。監視ごとの資源は id で引く登録表（thread_local。wasm32 は単一スレッド）に置き、
    /// guard は id だけを持つ（`Send` を満たすため）。
    #[derive(Debug, Clone, Copy, Default)]
    pub(crate) struct WebFileWatch;

    /// 監視 1 件。`observer` は `observe` の前に入れ、drop で `disconnect` する。
    struct Watch {
        on_signal: OnSignal,
        observer: Option<Observer>,
        /// `observe` が確定したか。`pageshow` の合図は確定した監視にだけ送る。
        started: bool,
    }

    thread_local! {
        static WATCHES: RefCell<HashMap<u64, Watch>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
        /// window の `pageshow`。ページ寿命と同じだけ持つ（1 度だけ付ける）。
        static PAGESHOW: RefCell<Option<EventCb>> = const { RefCell::new(None) };
    }

    /// drop で監視を止める。戻った後は合図を送らない（遅れて確定した開始も、マイクロタスクへ逃がした合図も
    /// 登録表に無い id として捨てる）。
    struct WebGuard(u64);

    impl WatchGuard for WebGuard {}

    impl Drop for WebGuard {
        fn drop(&mut self) {
            // 登録表の借用を外してから observer を drop する（disconnect）。
            let w = WATCHES.with(|w| w.borrow_mut().remove(&self.0));
            drop(w);
        }
    }

    fn alive(id: u64) -> bool {
        WATCHES.with(|w| w.borrow().contains_key(&id))
    }

    /// 合図を送って次フレームを起こす（egui の canvas はブラウザの callback だけでは描画しない）。
    /// 呼ぶ間は登録表を借用しない（送り先が guard を drop してよい）。
    fn send(id: u64, signal: WatchSignal) {
        let Some(f) = WATCHES.with(|w| w.borrow().get(&id).map(|x| x.on_signal.clone())) else {
            return;
        };
        f(signal);
        fandhe_runtime::request_repaint();
    }

    /// 失敗を 1 回だけ送る。資源を放してから届ける（以後この id の合図は捨てる）。
    fn fail(id: u64) {
        let Some(w) = WATCHES.with(|w| w.borrow_mut().remove(&id)) else {
            return;
        };
        let f = w.on_signal.clone();
        drop(w);
        f(WatchSignal::Failed);
        fandhe_runtime::request_repaint();
    }

    impl FileWatch for WebFileWatch {
        fn start(
            &self,
            dir: &Path,
            on_signal: OnSignal,
        ) -> Result<Box<dyn WatchGuard>, FileWatchError> {
            let components = dir_components(dir).ok_or(FileWatchError::Internal)?;
            let (ctor, storage) = detect().ok_or(FileWatchError::Unsupported)?;
            if !ensure_pageshow() {
                return Err(FileWatchError::Internal);
            }
            let id = NEXT_ID.with(|n| n.replace(n.get().wrapping_add(1)));
            WATCHES.with(|w| {
                w.borrow_mut().insert(
                    id,
                    Watch {
                        on_signal,
                        observer: None,
                        started: false,
                    },
                )
            });
            spawn_local(run(id, ctor, storage, components));
            Ok(Box::new(WebGuard(id)))
        }
    }

    /// 開始の本体。開けない・`observe` の失敗は [`WatchSignal::Failed`] を 1 回、確定したら `Changed` を 1 回送る。
    async fn run(id: u64, ctor: Function, storage: JsValue, components: Vec<String>) {
        let Ok(dir) = open_dir(&storage, &components, true).await else {
            return fail(id);
        };
        if !alive(id) {
            return;
        }
        let Ok(observer) = Observer::new(
            &ctor,
            Rc::new(move |signal| match signal {
                WatchSignal::Changed => send(id, WatchSignal::Changed),
                WatchSignal::Failed => fail(id),
            }),
        ) else {
            return fail(id);
        };
        let handle = observer.handle();
        // observe の前に登録する（登録から確定までの合図を落とさない。契約表 1）。止められていれば observer を捨てる。
        let observer = WATCHES.with(|w| match w.borrow_mut().get_mut(&id) {
            Some(x) => {
                x.observer = Some(observer);
                None
            }
            None => Some(observer),
        });
        if observer.is_some() {
            return;
        }
        if observe(&handle, &dir).await.is_err() {
            return fail(id);
        }
        if !alive(id) {
            // 待つ間に止められた。drop の disconnect が observe の確定より前だった場合に備え、もう一度外す。
            let _ = call(&handle, "disconnect", &[]);
            return;
        }
        WATCHES.with(|w| {
            if let Some(x) = w.borrow_mut().get_mut(&id) {
                x.started = true;
            }
        });
        // 起点の走査を促す。
        send(id, WatchSignal::Changed);
    }

    /// `pageshow`（`persisted` が真 = bfcache 復帰）: 確定した監視へ `Changed` を 1 回送る（離れている間の変化を拾う）。
    fn ensure_pageshow() -> bool {
        if PAGESHOW.with(|p| p.borrow().is_some()) {
            return true;
        }
        let Some(w) = web_sys::window() else {
            return false;
        };
        let cb: EventCb = Closure::new(|ev: JsValue| {
            if get(&ev, "persisted").as_bool() != Some(true) {
                return;
            }
            let ids: Vec<u64> = WATCHES.with(|w| {
                w.borrow()
                    .iter()
                    .filter(|(_, x)| x.started)
                    .map(|(id, _)| *id)
                    .collect()
            });
            for id in ids {
                send(id, WatchSignal::Changed);
            }
        });
        if call(
            &w,
            "addEventListener",
            &[JsValue::from_str("pageshow"), cb.as_ref().clone()],
        )
        .is_err()
        {
            return false;
        }
        PAGESHOW.with(|p| *p.borrow_mut() = Some(cb));
        true
    }

    // ---- 公開入口の走査（begin / poll / discard）----------------------------------------------

    thread_local! {
        /// 走っている走査の期限タイマーと Closure。`Some` の間は走査中（次の begin は busy）。
        /// 走査の連なりの終わりで空にする（Closure・捕捉データを持ち越さない）。
        static SCAN: RefCell<Option<Vec<Box<dyn Any>>>> = const { RefCell::new(None) };
    }

    /// 公開入口の走査が走っているか（一覧は中止できないため、discard・期限の後も一覧が終わるまで真）。
    pub(crate) fn scan_running() -> bool {
        SCAN.with(|s| s.borrow().is_some())
    }

    /// `components` を作らずに開いて直下を走査し、結果を `done` へ 1 度だけ渡す。呼ぶ前に [`detect`] と
    /// [`scan_running`] を確かめる。[`SCAN_DEADLINE`] を過ぎたら `Err(Internal)`（期限の後に届いた成功も同じ）。
    pub(crate) fn start_scan(
        storage: JsValue,
        components: Vec<String>,
        done: impl FnOnce(Result<FolderScan, FileWatchError>) + 'static,
    ) {
        type Done = Box<dyn FnOnce(Result<FolderScan, FileWatchError>)>;
        let done: Rc<RefCell<Option<Done>>> = Rc::new(RefCell::new(Some(Box::new(done))));
        let finish = {
            let done = done.clone();
            move |r| {
                let f = done.borrow_mut().take();
                if let Some(f) = f {
                    f(r);
                }
            }
        };
        let started = now_ms();
        let window = web_sys::window();
        let on_timer = Closure::<dyn FnMut()>::new({
            let finish = finish.clone();
            move || finish(Err(FileWatchError::Internal))
        });
        let timer = window.as_ref().and_then(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_0(
                on_timer.as_ref().unchecked_ref(),
                SCAN_DEADLINE.as_millis() as i32,
            )
            .ok()
        });
        SCAN.with(|s| *s.borrow_mut() = Some(vec![Box::new(on_timer) as Box<dyn Any>]));
        spawn_local(async move {
            let r = match open_dir(&storage, &components, false).await {
                Ok(dir) => list_raw(&dir).await.map(scan_from_listing),
                Err(()) => Err(()),
            }
            .map_err(|()| FileWatchError::Internal);
            if let (Some(w), Some(t)) = (&window, timer) {
                w.clear_timeout_with_handle(t);
            }
            let r = if past_deadline(started, now_ms()) {
                Err(FileWatchError::Internal)
            } else {
                r
            };
            finish(r);
            // 連なりの終わり。タイマーの Closure と捕捉した `done` を放し、次の begin を受け付ける。
            let keep = SCAN.with(|s| s.borrow_mut().take());
            drop(keep);
        });
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn raw(name: &str, is_file: bool, size: f64, lm: f64) -> RawEntry {
        RawEntry {
            name: name.into(),
            is_file,
            size,
            last_modified: lm,
        }
    }

    #[test]
    fn listing_drops_dot_dirs_and_bad_sizes() {
        let s = scan_from_listing(vec![
            raw("b.txt", true, 2.0, 5.0),
            raw(".hidden", true, 1.0, 1.0),
            raw("dir", false, 0.0, 1.0),
            raw("neg", true, -1.0, 1.0),
            raw("nan", true, f64::NAN, 1.0),
            raw("frac", true, 1.5, 1.0),
            raw("a.txt", true, 0.0, f64::NAN),
        ]);
        let names: Vec<_> = s.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        assert_eq!(s.files[0].modified, None);
        assert!(s.files[1].modified.is_some());
    }

    #[test]
    fn listing_truncates_deterministically_and_empty_is_ok() {
        let all: Vec<_> = (0..70)
            .rev()
            .map(|i| raw(&format!("f{i:03}"), true, 1.0, 1.0))
            .collect();
        let s = scan_from_listing(all);
        assert_eq!(s.files.len(), 64);
        assert!(s.truncated);
        assert_eq!(s.files[0].name, "f000");
        let e = scan_from_listing(vec![]);
        assert!(e.files.is_empty() && !e.truncated);
    }

    #[test]
    fn only_errored_is_failure() {
        let t =
            |v: &[&str]| signal_from_types(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(t(&["appeared", "errored"]), WatchSignal::Failed);
        for ok in [
            "appeared",
            "disappeared",
            "modified",
            "moved",
            "unknown",
            "x",
        ] {
            assert_eq!(t(&[ok]), WatchSignal::Changed);
        }
        assert_eq!(t(&[]), WatchSignal::Changed);
    }

    #[test]
    fn latest_sample_ignores_non_matching() {
        let e = vec![
            raw("sample-7.txt", true, 1.0, 1.0),
            raw("sample-007.txt", true, 1.0, 1.0),
            raw("sample-x.txt", true, 1.0, 1.0),
            raw("sample-1234567.txt", true, 1.0, 1.0),
            raw("sample-9.txt", false, 0.0, 1.0),
        ];
        assert_eq!(latest_sample(&e), Some(7));
        assert_eq!(latest_sample(&[]), None);
    }

    #[test]
    fn dir_accepts_only_plain_relative_components() {
        assert_eq!(
            dir_components(Path::new("file-watch")),
            Some(vec!["file-watch".to_string()])
        );
        assert_eq!(
            dir_components(Path::new("a/b")),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        for bad in ["", "/a", "a/../b", "./a", "a/./b", "a/.", "a/.hidden", ".."] {
            assert_eq!(dir_components(Path::new(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn deadline_is_inclusive() {
        let ms = SCAN_DEADLINE.as_secs_f64() * 1000.0;
        assert!(!past_deadline(100.0, 100.0 + ms - 1.0));
        assert!(past_deadline(100.0, 100.0 + ms));
        // performance.now() が取れない（NaN）なら期限切れにしない（タイマーが切る）。
        assert!(!past_deadline(f64::NAN, 1.0));
    }
}

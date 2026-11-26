//! file-association の Web（wasm32）実装（#1519 で `fandhe-web-dom` の `file_association` から移した。契約は `contract` の
//! 「Web（wasm32）」）。
//!
//! PWA の manifest `file_handlers` で `.txt` を宣言し、インストール済みのアプリから開かれると `window.launchQueue` の consumer に
//! `FileSystemFileHandle` が届く。web-sys に `LaunchQueue` は無く、`FileSystemFileHandle` も unstable API のため `js_sys::Reflect` で
//! 呼ぶ。読み取りは自前の `read_launched` で行う（大きすぎると読めないを `DropError` の型で区別するため）。上限は
//! `MAX_FILE_BYTES` だけを参照する。
//!
//! consumer・待ち行列・受け口はページに 1 つで、公開入口（[`WebFileAssociation`]）と DOM 出力の画面（`driver` の wasm32 版 effect）
//! が共有する。マウントごとの資源は通知先だけで、`on_mount_release` で外す。画面の型には触れない（画面への写像は `driver`）。
//!
//! 守る: 1 プロセス内の受信順、非対応ブラウザで空の Waiting を成功として出さないこと、通常起動（`files` が空）を失敗として
//! 数えないこと、読めない・大きすぎるを成功にしないこと、名前・中身・例外を `console` へ出さないこと。
//! 守らない: 未インストールの PWA、Chromium 以外・Chrome Android（`launchQueue` が無く「未対応」を出す）、`launch_handler` を
//! 指定しないため複数ウィンドウが開きうること、複数タブ。

use fandhe_device::drag_drop::DropError;
use fandhe_device::file_picker::MAX_FILE_BYTES;

use crate::accepts;

/// ハンドルを読んでよいか。ディレクトリ・名前が取れない・拡張子の不一致は拒否として数える。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn admit(kind: Option<&str>, name: Option<&str>) -> bool {
    kind == Some("file") && accepts(name, None)
}

/// サイズを検査する。`usize` へ変換する前に `f64` のまま比べ、NaN・負値も弾く。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn check_size(len: f64) -> Result<(), DropError> {
    if len >= 0.0 && len <= MAX_FILE_BYTES as f64 {
        Ok(())
    } else {
        Err(DropError::TooLarge)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use wasm::{WebFileAssociation, watch};

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::rc::Rc;

    use fandhe_device::drag_drop::DropError;
    use fandhe_device::file_picker::PickedFile;
    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::File;

    use super::{admit, check_size};
    use crate::{FileAssociation, FileAssociationError, FileInbox, FileSnapshot};

    static INBOX: FileInbox = FileInbox::new();

    type Notify = Rc<dyn Fn()>;
    type ConsumerSlot = RefCell<Option<Closure<dyn FnMut(JsValue)>>>;

    thread_local! {
        /// ページに 1 個だけの consumer closure（破棄しない。マウントごとに増えない）。
        static CONSUMER: ConsumerSlot = const { RefCell::new(None) };
        /// consumer 登録の結果（初回に確定）。
        static SUPPORTED: Cell<Option<bool>> = const { Cell::new(None) };
        /// 未処理のハンドル。受信順を保つため 1 件ずつ処理する。
        static QUEUE: RefCell<VecDeque<JsValue>> = const { RefCell::new(VecDeque::new()) };
        static DRAINING: Cell<bool> = const { Cell::new(false) };
        /// マウントごとの通知先。`None` は「非対応を送信済み」の印。
        static WATCHERS: RefCell<HashMap<u64, Option<Notify>>> = RefCell::new(HashMap::new());
    }

    fn get(obj: &JsValue, key: &str) -> Option<JsValue> {
        Reflect::get(obj, &JsValue::from_str(key)).ok()
    }

    /// `launchQueue.setConsumer` を 1 回だけ登録する。無い・例外ならブラウザ非対応。
    fn install_consumer() -> bool {
        if let Some(v) = SUPPORTED.with(Cell::get) {
            return v;
        }
        let ok = try_install();
        SUPPORTED.with(|s| s.set(Some(ok)));
        ok
    }

    fn try_install() -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let w: JsValue = window.into();
        let Some(queue) = get(&w, "launchQueue").filter(JsValue::is_object) else {
            return false;
        };
        let Some(set) = get(&queue, "setConsumer").filter(JsValue::is_function) else {
            return false;
        };
        let closure = Closure::<dyn FnMut(JsValue)>::new(on_launch);
        let ok = Function::from(set)
            .call1(&queue, closure.as_ref().unchecked_ref())
            .is_ok();
        if ok {
            CONSUMER.with(|c| *c.borrow_mut() = Some(closure));
        }
        ok
    }

    /// launch ごとに呼ばれる。`files` が空（通常のナビゲーション起動）は何も数えない。
    fn on_launch(params: JsValue) {
        let Some(files) = get(&params, "files").filter(JsValue::is_object) else {
            return;
        };
        let files: Array = files.unchecked_into();
        if files.length() == 0 {
            return;
        }
        QUEUE.with(|q| q.borrow_mut().extend(files.iter()));
        if !DRAINING.with(|d| d.replace(true)) {
            wasm_bindgen_futures::spawn_local(drain());
        }
    }

    async fn drain() {
        while let Some(handle) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
            handle_one(handle).await;
            notify();
        }
        DRAINING.with(|d| d.set(false));
    }

    async fn handle_one(handle: JsValue) {
        let kind = get(&handle, "kind").and_then(|v| v.as_string());
        let name = get(&handle, "name").and_then(|v| v.as_string());
        if !admit(kind.as_deref(), name.as_deref()) {
            INBOX.reject();
            return;
        }
        let name = name.unwrap_or_default();
        let result = match get_file(&handle).await {
            Some(file) => read_launched(file, name).await,
            None => Err(DropError::Unreadable),
        };
        // 受信時刻は表示用なので壁時計でよい（経過時間には使わない。wasm32 では `SystemTime::now()` が panic する）。
        INBOX.record(result, js_sys::Date::now() as u64);
    }

    async fn get_file(handle: &JsValue) -> Option<File> {
        let f = get(handle, "getFile").filter(JsValue::is_function)?;
        let p = Function::from(f).call0(handle).ok()?;
        let v = JsFuture::from(js_sys::Promise::from(p)).await.ok()?;
        v.dyn_into::<File>().ok()
    }

    /// 読む前の `File.size()` と読んだ後の `byte_length()` で 2 回サイズを確かめる。
    // ponytail: 最大 8 MiB を Vec へ一度コピーする（`record` が bytes.len() でサイズを決めるため）。
    // 問題になったら `record` にサイズを別に渡す口を足す。
    async fn read_launched(file: File, name: String) -> Result<PickedFile, DropError> {
        check_size(file.size())?;
        let raw = JsFuture::from(file.array_buffer())
            .await
            .map_err(|_| DropError::Unreadable)?;
        let buf: js_sys::ArrayBuffer = raw.dyn_into().map_err(|_| DropError::Unreadable)?;
        check_size(buf.byte_length() as f64)?;
        Ok(PickedFile {
            name,
            bytes: js_sys::Uint8Array::new(&buf).to_vec(),
        })
    }

    /// 全マウントへ知らせ、`#[fandhe::main]` の画面の再描画も頼む。通知先が同期で再描画しても
    /// `WATCHERS` を借用していないよう、先に複製する。
    fn notify() {
        let watchers: Vec<Notify> =
            WATCHERS.with(|w| w.borrow().values().flatten().cloned().collect());
        for n in watchers {
            n();
        }
        fandhe_runtime::request_repaint();
    }

    /// DOM 出力の画面のマウント `mount_id` の通知先を 1 回だけ登録する。登録済みなら `None`、初回は
    /// `Some(対応しているか)`（非対応なら `notify` は捨て、印だけ残して再描画のループを作らない）。
    pub(crate) fn watch(mount_id: u64, notify: impl Fn() + 'static) -> Option<bool> {
        if WATCHERS.with(|w| w.borrow().contains_key(&mount_id)) {
            return None;
        }
        fandhe_platform_web::on_mount_release("file_association", release_mount);
        let ok = install_consumer();
        let n = ok.then(|| Rc::new(notify) as Notify);
        WATCHERS.with(|w| w.borrow_mut().insert(mount_id, n));
        Some(ok)
    }

    /// マウント破棄時に通知先を外す。consumer と受け口はページの寿命のあいだ残す。
    fn release_mount(mount_id: u64) {
        WATCHERS.with(|w| w.borrow_mut().remove(&mount_id));
    }

    /// `platform_file_association()` の wasm32 分岐が返す実装。
    pub(crate) struct WebFileAssociation;

    impl FileAssociation for WebFileAssociation {
        /// consumer をまだ登録していなければここで登録する。
        fn snapshot(&self) -> Result<FileSnapshot, FileAssociationError> {
            if install_consumer() {
                Ok(INBOX.snapshot())
            } else {
                Err(FileAssociationError::Unsupported)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admit_only_txt_files() {
        assert!(admit(Some("file"), Some("a.TXT")));
        for (k, n) in [
            (Some("directory"), Some("a.txt")),
            (None, Some("a.txt")),
            (Some("file"), None),
            (Some("file"), Some("a.md")),
            (Some("file"), Some("a/b.txt")),
            (Some("file"), Some(".txt")),
        ] {
            assert!(!admit(k, n), "{k:?} {n:?}");
        }
    }

    #[test]
    fn check_size_boundaries() {
        assert!(check_size(MAX_FILE_BYTES as f64).is_ok());
        assert!(check_size(0.0).is_ok());
        for bad in [MAX_FILE_BYTES as f64 + 1.0, f64::NAN, -1.0] {
            assert_eq!(check_size(bad), Err(DropError::TooLarge));
        }
    }
}

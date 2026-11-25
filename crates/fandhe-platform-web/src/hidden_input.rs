//! 隠した `<input>` でブラウザの選択画面を開く土台（`wasm32` 専用、#1515）。
//!
//! 契約は crate doc の「隠した input 要素」節。file-picker（tsv-parse を含む）・photo-picker・barcode-scan・video-capture・
//! color-picker の Web 実装（移す前は `fandhe-web-dom`）が呼び、`<input>` の生成・購読・解放を自分で持たない。
//! 確定・閉じる・マウント破棄のどの経路も [`teardown`] を通し、確定の後に表へ何も残さない。

use std::cell::{Cell, RefCell};

use js_sys::{Function, Reflect};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Event, File, HtmlElement, HtmlInputElement};

use crate::mount::on_mount_release;

/// 入力の持ち主。機能の id と組で、同時に開いておける入力を 1 つに絞る単位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOwner {
    /// 画面（DOM 出力）のマウント。値は `Applier::mount_id`。マウントの破棄で土台が閉じる。
    Mount(u64),
    /// 機能 crate の公開入口。画面とは別の入力で、持ち主（`discard_*` 等）が [`close_input`] で閉じる。
    Public,
}

/// 開けなかった理由。`Err` のときは足した要素・購読を残さず、完了の手は呼ばずに drop する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// `type` を読み戻すと要求した型でない（`<input type="color">` を持たないブラウザ）。
    Unsupported,
    /// `document.body` が無い・要素を作れない・購読できない・`showPicker()` が例外を出した。
    Failed,
}

/// [`read_file`] の失敗。上限超過と読み取り失敗を分けて返す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// `File::size()` か読んだ長さが上限を超えた。
    TooLarge,
    /// `arrayBuffer()` の reject・型の変換に失敗した。
    Failed,
}

/// 確定のときに呼ぶ手。要素（DOM から外した後）と確定したイベントの種類を受け取り、機能へ渡す値を作る。
type Done = Box<dyn FnOnce(&HtmlInputElement, &str)>;

/// 開いている入力 1 つ分。
struct Entry {
    id: &'static str,
    owner: InputOwner,
    /// 開くたびに採番する。閉じた・置き換えた後に届いた確定を新しい入力へ取り違えないため。
    seq: u64,
    events: &'static [&'static str],
    input: HtmlInputElement,
    on_event: Closure<dyn FnMut(Event)>,
    done: Done,
}

/// 破棄時の解放の登録キー（`on_mount_release`）。
const RELEASE_KEY: &str = "platform-web-hidden-input";
/// file は `cancel` でも確定する（`cancel` を出さないブラウザでは確定せず、持ち主が閉じる）。
const FILE_EVENTS: &[&str] = &["change", "cancel"];
/// color には閉じた通知が無い。
const COLOR_EVENTS: &[&str] = &["change"];

thread_local! {
    static ACTIVE: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static NEXT_SEQ: Cell<u64> = const { Cell::new(0) };
}

/// `hit` に当たる記録を表から外して返す。後片付け（drop を含む）は借用を落とした後で行う。
fn take(hit: impl Fn(&Entry) -> bool) -> Vec<Entry> {
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let (gone, keep) = std::mem::take(&mut *a).into_iter().partition(hit);
        *a = keep;
        gone
    })
}

/// 購読を外して要素を DOM から除き、`Closure` を drop する。要素と完了の手を返す。
fn teardown(e: Entry) -> (HtmlInputElement, Done) {
    for ev in e.events {
        let _ = e
            .input
            .remove_event_listener_with_callback(ev, e.on_event.as_ref().unchecked_ref());
    }
    e.input.remove();
    (e.input, e.done)
}

/// `seq` の入力を確定する。閉じた・置き換えた後なら何もしない。
fn settle(seq: u64, ty: String) {
    let Some(e) = take(|e| e.seq == seq).pop() else {
        return;
    };
    let (input, done) = teardown(e);
    done(&input, &ty);
}

/// `id` と `owner` の組の入力を閉じる。完了の手は呼ばずに drop する。開いていなければ何もしない。
///
/// ブラウザの選択画面はページから閉じられないため、閉じた後に選ばれた値は届かない。
pub fn close_input(id: &'static str, owner: InputOwner) {
    for e in take(|e| e.id == id && e.owner == owner) {
        drop(teardown(e));
    }
}

/// 破棄された画面のマウントの入力を、機能を問わず閉じる（`on_mount_release` から呼ばれる）。
fn release_mount(mount_id: u64) {
    for e in take(|e| e.owner == InputOwner::Mount(mount_id)) {
        drop(teardown(e));
    }
}

fn body() -> Option<HtmlElement> {
    web_sys::window()?.document()?.body()
}

/// 要素を作って `type` を確かめる。読み戻した `type` が違えば `Unsupported`。
fn new_input(ty: &str) -> Result<HtmlInputElement, OpenError> {
    let input = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.create_element("input").ok())
        .and_then(|e| e.dyn_into::<HtmlInputElement>().ok())
        .ok_or(OpenError::Failed)?;
    input.set_type(ty);
    if input.type_() != ty {
        return Err(OpenError::Unsupported);
    }
    Ok(input)
}

/// 購読して `document.body` 直下へ足し、表へ記録する。失敗したら足した分を外して `Err`。
fn attach(
    id: &'static str,
    owner: InputOwner,
    input: HtmlInputElement,
    events: &'static [&'static str],
    done: Done,
) -> Result<(), OpenError> {
    if let InputOwner::Mount(_) = owner {
        on_mount_release(RELEASE_KEY, release_mount);
    }
    let seq = NEXT_SEQ.with(|c| c.replace(c.get().wrapping_add(1)));
    let on_event = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
        let ty = e.type_();
        // 実行中の Closure を自分の中で drop しないよう、後片付けと完了の手は次のタスクで行う。
        wasm_bindgen_futures::spawn_local(async move { settle(seq, ty) });
    });
    let entry = Entry {
        id,
        owner,
        seq,
        events,
        input,
        on_event,
        done,
    };
    let listening = events.iter().all(|ev| {
        entry
            .input
            .add_event_listener_with_callback(ev, entry.on_event.as_ref().unchecked_ref())
            .is_ok()
    });
    // マウントの root は再描画で作り直されるため、`document.body` 直下へ置く。
    if !listening || body().is_none_or(|b| b.append_child(&entry.input).is_err()) {
        drop(teardown(entry));
        return Err(OpenError::Failed);
    }
    ACTIVE.with(|a| a.borrow_mut().push(entry));
    Ok(())
}

/// 隠した `<input type="file">` を開く。`done` は選ばれた 1 つ目の `File`（空・`cancel` は `None`）で 1 回だけ呼ぶ。
///
/// 同じ組の入力が残っていれば先に閉じる（古い `done` は呼ばない）。ユーザー操作の同期区間で呼ぶこと
/// （この中の `click()` の前に `await` を挟まない）。`capture` は HTML Media Capture（例: `environment`）。
pub fn open_file_input(
    id: &'static str,
    owner: InputOwner,
    accept: Option<&str>,
    capture: Option<&str>,
    done: impl FnOnce(Option<File>) + 'static,
) -> Result<(), OpenError> {
    close_input(id, owner);
    let input = new_input("file")?;
    let _ = input.set_attribute("hidden", "");
    if let Some(accept) = accept {
        let _ = input.set_attribute("accept", accept);
    }
    if let Some(capture) = capture {
        let _ = input.set_attribute("capture", capture);
    }
    let done: Done = Box::new(move |input: &HtmlInputElement, ty: &str| {
        let file = (ty == "change")
            .then(|| input.files().and_then(|l| l.get(0)))
            .flatten();
        done(file);
    });
    attach(id, owner, input.clone(), FILE_EVENTS, done)?;
    input.click();
    Ok(())
}

/// `<input type="color">` を `initial`（`#rrggbb`）で開く。`done` は `change` の `value` で 1 回だけ呼ぶ（検査は機能側）。
///
/// `showPicker()` は描画されない要素で例外になりうるため `hidden` にせず 1px・透明で置き、有れば `showPicker()`、
/// 無ければ `click()` で開く。閉じた通知は無いので、選ばずに閉じたときは持ち主が [`close_input`] で閉じる。
pub fn open_color_input(
    id: &'static str,
    owner: InputOwner,
    initial: &str,
    done: impl FnOnce(String) + 'static,
) -> Result<(), OpenError> {
    close_input(id, owner);
    let input = new_input("color")?;
    // 初期値を入れてから購読する（初期設定を「選んだ」と取り違えない）。
    input.set_value(initial);
    input
        .set_attribute(
            "style",
            "position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;border:0;padding:0;pointer-events:none",
        )
        .and_then(|()| input.set_attribute("aria-hidden", "true"))
        .and_then(|()| input.set_attribute("tabindex", "-1"))
        .map_err(|_| OpenError::Failed)?;
    let done: Done = Box::new(move |input: &HtmlInputElement, _: &str| done(input.value()));
    attach(id, owner, input.clone(), COLOR_EVENTS, done)?;
    let show = Reflect::get(&input, &"showPicker".into()).unwrap_or(JsValue::UNDEFINED);
    if !show.is_function() {
        input.click();
    } else if show.unchecked_into::<Function>().call0(&input).is_err() {
        close_input(id, owner);
        return Err(OpenError::Failed);
    }
    Ok(())
}

/// `file` を `max_bytes` まで読む。`File::size()` で確かめてから `arrayBuffer()` を待ち、読んだ長さをもう一度確かめる。
///
/// ファイル名・中身・例外の `message` はログへ出さない。
pub async fn read_file(file: &File, max_bytes: usize) -> Result<Vec<u8>, ReadError> {
    if file.size() > max_bytes as f64 {
        return Err(ReadError::TooLarge);
    }
    let buffer: js_sys::ArrayBuffer = JsFuture::from(file.array_buffer())
        .await
        .map_err(|_| ReadError::Failed)?
        .dyn_into()
        .map_err(|_| ReadError::Failed)?;
    if buffer.byte_length() as usize > max_bytes {
        return Err(ReadError::TooLarge);
    }
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

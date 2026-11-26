//! drag-drop の Web 実装（親 #1013、Issue #1017。#1521 で `fandhe-web-dom` の `drag_drop.rs` から機能 crate へ移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。読み取り（フォルダの判別・上限・`arrayBuffer()`）を
//! 2 つの入口が共用する。
//! - 公開入口: [`platform_drag_drop`](crate::platform_drag_drop) の wasm32 分岐が呼ぶ `poll`。`window` の capture 段で購読し、
//!   出来事を [`drop_session`](crate::drop_session) へ積む。`#[fandhe::main]`（egui の canvas）のアプリが読む
//! - 画面側: `driver` の wasm32 版 `drag_drop_effect`（DOM 出力の `mount_with_effect`）。`document` のリスナーで受け取り、
//!   本ファイルの読み取りを使う
//!
//! 契約（購読・ホバー・読み取り・守らない範囲）は crate doc の「Web（wasm32）」。名前・中身・例外の message はログへ出さない
//! （security.md A09）。

use crate::{DropError, MAX_FILE_BYTES};

/// 名前が取れないときの表示名（`driver::display_name` と同じ文言。フルパスは扱わない、security.md A09）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) const NO_NAME: &str = "（名前なし）";

/// 公開入口の受け付けの有効期間（最後の [`platform_drag_drop`](crate::platform_drag_drop) から。iOS・Android と同じ 500 ms）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const ACTIVE_WINDOW_MS: f64 = 500.0;
/// `dragover` が来なくなってから、ドラッグの終わり（取り消し含む）とみなすまでの猶予（DOM 出力の画面と同じ値）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const DRAGOVER_STALE_MS: f64 = 700.0;

/// 1 件の事前判定（フォルダ・読む前のサイズ上限）。巨大ファイルの `ArrayBuffer` 確保を避ける（TOCTOU 対策ではない）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn precheck(is_directory: bool, size: f64) -> Result<(), DropError> {
    if is_directory {
        return Err(DropError::Folder);
    }
    if size > MAX_FILE_BYTES as f64 {
        return Err(DropError::TooLarge);
    }
    Ok(())
}

/// 読んだ後の再確認（`ArrayBuffer::byte_length` の実測値）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn check_len(len: usize) -> Result<usize, DropError> {
    if len > MAX_FILE_BYTES {
        Err(DropError::TooLarge)
    } else {
        Ok(len)
    }
}

/// 座標がビューポートの外か（`dragleave` の取り消しの判定。DOM の作り直しで飛ぶ疑似の leave は内側の座標で来る）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn outside(x: f64, y: f64, width: f64, height: f64) -> bool {
    x < 0.0 || y < 0.0 || x >= width || y >= height
}

/// 最後の呼び出しから受け付けの有効期間内か。一度も呼ばれていなければ外。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn is_active(last_call_ms: Option<f64>, now_ms: f64) -> bool {
    last_call_ms.is_some_and(|last| now_ms - last < ACTIVE_WINDOW_MS)
}

/// 受け付けを延ばした後、有効期間の半分後の再描画を予約する（iOS・Android の `mark_active` と同じ）。必要時だけ描く
/// `#[fandhe::main]` のループでも、画面が出ている間は `poll` が呼ばれ続け、ドラッグ中のファイルの既定動作（ページの移動）を止め続ける。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn schedule_keep_alive() {
    fandhe_runtime::request_repaint_after(std::time::Duration::from_millis(
        (ACTIVE_WINDOW_MS / 2.0) as u64,
    ));
}

/// 公開入口のホバーの追跡。`Hover(true)` は入ったときに 1 回、`Hover(false)` はホバー中から出たときに 1 回だけ積む。
/// 終わりの知らせ（`dragleave`・`Escape`）を取り逃しても戻る: 押していない `pointermove`（ドラッグ中は届かない）と、
/// `dragover` が [`DRAGOVER_STALE_MS`] 途切れたことで終わりとみなす。終わったと誤ってみなしても、次の `dragover` で入り直す。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Default)]
struct HoverTrack {
    hovering: bool,
    last_over_ms: f64,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl HoverTrack {
    /// ファイルを含む `dragenter` / `dragover`。新しく入ったときだけ `true`。
    fn over(&mut self, now_ms: f64) -> bool {
        self.last_over_ms = now_ms;
        !std::mem::replace(&mut self.hovering, true)
    }

    /// 終わり（範囲外への `dragleave`・`Escape`・押していない `pointermove`・`drop`）。ホバー中だったときだけ `true`。
    fn end(&mut self) -> bool {
        std::mem::take(&mut self.hovering)
    }

    /// 監視。ホバー中に `dragover` が途切れていたら終える（終えたときだけ `true`）。
    fn stale(&mut self, now_ms: f64) -> bool {
        self.hovering && now_ms - self.last_over_ms > DRAGOVER_STALE_MS && self.end()
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    collect_candidates, has_file_item, is_outside_viewport, poll, read_candidate,
};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::{Cell, OnceCell, RefCell};

    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{DataTransfer, DragEvent, Event, File, KeyboardEvent, MouseEvent};

    use super::{
        HoverTrack, NO_NAME, check_len, is_active, outside, precheck, schedule_keep_alive,
    };
    use crate::drop_session::{self, DropEvent, DroppedItem};
    use crate::{DropError, DropSetupError, MAX_DROP_FILES};

    /// 公開入口が `window` の capture 段で購読する出来事。`pointermove` は押していない動き（ドラッグの終わり）を見る。
    const EVENTS: [&str; 6] = [
        "dragenter",
        "dragover",
        "dragleave",
        "drop",
        "keydown",
        "pointermove",
    ];
    /// 監視の間隔（ホバー中だけ `setTimeout` を張り直す）。
    const WATCHDOG_MS: i32 = 300;

    /// 公開入口の状態（ページに 1 つ）。
    #[derive(Default)]
    struct Subscription {
        track: HoverTrack,
        /// 最後の `platform_drag_drop()` の時刻（`performance.now()`）。
        last_call_ms: Option<f64>,
        /// 監視の `setTimeout` が張られているか（張り直しを 1 本に保つ）。
        watchdog_armed: bool,
    }

    thread_local! {
        static STATE: RefCell<Subscription> = RefCell::new(Subscription::default());
        /// 購読の登録が済んだか。失敗したら `false` のままで、次の呼び出しで登録し直す。
        static SUBSCRIBED: Cell<bool> = const { Cell::new(false) };
        /// 監視の `setTimeout` に渡す関数（1 度だけ作ってページの寿命まで持つ）。
        static WATCHDOG: OnceCell<js_sys::Function> = const { OnceCell::new() };
    }

    /// ドロップされた 1 件の候補。`DataTransfer` の中身はイベントが終わると消えるため、`drop` の同期区間で確定させる。
    pub(crate) struct Candidate {
        is_directory: bool,
        /// `webkitGetAsEntry()` の名前。フォルダは `getAsFile()` が `None` を返すことが多く、失敗行の名前を埋める。
        entry_name: Option<String>,
        file: Option<File>,
    }

    /// 失敗行に出す名前。`File.name` を優先し、空かファイルが無ければ `entry_name`、どちらも無ければ [`NO_NAME`]。
    fn display_name(file: Option<&File>, entry_name: Option<&str>) -> String {
        if let Some(name) = file.map(|f| f.name()).filter(|name| !name.is_empty()) {
            return name;
        }
        if let Some(name) = entry_name.filter(|name| !name.is_empty()) {
            return name.to_string();
        }
        NO_NAME.to_string()
    }

    /// `dragleave` の座標がビューポートの外か。`window` や寸法が取れなければ外ではない側へ倒す
    /// （疑似の leave で取り消すより、実際の領域外への移動を 1 回見逃す方が実害が小さい）。
    pub(crate) fn is_outside_viewport(x: i32, y: i32) -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let Some(width) = window.inner_width().ok().and_then(|v| v.as_f64()) else {
            return false;
        };
        let Some(height) = window.inner_height().ok().and_then(|v| v.as_f64()) else {
            return false;
        };
        outside(x as f64, y as f64, width, height)
    }

    /// ドラッグ対象にファイルが含まれるか。`items()` の `kind()` ではなく `types` の `"Files"` を見る
    /// （Safari は `drop` まで `DataTransferItem` の中身を伏せる。`types` は `dragenter` の時点で確定している）。
    pub(crate) fn has_file_item(dt: &DataTransfer) -> bool {
        dt.types()
            .iter()
            .any(|t| t.as_string().as_deref() == Some("Files"))
    }

    /// `drop` の同期区間で、ファイル種別の項目の先頭 [`MAX_DROP_FILES`] 件を候補にする。戻り値の 2 つ目はファイル種別の
    /// 項目の総数（超過分は数えるだけで保持しない。テキスト等の項目は数えない）。
    pub(crate) fn collect_candidates(dt: &DataTransfer) -> (Vec<Candidate>, usize) {
        let list = dt.items();
        let mut total = 0usize;
        let mut candidates = Vec::with_capacity(MAX_DROP_FILES);
        for item in (0..list.length())
            .filter_map(|i| list.get(i))
            .filter(|item| item.kind() == "file")
        {
            total += 1;
            if candidates.len() >= MAX_DROP_FILES {
                continue;
            }
            let entry = item.webkit_get_as_entry().ok().flatten();
            let is_directory = entry.as_ref().is_some_and(|e| e.is_directory());
            let entry_name = entry.map(|e| e.name()).filter(|name| !name.is_empty());
            let file = item.get_as_file().ok().flatten();
            candidates.push(Candidate {
                is_directory,
                entry_name,
                file,
            });
        }
        (candidates, total)
    }

    /// 1 件を読み切る。フォルダの判定は `file` の有無より先に見る（フォルダは `getAsFile` が `None` を返すことが多い）。
    pub(crate) async fn read_candidate(candidate: Candidate) -> DroppedItem {
        let name = display_name(candidate.file.as_ref(), candidate.entry_name.as_deref());
        let result = read(candidate).await.map_err(|e| e.to_string());
        DroppedItem { name, result }
    }

    async fn read(candidate: Candidate) -> Result<usize, DropError> {
        if candidate.is_directory {
            return Err(DropError::Folder);
        }
        let file = candidate.file.ok_or(DropError::Unreadable)?;
        precheck(false, file.size())?;
        let raw = JsFuture::from(file.array_buffer())
            .await
            .map_err(|_| DropError::Unreadable)?;
        let buffer = raw
            .dyn_into::<js_sys::ArrayBuffer>()
            .map_err(|_| DropError::Unreadable)?;
        check_len(buffer.byte_length() as usize)
    }

    fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    /// `platform_drag_drop()` の wasm32 分岐。受け付けを延ばし、初回（と登録に失敗した後）に購読して、積んだ出来事を返す。
    pub(crate) fn poll() -> Result<Vec<DropEvent>, DropSetupError> {
        let now = now_ms();
        STATE.with(|s| s.borrow_mut().last_call_ms = Some(now));
        schedule_keep_alive();
        if !SUBSCRIBED.get() {
            subscribe()?;
            SUBSCRIBED.set(true);
        }
        Ok(drop_session::take_events())
    }

    fn subscribe() -> Result<(), DropSetupError> {
        let window = web_sys::window().ok_or(DropSetupError)?;
        let listener = Closure::<dyn Fn(Event)>::new(handle);
        let f: &js_sys::Function = listener.as_ref().unchecked_ref();
        for (i, name) in EVENTS.iter().enumerate() {
            if window
                .add_event_listener_with_callback_and_bool(name, f, true)
                .is_err()
            {
                for name in &EVENTS[..i] {
                    let _ = window.remove_event_listener_with_callback_and_bool(name, f, true);
                }
                return Err(DropSetupError);
            }
        }
        // ページの寿命と同じだけ購読する（外さない）。
        listener.forget();
        Ok(())
    }

    fn push_hover(entered: bool) {
        drop_session::hover(entered);
        fandhe_runtime::request_repaint();
    }

    /// 購読した出来事 1 件。受け付けの外では何もしない（既定動作も止めない）。伝播はどの場合も止めない。
    fn handle(ev: Event) {
        let now = now_ms();
        let kind = ev.type_();
        let mut s = STATE.with(|s| std::mem::take(&mut *s.borrow_mut()));
        let ended = if !is_active(s.last_call_ms, now) {
            false
        } else {
            match kind.as_str() {
                "dragenter" | "dragover" => {
                    let ev: DragEvent = ev.unchecked_into();
                    if let Some(dt) = ev.data_transfer().filter(has_file_item) {
                        ev.prevent_default();
                        dt.set_drop_effect("copy");
                        if s.track.over(now) {
                            drop_session::hover(true);
                            fandhe_runtime::request_repaint();
                            if !s.watchdog_armed {
                                s.watchdog_armed = arm_watchdog();
                            }
                        }
                    }
                    false
                }
                "dragleave" => {
                    let ev: MouseEvent = ev.unchecked_into();
                    ev.related_target().is_none()
                        && is_outside_viewport(ev.client_x(), ev.client_y())
                        && s.track.end()
                }
                "keydown" => {
                    let ev: KeyboardEvent = ev.unchecked_into();
                    ev.key() == "Escape" && s.track.end()
                }
                // ドラッグ中はマウスの出来事が届かない。押していない動きが届いたらドラッグは終わっている。
                "pointermove" => ev.unchecked_into::<MouseEvent>().buttons() == 0 && s.track.end(),
                "drop" => {
                    let ended = s.track.end();
                    let ev: DragEvent = ev.unchecked_into();
                    if let Some(dt) = ev.data_transfer().filter(has_file_item) {
                        ev.prevent_default();
                        if ended {
                            drop_session::hover(false);
                        }
                        begin(&dt);
                        fandhe_runtime::request_repaint();
                        STATE.with(|cell| *cell.borrow_mut() = s);
                        return;
                    }
                    // テキスト等は受け取りの対象外（ホバーだけ終える）。
                    ended
                }
                _ => false,
            }
        };
        STATE.with(|cell| *cell.borrow_mut() = s);
        if ended {
            push_hover(false);
        }
    }

    /// `drop` の同期区間で候補を確定してセッションを始め、読み取りを `spawn_local` へ渡す。0 件は空の `Finished`。
    fn begin(dt: &DataTransfer) {
        let (candidates, total) = collect_candidates(dt);
        let (session, _) = drop_session::begin(total);
        if candidates.is_empty() {
            return;
        }
        wasm_bindgen_futures::spawn_local(async move {
            for (index, candidate) in candidates.into_iter().enumerate() {
                // 後のドロップに差し替えられたら残りを読まない。
                if !drop_session::wants(session, index) {
                    break;
                }
                let item = read_candidate(candidate).await;
                drop_session::item(session, index, item);
            }
            fandhe_runtime::request_repaint();
        });
    }

    /// 監視の `setTimeout` を 1 回張る。張れたら `true`。
    fn arm_watchdog() -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        WATCHDOG.with(|w| {
            let f = w.get_or_init(|| {
                Closure::<dyn Fn()>::new(watchdog_tick)
                    .into_js_value()
                    .unchecked_into()
            });
            window
                .set_timeout_with_callback_and_timeout_and_arguments_0(f, WATCHDOG_MS)
                .is_ok()
        })
    }

    /// 監視の 1 回。`dragover` が途切れていたら `Hover(false)` を積み、ホバー中なら張り直す。
    fn watchdog_tick() {
        let ended = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let ended = s.track.stale(now_ms());
            s.watchdog_armed = s.track.hovering && arm_watchdog();
            ended
        });
        if ended {
            push_hover(false);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn precheck_rejects_directory() {
        assert_eq!(precheck(true, 0.0), Err(DropError::Folder));
    }

    #[test]
    fn precheck_accepts_file_exactly_at_limit() {
        assert_eq!(precheck(false, MAX_FILE_BYTES as f64), Ok(()));
    }

    #[test]
    fn precheck_rejects_file_over_limit() {
        assert_eq!(
            precheck(false, MAX_FILE_BYTES as f64 + 1.0),
            Err(DropError::TooLarge)
        );
    }

    #[test]
    fn check_len_accepts_exactly_at_limit() {
        assert_eq!(check_len(MAX_FILE_BYTES), Ok(MAX_FILE_BYTES));
    }

    #[test]
    fn check_len_rejects_over_limit() {
        assert_eq!(check_len(MAX_FILE_BYTES + 1), Err(DropError::TooLarge));
    }

    #[test]
    fn outside_is_only_past_the_edges() {
        assert!(!outside(0.0, 0.0, 100.0, 50.0));
        assert!(!outside(99.0, 49.0, 100.0, 50.0));
        assert!(outside(100.0, 10.0, 100.0, 50.0));
        assert!(outside(10.0, 50.0, 100.0, 50.0));
        assert!(outside(-1.0, 10.0, 100.0, 50.0));
        assert!(outside(10.0, -1.0, 100.0, 50.0));
    }

    #[test]
    fn active_only_within_window_after_a_call() {
        assert!(!is_active(None, 0.0));
        assert!(is_active(Some(1000.0), 1499.0));
        assert!(!is_active(Some(1000.0), 1500.0));
    }

    #[test]
    fn hover_enters_once_and_ends_once() {
        let mut t = HoverTrack::default();
        assert!(t.over(0.0));
        // ホバー中の dragover は繰り返さない。
        assert!(!t.over(50.0));
        assert!(t.end());
        assert!(!t.end());
        // 終わった後の dragover は入り直す。
        assert!(t.over(100.0));
    }

    #[test]
    fn hover_ends_when_dragover_stops() {
        let mut t = HoverTrack::default();
        assert!(!t.stale(10_000.0), "ホバー前は何もしない");
        t.over(0.0);
        assert!(!t.stale(DRAGOVER_STALE_MS), "猶予の内は続く");
        t.over(600.0);
        assert!(!t.stale(1200.0), "dragover が来れば延びる");
        assert!(t.stale(600.0 + DRAGOVER_STALE_MS + 1.0));
        assert!(!t.stale(5000.0), "終えるのは 1 回だけ");
        // 取り逃した終わりの後に来た dragover（同じドラッグの続き・次のドラッグ）は入り直す。
        assert!(t.over(5000.0));
    }

    /// `wake_after` で予約された遅延を記録する waker。
    struct RecordingWaker(std::sync::Arc<std::sync::Mutex<Vec<std::time::Duration>>>);
    impl fandhe_runtime::RepaintWaker for RecordingWaker {
        fn wake(&self) {}
        fn wake_after(&self, delay: std::time::Duration) {
            self.0.lock().unwrap().push(delay);
        }
    }

    /// `poll` が受け付けを延ばすたびに、有効期間が切れる前（半分の 250 ms 後）の再描画を予約する。
    /// 予約が無いと、必要時だけ描くループでホバーの表示が止まった後に `poll` が呼ばれず、受け付けが切れる。
    #[test]
    fn keep_alive_schedules_repaint_within_active_window() {
        let delays = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        fandhe_runtime::set_repaint_waker(std::sync::Arc::new(RecordingWaker(delays.clone())));
        schedule_keep_alive();
        let delays = delays.lock().unwrap();
        assert_eq!(*delays, [std::time::Duration::from_millis(250)]);
        assert!(delays[0].as_millis() < ACTIVE_WINDOW_MS as u128);
    }
}

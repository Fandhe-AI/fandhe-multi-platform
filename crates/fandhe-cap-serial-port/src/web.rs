//! serial-port の Web 経路（Web Serial API の `navigator.serial.requestPort()` と、選んだ 1 ポートでの 1 行の往復。
//! 旧 #672、#1511 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ呼び出し（[`start`]）を使う。
//! - 公開入口: `driver::begin_serial_port` が [`begin_public`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `serial_port_show_effect`（DOM 出力の画面）が [`mark_dispatched`] と [`start`] を呼び、
//!   結果を画面へ返す
//!
//! 契約（入口・開始の失敗・期限・結果の写像・後片付け・busy・discard）は `contract.rs` の「Web（wasm32）」節が正。
//! Web は [`SerialPorts`](crate::SerialPorts) と [`round_trip`](crate::round_trip) を通らない（ブロッキングの契約と合わない）。
//! 定数・[`LineAssembler`]・失敗種別は契約と共有する。
//!
//! # ブラウザ側の制約
//!
//! - `requestPort()` は transient activation を要するため、押下から続く同期区間で呼ぶ（前に `await` を挟まない）
//! - secure context・Chromium 系（89 以降）と Firefox 151 以降のみ。`navigator.serial` と `requestPort` の実在は境界で
//!   確かめる（security.md A03）。Permissions Policy の `serial` で禁止されると `SecurityError`（権限拒否）
//! - web-sys の unstable API を避け、`Reflect` / `Function` / `Promise` / `Uint8Array` だけで呼ぶ
//! - `requestPort()` は `AbortSignal` を受けず、選択ダイアログはページから閉じられない。選択の確定後の往復だけを取り消せる
//!
//! # 送信前の読み捨て
//!
//! open 後、送信の前に reader を取り、[`DRAIN_QUIET_MS`] の間何も届かなくなるまで届いたデータを捨てる（[`DRAIN_MAX_MS`] を
//! 超えて届き続けたら `Timeout`）。静止時に保留中の `read()` は受信へ引き継ぐ。Web Serial に OS バッファの破棄 API は無いため、
//! 静止窓の後に機器が自発的に送る行は応答と区別できない（守らない範囲）。
//!
//! # 後片付け
//!
//! 全経路で `clearTimeout` → writer の `releaseLock` → reader の `cancel` と `releaseLock` → `port.close()` を済ませてから
//! 結果を返す。取り消し（公開側の discard・画面のマウント破棄）では保留中の読み書きを解いて（reader の `cancel`・writer の
//! `abort`）同じ後片付けを通す。解放できなかった資源は 1 つのセッションとして残し、次の往復の前に 1 回再試行する。
//!
//! # 推測（#667 の実ブラウザ確認で確かめる）
//!
//! 他アプリ使用中の `open()` が `NetworkError` になるか、open 時にブラウザが OS の受信バッファを捨てるか、
//! bfcache・離脱時にブラウザがポートを閉じるか。
//!
//! `getInfo()`・`getPorts()`・connect / disconnect イベント・例外の `message`・受信バイトは読まない／`console` へ出さない
//! （security.md A09）。

use crate::contract::{LineAssembler, ROUND_TRIP_TIMEOUT, ReceivedLine, SerialPortFailure};

/// 期限（ミリ秒）。
const TIMEOUT_MS: f64 = ROUND_TRIP_TIMEOUT.as_millis() as f64;

/// 後片付け（reader の cancel・port の close）を待つ上限（ミリ秒）。保留中の write などで完了しない場合に、
/// 失敗として記録して先へ進むための値。
pub(crate) const CLEANUP_WAIT_MS: u32 = 2000;

/// 送信前の読み捨てで、データが途切れたとみなす静止時間（ミリ秒）。
pub(crate) const DRAIN_QUIET_MS: u32 = 200;

/// 送信前の読み捨てに使う上限（ミリ秒）。送り続ける機器は応答できないとして `Timeout`。
pub(crate) const DRAIN_MAX_MS: f64 = 1000.0;

/// `port.open()` に渡す固定設定の値。数値は `Num`、文字列は `Str`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum OptionValue {
    Num(f64),
    Str(&'static str),
}

/// `port.open()` に渡す固定設定（キー, 値）。9600 bps・8N1・フロー制御なし。
pub(crate) fn open_options() -> [(&'static str, OptionValue); 5] {
    [
        (
            "baudRate",
            OptionValue::Num(f64::from(crate::contract::BAUD_RATE)),
        ),
        ("dataBits", OptionValue::Num(8.0)),
        ("stopBits", OptionValue::Num(1.0)),
        ("parity", OptionValue::Str("none")),
        ("flowControl", OptionValue::Str("none")),
    ]
}

/// `requestPort()` の例外名を失敗種別へ。`NotFoundError`（ダイアログを閉じた）だけがキャンセル。
pub(crate) fn failure_from_request_error(name: Option<&str>) -> SerialPortFailure {
    match name {
        Some("NotFoundError") => SerialPortFailure::Cancelled,
        Some("SecurityError") => SerialPortFailure::PermissionDenied,
        _ => SerialPortFailure::Internal,
    }
}

/// `open()` の例外名を失敗種別へ。
///
/// `NetworkError`（開けない）を `Busy` に寄せるのは文書からの推測で、他アプリ使用中の実挙動は #667 で確かめる。
pub(crate) fn failure_from_open_error(name: Option<&str>) -> SerialPortFailure {
    match name {
        Some("InvalidStateError") | Some("NetworkError") => SerialPortFailure::Busy,
        Some("SecurityError") => SerialPortFailure::PermissionDenied,
        Some("NotFoundError") => SerialPortFailure::Gone,
        _ => SerialPortFailure::Internal,
    }
}

/// 読み書き途中の例外名を失敗種別へ。`NetworkError` は抜去。
pub(crate) fn failure_from_io_error(name: Option<&str>) -> SerialPortFailure {
    match name {
        Some("NetworkError") => SerialPortFailure::Gone,
        _ => SerialPortFailure::Internal,
    }
}

/// 期限までの残り（ミリ秒）。尽きていれば `None`。時計が逆行したら 0 経過として扱う。
pub(crate) fn remaining_ms(started_ms: f64, now_ms: f64) -> Option<f64> {
    let elapsed = (now_ms - started_ms).max(0.0);
    let left = TIMEOUT_MS - elapsed;
    (left > 0.0).then_some(left)
}

/// 期限を過ぎているか（ちょうど期限は過ぎた扱い）。
pub(crate) fn is_late(started_ms: f64, now_ms: f64) -> bool {
    remaining_ms(started_ms, now_ms).is_none()
}

/// 往復の結果と後片付けの成否を合わせる。往復が成功でも後片付けに失敗していれば `Internal` にし、成功と見せない。
/// 往復が既に失敗していればその失敗を優先する（後片付けの失敗で原因を隠さない）。
pub(crate) fn merge_cleanup<T>(
    result: Result<T, SerialPortFailure>,
    cleanup_ok: bool,
) -> Result<T, SerialPortFailure> {
    match result {
        Ok(_) if !cleanup_ok => Err(SerialPortFailure::Internal),
        other => other,
    }
}

/// 受信チャンクを組み立て器へ渡す。行が完成したら `Some`（期限後なら `Timeout`）、未完成は `None`。
pub(crate) fn on_chunk(
    assembler: &mut LineAssembler,
    bytes: &[u8],
    started_ms: f64,
    now_ms: f64,
) -> Option<Result<ReceivedLine, SerialPortFailure>> {
    match assembler.push(bytes) {
        Err(f) => Some(Err(f)),
        Ok(None) => None,
        Ok(Some(line)) => Some(if is_late(started_ms, now_ms) {
            Err(SerialPortFailure::Timeout)
        } else {
            Ok(line)
        }),
    }
}

/// 行の完成前にストリームが終わった（`done: true`）ときの失敗。成功にはしない（契約の写像表どおり `Internal`）。
pub(crate) fn on_stream_done() -> SerialPortFailure {
    SerialPortFailure::Internal
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    abort, begin_public, mark_dispatched, register_release, start, track_mount,
};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::{Rc, Weak};

    use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    use super::{
        CLEANUP_WAIT_MS, DRAIN_MAX_MS, DRAIN_QUIET_MS, OptionValue, failure_from_io_error,
        failure_from_open_error, failure_from_request_error, is_late, merge_cleanup, on_chunk,
        on_stream_done, open_options, remaining_ms,
    };
    use crate::contract::{LineAssembler, ReceivedLine, SEND_LINE, SerialPortFailure};
    use crate::driver::bridge;

    /// マウント破棄時の解放の登録 key（`fandhe_platform_web::on_mount_release`）。
    const RELEASE_KEY: &str = "serial-port";

    /// 往復中のセッションが持つ資源。後片付け（`cleanup`）が全て解放する。
    #[derive(Default)]
    struct Session {
        timed_out: bool,
        /// 取り消された（公開側の discard・画面のマウント破棄）。結果は誰にも返らない。
        released: bool,
        reader: Option<JsValue>,
        writer: Option<JsValue>,
        timer: Option<(i32, Closure<dyn FnMut()>)>,
        port: Option<JsValue>,
        /// `port.close()` が未完了（失敗）。再試行の対象。
        needs_close: bool,
        /// 後片付けが失敗して資源が残っている。再試行の対象。
        leftover: bool,
        /// 後片付けの実行中。同じセッションの後片付けを並行させない。
        cleaning: bool,
        /// 実行中の後片付けが終わると解決する Promise。並行して呼ばれた後片付けはこれを待つ。
        cleaning_done: Option<Promise>,
        resolve_cleaning: Option<Function>,
        /// 発行済みで未完了の `port.close()`。`close()` は閉じ済みだけでなく closing 中でも
        /// `InvalidStateError` になるため、再試行では新たに呼ばずこの完了を待つ。
        close_pending: Option<Promise>,
        /// 期限・取り消しで解決する Promise。保留中の読み書きの完了待ちと競合させる。
        signal: Option<Promise>,
        resolve_signal: Option<Function>,
        /// `signal` が解決する値（読み書きの結果と区別する目印）。
        token: JsValue,
    }

    impl Session {
        fn new() -> Self {
            let slot: Rc<RefCell<Option<Function>>> = Rc::new(RefCell::new(None));
            let slot2 = slot.clone();
            let signal = Promise::new(&mut |resolve, _| {
                *slot2.borrow_mut() = Some(resolve);
            });
            let resolve_signal = slot.borrow_mut().take();
            Session {
                signal: Some(signal),
                resolve_signal,
                token: Object::new().into(),
                ..Default::default()
            }
        }
    }

    type SessionRef = Rc<RefCell<Session>>;

    thread_local! {
        /// DOM 出力の画面のマウントごとの発送済み世代。`mark_running` はマイクロタスクへ退避されるため、その前の再描画
        /// （連打）でも同じ要求を観測する。同じ世代を二重に発送しない（2 回目の busy が本物の結果を上書きする）。
        static DISPATCHED: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
        /// 画面のマウントごとの直近の要求 id。マウント破棄で往復を取り消すために引く。
        static MOUNT_REQUEST: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
        /// 往復中のセッションとその要求 id（slot が 1 往復に限るため 1 件）。取り消しが保留中の読み書きを解くために引く。
        static ACTIVE: RefCell<Option<(u64, SessionRef)>> = const { RefCell::new(None) };
        /// 後片付けに失敗して資源が残ったセッション。次の往復の前に 1 回再試行する（旧セッションを残したまま新しく開かない）。
        static LEFTOVER: RefCell<Option<SessionRef>> = const { RefCell::new(None) };
    }

    /// マウント破棄時に発送済みの記録を消し、そのマウントの往復を取り消す。選択ダイアログは閉じられないため、
    /// 確定前の要求は確定後にポートを開かずに終わる（`start` の `wanted`）。
    /// 往復の終了後に後片付けの失敗で残った資源もここで解放し直す（移す前の `release_mount` と同じ回収の入口。
    /// 往復は同時に 1 つなので残りは高々 1 つで、持ち主の要求は問わない）。
    fn release_mount(mount_id: u64) {
        DISPATCHED.with(|d| d.borrow_mut().remove(&mount_id));
        if let Some(id) = MOUNT_REQUEST.with(|m| m.borrow_mut().remove(&mount_id)) {
            abort(id);
        }
        if let Some(old) = LEFTOVER.with(|l| l.borrow().clone()) {
            retry_leftover(old);
        }
    }

    /// マウント破棄時の解放を登録する（同じ key の再登録は無視される）。`driver` の effect が毎回呼ぶ。
    pub(crate) fn register_release() {
        fandhe_platform_web::on_mount_release(RELEASE_KEY, release_mount);
    }

    /// 画面の `(mount_id, generation)` を発送済みにする。既に同じ世代を発送していれば `false`（何もしない）。
    /// 発送する要求 id は [`start`] の前に `track_mount` で結びつける。
    pub(crate) fn mark_dispatched(mount_id: u64, generation: u64) -> bool {
        DISPATCHED.with(|d| d.borrow_mut().insert(mount_id, generation)) != Some(generation)
    }

    /// 往復を取り消す。`request_id` の往復が進行中なら保留中の読み書きを解き、後片付けへ進ませる（結果は返らない）。
    /// 選択の確定前・往復の終了後は何もしない（確定前は `start` の `wanted` が開かずに終わらせる）。
    pub(crate) fn abort(request_id: u64) {
        let sess = ACTIVE.with(|a| {
            a.borrow()
                .as_ref()
                .filter(|(id, _)| *id == request_id)
                .map(|(_, s)| s.clone())
        });
        if let Some(sess) = sess {
            let mut s = sess.borrow_mut();
            s.released = true;
            abort_io(&s);
        }
    }

    /// 保留中の読み書きの待ちを解く合図を出す。
    fn fire_signal(s: &Session) {
        if let Some(f) = &s.resolve_signal {
            let _ = f.call1(&JsValue::UNDEFINED, &s.token);
        }
    }

    enum Wait {
        /// 期限・取り消しの合図が先に来た。読み書きの完了は待たない。
        Aborted,
        Failed(JsValue),
    }

    /// 読み書きの Promise を期限・取り消しの合図と競合させて待つ。`abort` / `cancel` は進行中の sink の完了を待つため、
    /// 未解決のまま止まる write でも合図で抜けられるようにする。
    async fn wait_io(
        sess: &SessionRef,
        pending: Result<JsValue, JsValue>,
    ) -> Result<JsValue, Wait> {
        let v = pending.map_err(Wait::Failed)?;
        let (signal, token) = {
            let s = sess.borrow();
            (s.signal.clone(), s.token.clone())
        };
        let Some(signal) = signal else {
            return JsFuture::from(Promise::resolve(&v))
                .await
                .map_err(Wait::Failed);
        };
        let race = Promise::race(&Array::of2(&Promise::resolve(&v), &signal));
        match JsFuture::from(race).await {
            Ok(r) if Object::is(&r, &token) => Err(Wait::Aborted),
            Ok(r) => Ok(r),
            Err(e) => Err(Wait::Failed(e)),
        }
    }

    /// 一定時間後に `marker` で解決する Promise。
    fn marker_timer(ms: u32, marker: &JsValue) -> Promise {
        let m2 = marker.clone();
        Promise::new(&mut |resolve, _| {
            let m = m2.clone();
            let cb = Closure::once_into_js(move || {
                let _ = resolve.call1(&JsValue::UNDEFINED, &m);
            });
            if let Some(w) = web_sys::window() {
                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(
                    cb.unchecked_ref(),
                    ms as i32,
                );
            }
        })
    }

    /// 後片付けの待ちに上限を付ける。上限内に終わらなければ `Err`（失敗として記録し再試行に回す）。
    async fn bounded(pending: Result<JsValue, JsValue>) -> Result<JsValue, JsValue> {
        let v = pending?;
        let marker = JsValue::from_str("__cleanup_deadline__");
        let race = Promise::race(&Array::of2(
            &Promise::resolve(&v),
            &marker_timer(CLEANUP_WAIT_MS, &marker),
        ));
        match JsFuture::from(race).await {
            Ok(r) if Object::is(&r, &marker) => Err(JsValue::from_str("cleanup deadline exceeded")),
            other => other,
        }
    }

    fn get(target: &JsValue, name: &str) -> Option<JsValue> {
        Reflect::get(target, &JsValue::from_str(name))
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
    }

    fn error_name(err: &JsValue) -> Option<String> {
        get(err, "name").and_then(|v| v.as_string())
    }

    /// `target.name(...args)` を呼ぶ。関数でなければ名前なしの `Err`。
    fn call(target: &JsValue, name: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f = get(target, name)
            .and_then(|f| f.dyn_into::<Function>().ok())
            .ok_or_else(|| JsValue::from_str("not a function"))?;
        Reflect::apply(&f, target, &args.iter().collect::<Array>())
    }

    async fn call_await(
        target: &JsValue,
        name: &str,
        args: &[JsValue],
    ) -> Result<JsValue, JsValue> {
        let v = call(target, name, args)?;
        JsFuture::from(Promise::resolve(&v)).await
    }

    /// 単調時計（ミリ秒）。取得できなければ 0（呼び出し側は差分でしか使わない）。`Instant::now()` は wasm32 で panic する。
    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
            .unwrap_or(0.0)
    }

    /// 保留中の読み書きを解く。reader は `cancel`（保留中の `read()` は `done: true`）、writer は `abort`。
    /// 結果は見ない。ロックの解放は `cleanup` が行う。
    fn abort_io(s: &Session) {
        fire_signal(s);
        if let Some(r) = &s.reader {
            let _ = call(r, "cancel", &[]);
        }
        if let Some(w) = &s.writer {
            let _ = call(w, "abort", &[]);
        }
    }

    /// 後片付けに失敗して残った資源を解放し直す。実行中の後片付けがあれば `cleanup` がその完了を待つ。
    /// 失敗したら 1 回だけ重ねて再試行する。解放できたら `LEFTOVER` の記録を消す（ポートを握り続けない）。
    fn retry_leftover(sess: SessionRef) {
        wasm_bindgen_futures::spawn_local(async move {
            if cleanup(&sess).await || cleanup(&sess).await {
                LEFTOVER.with(|l| {
                    let mut l = l.borrow_mut();
                    if l.as_ref().is_some_and(|s| Rc::ptr_eq(s, &sess)) {
                        *l = None;
                    }
                });
            }
        });
    }

    /// 残ったセッションを解放し直す。済むまで待つ。成功（または残りが無い）なら記録を消して `true`。
    /// 失敗すれば記録を残し `false`（呼び出し側は新しい往復を始めない）。
    async fn settle_leftover() -> bool {
        let Some(old) = LEFTOVER.with(|l| l.borrow().clone()) else {
            return true;
        };
        let needs = {
            let o = old.borrow();
            o.leftover || o.cleaning
        };
        if needs && !cleanup(&old).await {
            return false;
        }
        LEFTOVER.with(|l| {
            let mut l = l.borrow_mut();
            if l.as_ref().is_some_and(|s| Rc::ptr_eq(s, &old)) {
                *l = None;
            }
        });
        true
    }

    /// 送信前に、すでに届いている（届き続ける）受信データを読み捨てる。[`DRAIN_QUIET_MS`] の間何も届かなければ静止と
    /// みなし、保留中の `read()` を返す（以後の受信に引き継ぐ。cancel しない）。
    async fn drain_before_send(
        sess: &SessionRef,
        reader: &JsValue,
    ) -> Result<JsValue, SerialPortFailure> {
        let began = now();
        let mut pending = call(reader, "read", &[]).map_err(|_| SerialPortFailure::Internal)?;
        loop {
            let (signal, token) = {
                let s = sess.borrow();
                (s.signal.clone(), s.token.clone())
            };
            let marker = JsValue::from_str("__drain_quiet__");
            let race = Array::of3(
                &Promise::resolve(&pending),
                &marker_timer(DRAIN_QUIET_MS, &marker),
                &signal.map(JsValue::from).unwrap_or(JsValue::NULL),
            );
            match JsFuture::from(Promise::race(&race)).await {
                Ok(r) if Object::is(&r, &marker) => return Ok(pending),
                Ok(r) if Object::is(&r, &token) => return Err(SerialPortFailure::Timeout),
                Ok(r) => {
                    if get(&r, "done").and_then(|d| d.as_bool()) == Some(true) {
                        return Err(if sess.borrow().timed_out {
                            SerialPortFailure::Timeout
                        } else {
                            on_stream_done()
                        });
                    }
                    // 送信前に届いたデータは応答ではない。捨てる。
                    let s = sess.borrow();
                    if s.released || s.timed_out || now() - began >= DRAIN_MAX_MS {
                        return Err(SerialPortFailure::Timeout);
                    }
                    drop(s);
                    pending = call(reader, "read", &[]).map_err(|_| SerialPortFailure::Internal)?;
                }
                Err(e) => return Err(io_failure(sess, &e)),
            }
        }
    }

    fn make_options() -> Result<Object, JsValue> {
        let o = Object::new();
        for (k, v) in open_options() {
            let v = match v {
                OptionValue::Num(n) => JsValue::from_f64(n),
                OptionValue::Str(s) => JsValue::from_str(s),
            };
            Reflect::set(&o, &JsValue::from_str(k), &v)?;
        }
        Ok(o)
    }

    /// `navigator.serial.requestPort({ filters: [] })` を同期で呼び、確定したら往復して `on_done` を 1 度だけ呼ぶ
    /// （`spawn_local` の中から、後片付けを済ませた後）。呼ぶ前の失敗は `Err` で返し、`on_done` は呼ばない: 非対応・
    /// secure context の外は `Unsupported`、要求の組み立て・Promise でない戻り値は `Internal`、同期例外は
    /// [`failure_from_request_error`]。
    ///
    /// `wanted` は選択の確定後に見る「まだ結果を受け取る相手がいるか」（公開側の discard・画面のマウント破棄で偽）。
    /// 偽ならポートを開かずに `Err(Internal)` で終える（その結果は誰にも返らない）。往復中の取り消しは [`abort`]。
    pub(crate) fn start(
        request_id: u64,
        wanted: impl Fn() -> bool + 'static,
        on_done: impl FnOnce(Result<ReceivedLine, SerialPortFailure>) + 'static,
    ) -> Result<(), SerialPortFailure> {
        let window = web_sys::window().ok_or(SerialPortFailure::Unsupported)?;
        let navigator: JsValue = window.navigator().into();
        let serial = get(&navigator, "serial");
        let request_port = serial
            .as_ref()
            .and_then(|s| get(s, "requestPort"))
            .and_then(|f| f.dyn_into::<Function>().ok());
        let (Some(serial), Some(request_port), true) =
            (serial, request_port, window.is_secure_context())
        else {
            return Err(SerialPortFailure::Unsupported);
        };
        let options = Object::new();
        Reflect::set(&options, &JsValue::from_str("filters"), &Array::new())
            .map_err(|_| SerialPortFailure::Internal)?;
        // 押下の同期チェーン内での呼び出し（transient activation の要件）。ここより前に await しない。
        let promise = request_port
            .call1(&serial, &options)
            .map_err(|e| failure_from_request_error(error_name(&e).as_deref()))?
            .dyn_into::<Promise>()
            .map_err(|_| SerialPortFailure::Internal)?;
        wasm_bindgen_futures::spawn_local(async move {
            let port = match JsFuture::from(promise).await {
                Ok(p) => p,
                Err(err) => {
                    // キャンセルの経路でも、残った資源の解放を試みてから結果を出す（解放できなくても要求の失敗をそのまま出す）。
                    let _ = settle_leftover().await;
                    on_done(Err(failure_from_request_error(error_name(&err).as_deref())));
                    return;
                }
            };
            // 期限の起点は選択の確定直後。前回の解放の再試行に使った時間も期限に含める。
            let started = now();
            let settled = settle_leftover().await;
            // 選択中に取り消された。ポートは開いていないので開かずに終える。
            if !wanted() {
                on_done(Err(SerialPortFailure::Internal));
                return;
            }
            // 旧セッションを解放できないまま新しい往復を始めない（旧セッションは記録に残り、次の往復の前に再試行する）。
            if !settled {
                on_done(Err(SerialPortFailure::Internal));
                return;
            }
            if remaining_ms(started, now()).is_none() {
                on_done(Err(SerialPortFailure::Timeout));
                return;
            }
            let sess: SessionRef = Rc::new(RefCell::new(Session::new()));
            sess.borrow_mut().port = Some(port.clone());
            ACTIVE.with(|a| *a.borrow_mut() = Some((request_id, sess.clone())));
            arm_timer(&sess, started);

            let result = drive(&sess, &port, started).await;
            let cleanup_ok = cleanup(&sess).await;
            ACTIVE.with(|a| {
                let mut a = a.borrow_mut();
                if a.as_ref().is_some_and(|(_, s)| Rc::ptr_eq(s, &sess)) {
                    *a = None;
                }
            });
            if !cleanup_ok {
                // 資源が残ったセッションは次の往復の前に再試行する。取り消された往復はここでも 1 回再試行する（移す前と同じ）。
                LEFTOVER.with(|l| *l.borrow_mut() = Some(sess.clone()));
                if sess.borrow().released {
                    retry_leftover(sess.clone());
                }
            }
            // 後片付けが済んでから結果を出す。後片付けの失敗は成功を失敗に変える。
            on_done(merge_cleanup(result, cleanup_ok));
        });
        Ok(())
    }

    /// 公開入口の呼び出し（`driver::begin_serial_port` から）。開始の失敗はそのまま返す（契約: 同期例外も `requestPort` の
    /// 表で写す）。結果は id で照合して slot へ置き（discard 済みなら置かずに slot を空ける。[`bridge::settle_public`]）、
    /// `#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす（捨てた要求の確定でも起こすので、busy だった
    /// begin が次フレームで通る）。
    pub(crate) fn begin_public(request_id: u64) -> Result<(), SerialPortFailure> {
        start(
            request_id,
            move || bridge::PUBLIC.owner().current() == request_id,
            move |result| {
                bridge::settle_public(request_id, result);
                fandhe_runtime::request_repaint();
            },
        )
    }

    /// 画面の要求 id をマウントに結びつける（マウント破棄で取り消すため）。
    pub(crate) fn track_mount(mount_id: u64, request_id: u64) {
        MOUNT_REQUEST.with(|m| m.borrow_mut().insert(mount_id, request_id));
    }

    /// 期限タイマーを予約する。発火したら `timed_out` を立てて保留中の読み書きを解く。
    fn arm_timer(sess: &SessionRef, started: f64) {
        let Some(ms) = remaining_ms(started, now()) else {
            let mut s = sess.borrow_mut();
            s.timed_out = true;
            fire_signal(&s);
            return;
        };
        let Some(window) = web_sys::window() else {
            return;
        };
        let weak: Weak<RefCell<Session>> = Rc::downgrade(sess);
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(s) = weak.upgrade() {
                let mut s = s.borrow_mut();
                s.timed_out = true;
                abort_io(&s);
            }
        });
        if let Ok(handle) = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            ms as i32,
        ) {
            sess.borrow_mut().timer = Some((handle, cb));
        }
    }

    fn io_failure(sess: &SessionRef, err: &JsValue) -> SerialPortFailure {
        if sess.borrow().timed_out {
            SerialPortFailure::Timeout
        } else {
            failure_from_io_error(error_name(err).as_deref())
        }
    }

    /// open → 読み捨て → 送信 → 受信。open 成功の直後に `needs_close` を立てる（後片付けが close する印）。
    async fn drive(
        sess: &SessionRef,
        port: &JsValue,
        started: f64,
    ) -> Result<ReceivedLine, SerialPortFailure> {
        let options = make_options().map_err(|_| SerialPortFailure::Internal)?;
        // open() は中断できない。期限を過ぎても完了を待ってから判定する。
        if let Err(err) = call_await(port, "open", &[options.into()]).await {
            return Err(if sess.borrow().timed_out {
                SerialPortFailure::Timeout
            } else {
                failure_from_open_error(error_name(&err).as_deref())
            });
        }
        // open 成功の直後に印を立てる。この後の読み書き待ちで取り消され、先行の後片付けが走っていても、
        // 後片付けが最新の印を読んで close できるようにする。
        sess.borrow_mut().needs_close = true;
        let stop = |s: &SessionRef| {
            let s = s.borrow();
            s.released || s.timed_out
        };
        if stop(sess) {
            return Err(SerialPortFailure::Timeout);
        }

        // 送信前に受信データを読み捨てる（起動メッセージなどを応答と取り違えない）。
        let readable = get(port, "readable").ok_or(SerialPortFailure::Internal)?;
        let reader = call(&readable, "getReader", &[]).map_err(|_| SerialPortFailure::Internal)?;
        sess.borrow_mut().reader = Some(reader.clone());
        let mut pending = drain_before_send(sess, &reader).await?;
        if stop(sess) {
            return Err(SerialPortFailure::Timeout);
        }

        let writable = get(port, "writable").ok_or(SerialPortFailure::Internal)?;
        let writer = call(&writable, "getWriter", &[]).map_err(|_| SerialPortFailure::Internal)?;
        sess.borrow_mut().writer = Some(writer.clone());
        let data = Uint8Array::from(SEND_LINE);
        match wait_io(sess, call(&writer, "write", &[data.into()])).await {
            Ok(_) => {}
            Err(Wait::Aborted) => return Err(SerialPortFailure::Timeout),
            Err(Wait::Failed(err)) => return Err(io_failure(sess, &err)),
        }
        let _ = call(&writer, "releaseLock", &[]);
        sess.borrow_mut().writer = None;
        if stop(sess) {
            return Err(SerialPortFailure::Timeout);
        }

        // 受信（静止確認で保留にした read から続ける）
        let mut assembler = LineAssembler::new();
        loop {
            let res = match wait_io(sess, Ok(pending)).await {
                Ok(r) => r,
                Err(Wait::Aborted) => return Err(SerialPortFailure::Timeout),
                Err(Wait::Failed(err)) => return Err(io_failure(sess, &err)),
            };
            if get(&res, "done").and_then(|d| d.as_bool()) == Some(true) {
                return Err(if sess.borrow().timed_out {
                    SerialPortFailure::Timeout
                } else {
                    on_stream_done()
                });
            }
            let Some(bytes) = get(&res, "value").and_then(|v| v.dyn_into::<Uint8Array>().ok())
            else {
                return Err(SerialPortFailure::Internal);
            };
            if let Some(r) = on_chunk(&mut assembler, &bytes.to_vec(), started, now()) {
                return r;
            }
            if stop(sess) || is_late(started, now()) {
                return Err(SerialPortFailure::Timeout);
            }
            pending = call(&reader, "read", &[]).map_err(|_| SerialPortFailure::Internal)?;
        }
    }

    /// `close()` の Promise の完了を待機上限と無関係にセッションへ反映する。上限超過で `bounded` が先に失敗を返しても、
    /// 元の close が後から成功（または閉じ済みの `InvalidStateError`）で終われば `needs_close` を下ろし、閉じ済みポートへの
    /// 再 close を防ぐ。セッションが破棄済みなら何もしない（弱参照）。
    fn record_close_completion(sess: &SessionRef, pending: Promise) {
        let weak = Rc::downgrade(sess);
        wasm_bindgen_futures::spawn_local(async move {
            let closed = match JsFuture::from(pending.clone()).await {
                Ok(_) => true,
                Err(e) => error_name(&e).as_deref() == Some("InvalidStateError"),
            };
            if let Some(s) = weak.upgrade() {
                let mut s = s.borrow_mut();
                // 完了した close は進行中ではなくなる。失敗なら次の再試行が新たに close を呼ぶ。
                if s.close_pending
                    .as_ref()
                    .is_some_and(|p| Object::is(p, &pending))
                {
                    s.close_pending = None;
                }
                if closed {
                    s.needs_close = false;
                }
            }
        });
    }

    /// 全経路の後片付け。タイマー解除 → writer の releaseLock → reader の cancel と releaseLock → close。
    /// 各段の失敗を区別して記録し、全て成功したときだけ `true`。解放できなかった reader・writer・close はセッションに戻し、
    /// 再試行できる状態で残す。
    async fn cleanup(sess: &SessionRef) -> bool {
        // 実行中の後片付けがあれば、その完了を待って結果を引き継ぐ（取り消しの経路が失敗を見失わない）。
        let running = {
            let s = sess.borrow();
            if s.cleaning {
                s.cleaning_done.clone()
            } else {
                None
            }
        };
        if let Some(done) = running {
            let _ = JsFuture::from(done).await;
            let (finished, still_open) = {
                let s = sess.borrow();
                (!s.leftover && !s.cleaning, s.needs_close)
            };
            // 先行の後片付けが終わった後で open 済みの印が立っていた（中断された drive が遅れて立てた）なら、
            // 合流側で成功を引き継がず、自分で close まで行う。
            if !(finished && still_open) {
                return finished;
            }
        }
        let (timer, reader, writer, port) = {
            let mut s = sess.borrow_mut();
            s.cleaning = true;
            let slot: Rc<RefCell<Option<Function>>> = Rc::new(RefCell::new(None));
            let slot2 = slot.clone();
            s.cleaning_done = Some(Promise::new(&mut |resolve, _| {
                *slot2.borrow_mut() = Some(resolve);
            }));
            s.resolve_cleaning = slot.borrow_mut().take();
            (
                s.timer.take(),
                s.reader.take(),
                s.writer.take(),
                s.port.clone(),
            )
        };
        if let Some((handle, cb)) = timer {
            if let Some(w) = web_sys::window() {
                w.clear_timeout_with_handle(handle);
            }
            drop(cb);
        }
        let mut ok = true;
        // writer のロックは待たずに先に手放す（保留中の write の完了に依存しない）。
        if let Some(w) = writer
            && call(&w, "releaseLock", &[]).is_err()
        {
            ok = false;
            sess.borrow_mut().writer = Some(w);
        }
        if let Some(r) = reader {
            // cancel の失敗と releaseLock の失敗は別に扱う。releaseLock に失敗した reader は戻す。
            if bounded(call(&r, "cancel", &[])).await.is_err() {
                ok = false;
            }
            if call(&r, "releaseLock", &[]).is_err() {
                ok = false;
                sess.borrow_mut().reader = Some(r);
            }
        }
        // reader・writer の解放を待つ間に印が立つことがあるため、開始時ではなくここで読み直す。
        let needs_close = sess.borrow().needs_close;
        if let (true, Some(port)) = (needs_close, port) {
            // 未完了の close があれば呼び直さず完了を待つ（closing 中の close は InvalidStateError になり、
            // 閉じ済みと区別できないため）。
            let inflight = sess.borrow().close_pending.clone();
            let pending = match inflight {
                Some(p) => Ok(p.into()),
                None => {
                    let r = call(&port, "close", &[]);
                    if let Ok(v) = &r {
                        let p = Promise::resolve(v);
                        sess.borrow_mut().close_pending = Some(p.clone());
                        record_close_completion(sess, p);
                    }
                    r
                }
            };
            match bounded(pending).await {
                Ok(_) => sess.borrow_mut().needs_close = false,
                // 発行した close 自体が InvalidStateError で拒否された場合は閉じ済み（目的の状態に達している）。
                Err(e) if error_name(&e).as_deref() == Some("InvalidStateError") => {
                    sess.borrow_mut().needs_close = false;
                }
                Err(_) => ok = false,
            }
        }
        {
            let mut s = sess.borrow_mut();
            s.leftover = !ok;
            s.cleaning = false;
            s.cleaning_done = None;
            if let Some(f) = s.resolve_cleaning.take() {
                let _ = f.call0(&JsValue::UNDEFINED);
            }
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_error_mapping() {
        assert_eq!(
            failure_from_request_error(Some("NotFoundError")),
            SerialPortFailure::Cancelled
        );
        assert_eq!(
            failure_from_request_error(Some("SecurityError")),
            SerialPortFailure::PermissionDenied
        );
        for n in [Some("X"), Some("NetworkError"), None] {
            assert_eq!(failure_from_request_error(n), SerialPortFailure::Internal);
        }
    }

    #[test]
    fn open_error_mapping() {
        for (n, f) in [
            ("InvalidStateError", SerialPortFailure::Busy),
            ("NetworkError", SerialPortFailure::Busy),
            ("SecurityError", SerialPortFailure::PermissionDenied),
            ("NotFoundError", SerialPortFailure::Gone),
        ] {
            assert_eq!(failure_from_open_error(Some(n)), f);
        }
        assert_eq!(failure_from_open_error(None), SerialPortFailure::Internal);
    }

    #[test]
    fn io_error_mapping() {
        assert_eq!(
            failure_from_io_error(Some("NetworkError")),
            SerialPortFailure::Gone
        );
        for n in [
            Some("BufferOverrunError"),
            Some("BreakError"),
            Some("FramingError"),
            Some("ParityError"),
            Some("X"),
            None,
        ] {
            assert_eq!(failure_from_io_error(n), SerialPortFailure::Internal);
        }
    }

    /// 後片付けの待ち上限は 0 より大きく、期限（3 秒）を大きく超えない。
    const _: () = assert!(CLEANUP_WAIT_MS > 0 && CLEANUP_WAIT_MS <= 5000);

    #[test]
    fn deadline_boundaries() {
        assert_eq!(remaining_ms(100.0, 100.0), Some(3000.0));
        assert_eq!(remaining_ms(100.0, 3099.0), Some(1.0));
        assert_eq!(remaining_ms(100.0, 3100.0), None);
        assert!(is_late(100.0, 3100.0));
        assert!(!is_late(100.0, 3099.0));
        // 時計が逆行しても 0 経過として扱う。
        assert_eq!(remaining_ms(100.0, 50.0), Some(3000.0));
    }

    fn line(text: Option<&str>) -> ReceivedLine {
        ReceivedLine {
            text: text.map(str::to_string),
        }
    }

    #[test]
    fn chunks_assemble_a_line() {
        let mut a = LineAssembler::new();
        assert!(on_chunk(&mut a, b"po", 0.0, 10.0).is_none());
        assert_eq!(
            on_chunk(&mut a, b"ng\r\nrest", 0.0, 20.0),
            Some(Ok(line(Some("pong"))))
        );
    }

    #[test]
    fn empty_line_is_success_without_text() {
        let mut a = LineAssembler::new();
        assert_eq!(on_chunk(&mut a, b"\n", 0.0, 1.0), Some(Ok(line(None))));
    }

    #[test]
    fn late_line_is_timeout() {
        let mut a = LineAssembler::new();
        assert_eq!(
            on_chunk(&mut a, b"x\n", 0.0, 3000.0),
            Some(Err(SerialPortFailure::Timeout))
        );
    }

    #[test]
    fn overlong_line_fails() {
        let mut a = LineAssembler::new();
        assert_eq!(
            on_chunk(&mut a, &[b'x'; 257], 0.0, 1.0),
            Some(Err(SerialPortFailure::LineTooLong))
        );
    }

    #[test]
    fn cleanup_failure_turns_success_into_internal() {
        let ok: Result<ReceivedLine, _> = Ok(line(Some("pong")));
        assert_eq!(merge_cleanup(ok.clone(), true), ok);
        assert_eq!(merge_cleanup(ok, false), Err(SerialPortFailure::Internal));
        // 成功が空行でも同じ。
        assert_eq!(
            merge_cleanup(Ok(line(None)), false),
            Err(SerialPortFailure::Internal)
        );
    }

    #[test]
    fn cleanup_failure_keeps_original_failure() {
        for f in [
            SerialPortFailure::Timeout,
            SerialPortFailure::Gone,
            SerialPortFailure::LineTooLong,
        ] {
            assert_eq!(merge_cleanup::<()>(Err(f), false), Err(f));
            assert_eq!(merge_cleanup::<()>(Err(f), true), Err(f));
        }
    }

    #[test]
    fn stream_end_is_never_success() {
        assert_eq!(on_stream_done(), SerialPortFailure::Internal);
    }

    #[test]
    fn open_options_match_contract() {
        let o = open_options();
        assert_eq!(
            o[0],
            (
                "baudRate",
                OptionValue::Num(f64::from(crate::contract::BAUD_RATE))
            )
        );
        assert_eq!(o[1], ("dataBits", OptionValue::Num(8.0)));
        assert_eq!(o[2], ("stopBits", OptionValue::Num(1.0)));
        assert_eq!(o[3], ("parity", OptionValue::Str("none")));
        assert_eq!(o[4], ("flowControl", OptionValue::Str("none")));
    }
}

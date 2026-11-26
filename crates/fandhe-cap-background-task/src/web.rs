//! background-task の Web 経路（Background Synchronization API と IndexedDB。#1047、#1518 で `fandhe-web-dom` から移した）。
//!
//! 専用の Service Worker（本 crate の `web/background-task-sw.js`。機能の宣言の `web.files` で成果物の直下へ写る）の
//! `sync` イベントで「処理を 1 件予約する → ブラウザの都合で最大 1 回発火する → 実行時刻を保存する → 次に読んだとき返す」を
//! 実現する。契約は `contract` の「Web（wasm32）」節。入口は 2 つで、表を共有しない。
//!
//! - 公開入口: `driver::platform_background_task` の wasm32 分岐が返す `WebBackgroundTask`（ページに 1 つの表 [`Public`]）
//! - DOM 出力の画面: `driver` の wasm32 版 `background_task_effect`（マウントごとのポーリング）。本ファイルの
//!   予約・取り消し・読み出しを呼ぶ
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。保存形式（[`crate::RECORD_KEY`]・`decode_record`）は
//! 本 crate の契約を使う。
//!
//! # 保存先（IndexedDB、ページと Service Worker の両方が読む）
//!
//! `localStorage` は Service Worker から読めないため使わない。DB 名 [`DB_NAME`]、
//! object store [`STORE_NAME`]（out-of-line key）に 2 つの key を持つ。
//!
//! - [`PENDING_KEY`] は予約中の印（値は予約した時刻、ms）
//! - [`crate::RECORD_KEY`] は最後の実行記録
//!   （`encode_record` と同じ JSON 文字列）
//!
//! sync tag は固定の [`SYNC_TAG`]。`web/background-task-sw.js` が `sync`
//! イベントで `PENDING_KEY` を確認し、あれば `RECORD_KEY` を書いて `PENDING_KEY` を
//! 削除する（1 つの readwrite トランザクション内、取り消しと競合しても直列化される）。
//!
//! # 取り消し・二重予約の意味
//!
//! 取り消しはブラウザ側の sync 登録を消す API が無いため、`PENDING_KEY` を削除する
//! だけで対応する（SW 側は `PENDING_KEY` が無ければ無視する、べき等）。二重予約は
//! 同じ tag で `register` し直すことでブラウザ側が 1 件に合流させる（置き換え契約）。
//!
//! # 予約状態の判定（`schedule_state`）
//!
//! オーナー承認済みの方針（10/2、Issue #1047）で契約を単純化した。正確さは保証しない
//! 参考値として、`PENDING_KEY`（自前の「予約した」印）があれば `Scheduled`、無く実行
//! 記録があれば `Ran`、どちらも無ければ `NotScheduled` とする。sync tag
//! （`getTags()`）は取り消し後も残るため判定に使わない（PR #1051 codex 指摘）。
//! tag 消失を何らかの確定条件（連続観測回数等）で「放棄」と
//! 判定して `PENDING_KEY` を自動で片付ける仕組みは置かない（codex 指摘: 同期実行中の
//! 一時的な tag 消失を放棄と誤認し予約情報を消す／片付け失敗を成功扱いする／片付け
//! 失敗でポーリングが止まる／再予約が放棄カウンタを引き継ぐ、いずれも仕組み自体の
//! 削除で解消する）。`PENDING_KEY` の削除は `do_cancel` のベストエフォートの
//! 取り消し操作のみが行う。
//!
//! # 非対応判定
//!
//! secure context 外・`serviceWorker`/`SyncManager`/`indexedDB` のいずれかが無い
//! 環境では何も呼ばず `Unsupported` にする（`is_supported`、境界で実在を
//! 確認する、security.md A03）。
//!
//! # register の戻り値を使う（`ready()` は使わない）
//!
//! `do_schedule` は `container.register(SW_URL)` が返す
//! `ServiceWorkerRegistration` をそのまま保持し、それへ `sync.register()` する。
//! `container.ready()` は「現在ページを制御している」登録を返すため、既存の
//! 広い scope の Service Worker がページを制御していると、今回登録した
//! `background-task-sw.js` とは別の登録が返ってしまい、その `sync` ハンドラが
//! 一生発火しない（codex 指摘: PR #1051）。`register()` の Promise は
//! アクティベーションを待たずに登録が作られた時点で解決するため、`ready()` の
//! ような「インストールが失敗すると永久に解決しない」期限も不要になる。
//!
//! # register の scope を専用にする（既存 Service Worker を置き換えない）
//!
//! 既定（scope オプション省略）では `register(SW_URL)` が `SW_URL` と同じ
//! ディレクトリ（= ページと同じ scope）へ登録される。同じディレクトリで既存の
//! Service Worker（`fetch` 等のハンドラを持つ）が既にその scope を持っていると、
//! 新しいスクリプトがそれを置き換え、既存ハンドラが失われてしまう（codex 指摘:
//! PR #1051）。`do_schedule` は [`SW_SCOPE`]（ページ・既存 SW の既定 scope とは
//! 重ならない専用のサブパス）を指定して登録することで、既存の登録と共存する。
//! `sync.register()` はページを制御しているかに関係なく登録オブジェクトへ呼べる
//! ため、専用 scope で登録してもこの画面の用途は成立する（上記「register の
//! 戻り値を使う」と同じ理由）。
//!
//! 一方で `sync.register()` は `registration.active` が `null` の間
//! `InvalidStateError` で reject する（Bugbot 指摘: PR #1051）。`do_schedule` は
//! `sync.register()` の前に `active` になるまで短い間隔でポーリングし
//! （土台の `fandhe_platform_web::wait_service_worker_active`、有限回数で諦める）、`container.ready()` を使わずに
//! 同じ登録の activation だけを待つ。
//!
//! # 秘密値・ログ（security.md A09）
//!
//! 例外オブジェクトの `message` は console にも画面にも出さない（`name` のみ見る）。

use crate::contract::{RunRecord, ScheduleState};
use crate::error::BackgroundTaskError;
use fandhe_platform_web::{ServiceWorkerError, service_worker_error_from_name};

/// IndexedDB の DB 名（モジュール doc「保存先」参照）。
const DB_NAME: &str = "fandhe-background-task";
/// object store 名（out-of-line key）。
const STORE_NAME: &str = "kv";
/// 予約中の印の key（値は予約した時刻、ms）。
const PENDING_KEY: &str = "background-task.pending";
/// Background Sync の tag（固定）。
const SYNC_TAG: &str = "fandhe-background-task";
/// Service Worker 本体の URL（配布先ディレクトリ直下、`build-wasm-dom.sh` が
/// `web/background-task-sw.js` をここへ cp する）。
const SW_URL: &str = "background-task-sw.js";
/// 登録 scope（モジュール doc「register の scope を専用にする」参照）。
/// ページ・既存 Service Worker の既定 scope（配布先ディレクトリ直下）とは
/// 重ならない専用のサブパスとし、既存登録を置き換えない。実在するディレクトリ
/// である必要はない（scope は URL 前方一致の境界であり、配信される実体を
/// 要求しない）。
const SW_SCOPE: &str = "fandhe-background-task-scope/";

/// `sync.register()`/`serviceWorker.register()` が投げた例外の `name` を
/// [`BackgroundTaskError`] へ写す純関数（ブラウザ API を呼ばないため native からも
/// テストできる）。`message` は受け取らない（security.md A09）。分類は `fandhe-platform-web` の土台に任せ、ここは写すだけ。
fn error_from_name(name: Option<&str>) -> BackgroundTaskError {
    from_sw_error(service_worker_error_from_name(name))
}

/// 土台の [`ServiceWorkerError`] を [`BackgroundTaskError`] へ写す（`active` 待ちの打ち切りは `Other` → 内部エラー）。
fn from_sw_error(e: ServiceWorkerError) -> BackgroundTaskError {
    match e {
        ServiceWorkerError::Unsupported => BackgroundTaskError::Unsupported("background task"),
        ServiceWorkerError::PermissionDenied => {
            BackgroundTaskError::PermissionDenied("background sync")
        }
        ServiceWorkerError::Other => BackgroundTaskError::Internal("background task"),
    }
}

/// `Scheduled`/`NotScheduled`/`Ran` の判定純関数（モジュール doc「予約状態の判定」
/// 参照）。ブラウザ API を呼ばないため native からもテストできる。参考値。
/// 予約の印（`PENDING_KEY`）があれば `Scheduled`。sync tag は取り消し後も残るため
/// 判定に使わない（PR #1051 codex 指摘）。
fn schedule_state(has_pending: bool, has_record: bool) -> ScheduleState {
    if has_pending {
        return ScheduleState::Scheduled;
    }
    if has_record {
        return ScheduleState::Ran;
    }
    ScheduleState::NotScheduled
}

/// 1 回の読み出しで得た予約状態と最後の実行記録（実行記録の形式不正は `last_run` の `Err`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) state: ScheduleState,
    pub(crate) last_run: Result<Option<RunRecord>, BackgroundTaskError>,
}

/// 公開入口の表（ページに 1 つ。`contract` の「Web（wasm32）」）。ブラウザに触れないので native でも試験する。
///
/// 依頼（`schedule`・`cancel`）は確定まで 1 件だけ受け、非同期の失敗は次の依頼まで `state` の `Err` に残す。
/// 読み戻しは最後に読んだ値を返す。依頼の確定を挟んだ読み出しの結果は古いので捨てて読み直させる（`epoch`）。
#[derive(Debug, Default)]
pub(crate) struct Public {
    busy: bool,
    failure: Option<BackgroundTaskError>,
    /// 最後に読めた値。最初の読み出しが終わるまでと、読み出しに失敗した回は `None`。
    snapshot: Option<Snapshot>,
    reading: bool,
    /// 依頼が確定するたびに進む。
    epoch: u64,
}

impl Public {
    /// 依頼を受け付ける。前の依頼が確定する前なら busy で断る（待ち行列にしない）。
    pub(crate) fn begin(&mut self) -> Result<(), BackgroundTaskError> {
        if self.busy {
            return Err(BackgroundTaskError::Internal("background task busy"));
        }
        self.busy = true;
        self.failure = None;
        Ok(())
    }

    /// 依頼の確定。呼び出し側は続けて再描画を頼む（失敗は `state` に表れ、成功は読み直しで表れる）。
    pub(crate) fn finish(&mut self, result: Result<(), BackgroundTaskError>) {
        self.busy = false;
        self.failure = result.err();
        self.epoch += 1;
    }

    /// 読み出しが飛行中でなければ印を立て、始めたときの `epoch` を返す。
    pub(crate) fn start_read(&mut self) -> Option<u64> {
        if self.reading {
            return None;
        }
        self.reading = true;
        Some(self.epoch)
    }

    /// 読み出しの結果（`None` は失敗）を置く。再描画が要るなら真（値が変わった・古い結果を捨てた）。
    pub(crate) fn finish_read(&mut self, epoch: u64, snapshot: Option<Snapshot>) -> bool {
        self.reading = false;
        if epoch != self.epoch {
            return true;
        }
        let changed = self.snapshot != snapshot;
        self.snapshot = snapshot;
        changed
    }

    pub(crate) fn state(&self) -> Result<ScheduleState, BackgroundTaskError> {
        if let Some(e) = &self.failure {
            return Err(e.clone());
        }
        self.snapshot
            .as_ref()
            .map(|s| s.state)
            .ok_or(BackgroundTaskError::Internal("background task state"))
    }

    pub(crate) fn last_run(&self) -> Result<Option<RunRecord>, BackgroundTaskError> {
        self.snapshot
            .as_ref()
            .ok_or(BackgroundTaskError::Internal("background task record"))
            .and_then(|s| s.last_run.clone())
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{WebBackgroundTask, do_cancel, do_schedule, is_supported, read};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use fandhe_platform_web::{
        register_service_worker, service_worker_available, wait_service_worker_active,
    };
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        IdbDatabase, IdbObjectStore, IdbRequest, IdbTransaction, IdbTransactionMode,
        ServiceWorkerRegistration, Window,
    };

    use super::{
        DB_NAME, PENDING_KEY, Public, STORE_NAME, SW_SCOPE, SW_URL, SYNC_TAG, Snapshot,
        error_from_name, from_sw_error, schedule_state,
    };
    use crate::contract::{BackgroundTask, RECORD_KEY, RunRecord, ScheduleState, decode_record};
    use crate::error::BackgroundTaskError;

    thread_local! {
        /// 公開入口の表（ページに 1 つ。DOM 出力の画面とは共有しない）。
        static PUBLIC: RefCell<Public> = RefCell::new(Public::default());
    }

    fn window() -> Option<Window> {
        web_sys::window()
    }

    /// `target[name]` が呼び出し可能な関数として実在するかを確認する
    /// （`fandhe_cap_speech_recognition` の `web.rs` の `has_function` と同型、security.md A03）。
    fn has_function(target: &JsValue, name: &str) -> bool {
        Reflect::get(target, &JsValue::from_str(name))
            .map(|value| value.is_function())
            .unwrap_or(false)
    }

    /// `target` に `name` プロパティが存在するかを確認する（関数以外のプロパティ
    /// 存在確認、`navigator.serviceWorker` 用）。
    fn has_property(target: &JsValue, name: &str) -> bool {
        Reflect::has(target, &JsValue::from_str(name)).unwrap_or(false)
    }

    /// 例外オブジェクトの `name` を読む（`message` は読まない、security.md A09）。
    fn js_error_name(e: &JsValue) -> Option<String> {
        Reflect::get(e, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
    }

    /// 非対応判定（モジュール doc 参照）。境界で実在を確認してから呼ぶ
    /// （security.md A03）。
    pub(crate) fn is_supported(window: &Window) -> bool {
        // secure context と `navigator.serviceWorker` は土台が確かめる。
        if !service_worker_available(window) {
            return false;
        }
        let global: JsValue = js_sys::global().into();
        if !has_function(&global, "SyncManager") {
            return false;
        }
        // API の有無だけを見る。`window.indexed_db()` は利用中にサイト設定等で保存先が
        // 使えなくなっても失敗するため、ここで呼ぶと「読めない」を「非対応 = 未予約・
        // 未実行」へ畳んでしまう。実際の利用失敗は `open_db` の失敗として読み取り失敗
        // （`PollOutcome::ReadFailed`）で扱う（PR #1051 codex 指摘）。
        has_property(&global, "indexedDB")
    }

    /// 1 回しか発火しないブラウザイベントハンドラ用の `Closure` の型。
    type EventClosure = Closure<dyn FnMut(JsValue)>;

    /// `IdbRequest`（`get`/`put`/`delete`/`open` 共通の非同期結果）を 1 回だけ解決する
    /// `Promise` へ変換する。`onsuccess`/`onerror` は IDB 仕様上どちらか一度だけ発火
    /// するが、`Closure::once_into_js` は呼ばれて初めて内部の `Closure` を解放する
    /// ため、発火しなかった側は `request` から参照を外しても Rust 側のメモリが
    /// 解放されない（Bugbot 指摘: PR #1051。`do_poll` は `Scheduled` の間毎秒
    /// [`read_snapshot`] 経由で複数発行するため放置すると蓄積する）。`Closure::wrap`
    /// で両方の `Closure` を呼び出し元へ返し、`Promise` が解決するまで保持させる
    /// ことで、発火・未発火にかかわらず関数を抜けるときに確実に drop される
    /// （`forget()` しない、旧 `mic_record.rs` と同じ方針）。
    fn request_promise(request: IdbRequest) -> (Promise, Vec<EventClosure>) {
        let mut closures: Vec<EventClosure> = Vec::new();
        let promise = {
            let request = request.clone();
            let mut executor = |resolve: Function, reject: Function| {
                let success_req = request.clone();
                let clear_on_success = request.clone();
                let onsuccess = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_on_success.set_onerror(None);
                    let _ = resolve.call1(
                        &JsValue::NULL,
                        &success_req.result().unwrap_or(JsValue::UNDEFINED),
                    );
                }) as Box<dyn FnMut(JsValue)>);
                request.set_onsuccess(Some(onsuccess.as_ref().unchecked_ref()));
                closures.push(onsuccess);

                let clear_on_error = request.clone();
                let onerror = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_on_error.set_onsuccess(None);
                    let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("idb request failed"));
                }) as Box<dyn FnMut(JsValue)>);
                request.set_onerror(Some(onerror.as_ref().unchecked_ref()));
                closures.push(onerror);
            };
            Promise::new(&mut executor)
        };
        (promise, closures)
    }

    /// 開いた IndexedDB 接続を、成功・失敗のどの経路で抜けても閉じる
    /// （`do_poll` は約 1 秒ごとに開くため、閉じないと接続が溜まり後続の更新を
    /// 妨げる。PR #1051 codex 指摘）。
    struct CloseOnDrop(IdbDatabase);

    impl std::ops::Deref for CloseOnDrop {
        type Target = IdbDatabase;
        fn deref(&self) -> &IdbDatabase {
            &self.0
        }
    }

    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            self.0.close();
        }
    }

    /// DB を開く。初回（バージョン無し → 1）は `onupgradeneeded` で [`STORE_NAME`]
    /// を作る（ページ側・`web/background-task-sw.js` の両方が同じ手順で作るため、
    /// どちらが先に開いても整合する）。
    async fn open_db(window: &Window) -> Result<IdbDatabase, JsValue> {
        let factory = window
            .indexed_db()
            .ok()
            .flatten()
            .ok_or_else(|| JsValue::from_str("indexedDB unavailable"))?;
        let open_req = factory
            .open_with_u32(DB_NAME, 1)
            .map_err(|_| JsValue::from_str("idb open failed"))?;

        let mut closures: Vec<EventClosure> = Vec::new();
        let promise = {
            let open_req = open_req.clone();
            let mut executor = |resolve: Function, reject: Function| {
                // `onupgradeneeded` は発火してもしなくても `onsuccess`/`onerror` の
                // どちらかは必ず発火する。未発火ハンドラをその時点で外す（`request_promise`
                // と同じ理由）。発火・未発火にかかわらず 3 つの `Closure` すべてを
                // `closures` へ積み、呼び出し元が `Promise` の解決後に drop する
                // （Bugbot 指摘: PR #1051、`request_promise` のコメント参照）。
                let clear_upgrade_on_success = open_req.clone();
                let clear_upgrade_on_error = open_req.clone();
                let upgrade_req = open_req.clone();
                let onupgradeneeded = Closure::wrap(Box::new(move |_evt: JsValue| {
                    if let Ok(result) = upgrade_req.result() {
                        let db: IdbDatabase = result.unchecked_into();
                        if !db.object_store_names().contains(STORE_NAME) {
                            let _ = db.create_object_store(STORE_NAME);
                        }
                    }
                }) as Box<dyn FnMut(JsValue)>);
                open_req.set_onupgradeneeded(Some(onupgradeneeded.as_ref().unchecked_ref()));
                closures.push(onupgradeneeded);

                let success_req = open_req.clone();
                let clear_success_on_error = open_req.clone();
                let onsuccess = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_upgrade_on_success.set_onupgradeneeded(None);
                    clear_success_on_error.set_onerror(None);
                    let _ = resolve.call1(
                        &JsValue::NULL,
                        &success_req.result().unwrap_or(JsValue::UNDEFINED),
                    );
                }) as Box<dyn FnMut(JsValue)>);
                open_req.set_onsuccess(Some(onsuccess.as_ref().unchecked_ref()));
                closures.push(onsuccess);

                let clear_error_on_error = open_req.clone();
                let onerror = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_upgrade_on_error.set_onupgradeneeded(None);
                    clear_error_on_error.set_onsuccess(None);
                    let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("idb open failed"));
                }) as Box<dyn FnMut(JsValue)>);
                open_req.set_onerror(Some(onerror.as_ref().unchecked_ref()));
                closures.push(onerror);
            };
            Promise::new(&mut executor)
        };
        let value = JsFuture::from(promise).await?;
        drop(closures);
        Ok(value.unchecked_into())
    }

    /// トランザクションと、そこから開いた object store の両方を返す（readwrite の
    /// 書き込み確定を待つには `IdbObjectStore` だけでは `IdbTransaction` を取り出せ
    /// ないため）。
    fn store(
        db: &IdbDatabase,
        mode: IdbTransactionMode,
    ) -> Result<(IdbTransaction, IdbObjectStore), JsValue> {
        let tx = db.transaction_with_str_and_mode(STORE_NAME, mode)?;
        let os = tx.object_store(STORE_NAME)?;
        Ok((tx, os))
    }

    /// `IdbTransaction` の `complete`（全要求の書き込みが確定）を 1 回だけ解決する
    /// `Promise` へ変換する。個々の `IdbRequest` の `onsuccess` だけを見て成功を
    /// 返すと、その後トランザクションが `abort`（クオータ超過・ブラウザ都合等）で
    /// 打ち切られても呼び出し元には書き込み成功が伝わってしまう（codex 指摘:
    /// PR #1051、`device-bridge-contracts.md`「6. 嘘の成功」）。`error` は `abort` に
    /// 先立って転送されてくるため両方を拒否として扱う。[`request_promise`] と同じ
    /// 理由で 3 つの `Closure` すべてを呼び出し元へ返し、`Promise` の解決後に
    /// drop させる（Bugbot 指摘: PR #1051）。
    fn transaction_promise(tx: IdbTransaction) -> (Promise, Vec<EventClosure>) {
        let mut closures: Vec<EventClosure> = Vec::new();
        let promise = {
            let tx = tx.clone();
            let mut executor = |resolve: Function, reject: Function| {
                let clear_on_complete = tx.clone();
                let oncomplete = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_on_complete.set_onerror(None);
                    clear_on_complete.set_onabort(None);
                    let _ = resolve.call0(&JsValue::NULL);
                }) as Box<dyn FnMut(JsValue)>);
                tx.set_oncomplete(Some(oncomplete.as_ref().unchecked_ref()));
                closures.push(oncomplete);

                let clear_on_error = tx.clone();
                let reject_on_error = reject.clone();
                let onerror = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_on_error.set_oncomplete(None);
                    clear_on_error.set_onabort(None);
                    let _ = reject_on_error
                        .call1(&JsValue::NULL, &JsValue::from_str("idb transaction failed"));
                }) as Box<dyn FnMut(JsValue)>);
                tx.set_onerror(Some(onerror.as_ref().unchecked_ref()));
                closures.push(onerror);

                let clear_on_abort = tx.clone();
                let onabort = Closure::wrap(Box::new(move |_evt: JsValue| {
                    clear_on_abort.set_oncomplete(None);
                    clear_on_abort.set_onerror(None);
                    let _ = reject.call1(
                        &JsValue::NULL,
                        &JsValue::from_str("idb transaction aborted"),
                    );
                }) as Box<dyn FnMut(JsValue)>);
                tx.set_onabort(Some(onabort.as_ref().unchecked_ref()));
                closures.push(onabort);
            };
            Promise::new(&mut executor)
        };
        (promise, closures)
    }

    /// `PENDING_KEY`・`RECORD_KEY` を 1 回の readonly トランザクションで読む
    /// （モジュール doc「保存先」参照）。IDB 自体の失敗は外側の `Result` の `Err`、
    /// 実行記録の形式不正は内側の `Result` の `Err`（`ReadFailed` へ区別して畳む、
    /// `device-bridge-contracts.md`「6. 嘘の成功」）。
    async fn read_snapshot(
        db: &IdbDatabase,
    ) -> Result<(Option<u64>, Result<Option<RunRecord>, BackgroundTaskError>), JsValue> {
        let (_tx, s) = store(db, IdbTransactionMode::Readonly)?;
        let pending_req = s.get(&JsValue::from_str(PENDING_KEY))?;
        let record_req = s.get(&JsValue::from_str(RECORD_KEY))?;
        // `_closures` は `Promise` の解決（await の完了）まで保持し、関数末尾で
        // まとめて drop させる（`request_promise` のコメント参照）。
        let (pending_promise, _pending_closures) = request_promise(pending_req);
        let (record_promise, _record_closures) = request_promise(record_req);
        // 片方が失敗しても両方の完了を待ってから closure を drop する（先に `?` で抜ける
        // と、まだ完了していない要求のハンドラが解放済みの closure を呼び得る。PR #1051
        // codex 指摘）。
        let pending_res = JsFuture::from(pending_promise).await;
        let record_res = JsFuture::from(record_promise).await;
        let pending_val = pending_res?;
        let record_val = record_res?;
        let pending = pending_val.as_f64().map(|f| f as u64);
        // `undefined`（key が無い、正常な「未実行」）と、値はあるが文字列でない
        // （形式不正）を区別する（codex 指摘: 両方を `as_string() == None` へ畳むと
        // 形式不正が `NeverRan` に誤表示される、`device-bridge-contracts.md`
        // 「6. 嘘の成功」）。
        let last_run = if record_val.is_undefined() {
            Ok(None)
        } else {
            match record_val.as_string() {
                Some(text) => decode_record(text.as_bytes()).map(Some),
                None => Err(BackgroundTaskError::Internal("background task record")),
            }
        };
        Ok((pending, last_run))
    }

    /// `PENDING_KEY` を書く。要求の `onsuccess` だけでなく [`transaction_promise`]
    /// でトランザクションの `complete` まで待ってから返す（codex 指摘: PR #1051。
    /// `complete` 前に `abort` された場合は書き込みが確定しておらず、ここで `Ok`
    /// を返すと予約ボタンが成功表示のまま `PENDING_KEY` は残らない「嘘の成功」に
    /// なる、`device-bridge-contracts.md`「6.」）。
    async fn write_pending(db: &IdbDatabase, token: f64) -> Result<(), JsValue> {
        let (tx, s) = store(db, IdbTransactionMode::Readwrite)?;
        s.put_with_key(&JsValue::from_f64(token), &JsValue::from_str(PENDING_KEY))?;
        let (promise, _closures) = transaction_promise(tx);
        JsFuture::from(promise).await?;
        Ok(())
    }

    /// `PENDING_KEY` を消す。[`write_pending`] と同じ理由でトランザクションの
    /// `complete` まで待つ（`abort` された場合、取り消しボタンが成功表示でも印が
    /// 残ってしまう）。
    async fn delete_pending(db: &IdbDatabase) -> Result<(), JsValue> {
        let (tx, s) = store(db, IdbTransactionMode::Readwrite)?;
        s.delete(&JsValue::from_str(PENDING_KEY))?;
        let (promise, _closures) = transaction_promise(tx);
        JsFuture::from(promise).await?;
        Ok(())
    }

    /// `PENDING_KEY` が `token`（自分が [`write_pending`] で書いた値）のときだけ消す。
    /// 同一オリジンの別タブが同時に予約して印を書き換えていたら触らない（予約失敗の
    /// 後片付けで他タブの予約を消さない。PR #1051 codex 指摘）。読み出しと削除は 1 本の
    /// readwrite トランザクション内で行い（`onsuccess` 内で削除を積む）、IndexedDB が
    /// タブ間で直列化するため比較と削除の間に割り込まれない。`get` の `onsuccess`
    /// も [`Closure::wrap`] で保持し、関数末尾まで drop しない（`get` がエラーになり
    /// `onsuccess` が発火しなかった場合でも解放する、Bugbot 指摘: PR #1051）。
    async fn delete_pending_if(db: &IdbDatabase, token: f64) -> Result<(), JsValue> {
        let (tx, s) = store(db, IdbTransactionMode::Readwrite)?;
        let req = s.get(&JsValue::from_str(PENDING_KEY))?;
        let req_for_cb = req.clone();
        let onsuccess = Closure::wrap(Box::new(move |_evt: JsValue| {
            let current = req_for_cb.result().ok().and_then(|v| v.as_f64());
            if current == Some(token) {
                let _ = s.delete(&JsValue::from_str(PENDING_KEY));
            }
        }) as Box<dyn FnMut(JsValue)>);
        req.set_onsuccess(Some(onsuccess.as_ref().unchecked_ref()));
        let (promise, _tx_closures) = transaction_promise(tx);
        JsFuture::from(promise).await?;
        drop(onsuccess);
        Ok(())
    }

    /// 予約失敗時の後片付け（自分の予約の印を消す）を行い、返すエラーを決める。
    /// 後片付け自体が失敗したら、印が残って後から実行され得るため元のエラーでは
    /// なく「後片付けに失敗した」ことを返す（失敗確定と表示しない。PR #1051 codex 指摘）。
    async fn cleanup_then(
        db: &IdbDatabase,
        token: f64,
        original: BackgroundTaskError,
    ) -> BackgroundTaskError {
        match delete_pending_if(db, token).await {
            Ok(()) => original,
            Err(_) => BackgroundTaskError::Internal("background task schedule cleanup"),
        }
    }

    /// `registration.sync.register(tag)` を呼ぶ。`SyncManager` が無い（非対応
    /// ブラウザが `register()` の後に判明する稀な経路）場合は `Unsupported`。
    async fn sync_register(
        registration: &ServiceWorkerRegistration,
        tag: &str,
    ) -> Result<(), BackgroundTaskError> {
        let reg_value: JsValue = registration.clone().into();
        let sync_value = Reflect::get(&reg_value, &JsValue::from_str("sync"))
            .map_err(|_| BackgroundTaskError::Internal("background task"))?;
        if !has_function(&sync_value, "register") {
            return Err(BackgroundTaskError::Unsupported("background task"));
        }
        let register_fn: Function = Reflect::get(&sync_value, &JsValue::from_str("register"))
            .map_err(|_| BackgroundTaskError::Internal("background task"))?
            .unchecked_into();
        let promise_value = register_fn
            .call1(&sync_value, &JsValue::from_str(tag))
            .map_err(|e| error_from_name(js_error_name(&e).as_deref()))?;
        JsFuture::from(Promise::from(promise_value))
            .await
            .map(|_| ())
            .map_err(|e| error_from_name(js_error_name(&e).as_deref()))
    }

    /// 「予約する」の OS 呼び出し（モジュール doc「取り消し・二重予約の意味」参照）。
    /// `register()` が返す登録をそのまま使う（`container.ready()` は別の登録を
    /// 返し得るため使わない、モジュール doc「register の戻り値を使う」参照）。
    /// `sync.register()` の前に土台の `wait_service_worker_active` で worker の activation を
    /// 待つ（Bugbot 指摘: active 前に呼ぶと reject される。`Instant` は使わず 50 ms × 最大 100 回）。register が失敗したら
    /// `PENDING_KEY` を削除して戻す（契約表「9. 失敗時のリソース解放」）。
    pub(crate) async fn do_schedule(window: Window) -> Result<(), BackgroundTaskError> {
        let registration = register_service_worker(&window, SW_URL, SW_SCOPE)
            .await
            .map_err(from_sw_error)?;

        let db = CloseOnDrop(
            open_db(&window)
                .await
                .map_err(|_| BackgroundTaskError::Internal("background task"))?,
        );
        // 予約ごとの印。ミリ秒に乱数の端数を足し、同じミリ秒に別タブが予約しても
        // 区別できるようにする（`read_snapshot` は整数部だけを読む）。
        let token = js_sys::Date::now().floor() + js_sys::Math::random();
        write_pending(&db, token)
            .await
            .map_err(|_| BackgroundTaskError::Internal("background task"))?;

        if let Err(e) = wait_service_worker_active(&window, &registration).await {
            return Err(cleanup_then(&db, token, from_sw_error(e)).await);
        }

        match sync_register(&registration, SYNC_TAG).await {
            Ok(()) => Ok(()),
            Err(e) => Err(cleanup_then(&db, token, e).await),
        }
    }

    /// 「予約を取り消す」。非対応環境では `Unsupported`、対応環境では
    /// `PENDING_KEY` を削除してべき等に戻す（未予約での取り消しも契約上 `Ok`、
    /// `fandhe_device::background_task` モジュール doc 参照）。Background Sync に
    /// 取り消し API は無いためベストエフォート（オーナー承認済みの方針、10/2）。
    /// 直前に始まった実行は記録として残り得る。
    pub(crate) async fn do_cancel(window: Window) -> Result<(), BackgroundTaskError> {
        if !is_supported(&window) {
            return Err(BackgroundTaskError::Unsupported("background task"));
        }
        let db = CloseOnDrop(
            open_db(&window)
                .await
                .map_err(|_| BackgroundTaskError::Internal("background task"))?,
        );
        delete_pending(&db)
            .await
            .map_err(|_| BackgroundTaskError::Internal("background task"))?;
        Ok(())
    }

    /// 予約状態と最後の実行記録を 1 回読む。非対応環境は呼ばずに「未予約・未実行」へ畳む
    /// （`ponytail:` DOM 出力の画面の表示の簡略化。公開入口は先に `is_supported` で `Unsupported` を返すので通らない）。
    /// IDB の読み取り自体が失敗した回は `None`（呼び出し側は表示を書き換えずに読み直す）。sync tag（`getTags()`）は見ない
    /// （取り消し後も tag は残るため、tag で `Scheduled` を判定すると取り消しが反映されない。PR #1051 codex 指摘）。
    pub(crate) async fn read(window: &Window) -> Option<Snapshot> {
        if !is_supported(window) {
            return Some(Snapshot {
                state: ScheduleState::NotScheduled,
                last_run: Ok(None),
            });
        }
        let db = open_db(window).await.map(CloseOnDrop).ok()?;
        let (pending, last_run) = read_snapshot(&db).await.ok()?;
        let has_record = matches!(&last_run, Ok(Some(_)));
        Some(Snapshot {
            state: schedule_state(pending.is_some(), has_record),
            last_run,
        })
    }

    /// 対応している環境の `window`。無ければ `Unsupported`（同期に返す失敗）。
    fn supported_window() -> Result<Window, BackgroundTaskError> {
        window()
            .filter(is_supported)
            .ok_or(BackgroundTaskError::Unsupported("background task"))
    }

    /// 公開入口の依頼。受け付けたら `Ok` を返し、確定は表へ置いて再描画を頼む。
    fn submit(schedule: bool) -> Result<(), BackgroundTaskError> {
        let window = supported_window()?;
        PUBLIC.with(|p| p.borrow_mut().begin())?;
        wasm_bindgen_futures::spawn_local(async move {
            let result = if schedule {
                do_schedule(window).await
            } else {
                do_cancel(window).await
            };
            PUBLIC.with(|p| p.borrow_mut().finish(result));
            fandhe_runtime::request_repaint();
        });
        Ok(())
    }

    /// 読み出しが飛行中でなければ 1 回だけ読み直し、変わったら再描画を頼む。
    fn refresh(window: Window) {
        let Some(epoch) = PUBLIC.with(|p| p.borrow_mut().start_read()) else {
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            let snapshot = read(&window).await;
            if PUBLIC.with(|p| p.borrow_mut().finish_read(epoch, snapshot)) {
                fandhe_runtime::request_repaint();
            }
        });
    }

    /// `platform_background_task()` の wasm32 分岐が返す公開入口（状態は [`PUBLIC`] に置く）。
    pub(crate) struct WebBackgroundTask;

    impl BackgroundTask for WebBackgroundTask {
        fn schedule(&self) -> Result<(), BackgroundTaskError> {
            submit(true)
        }

        fn cancel(&self) -> Result<(), BackgroundTaskError> {
            submit(false)
        }

        fn state(&self) -> Result<ScheduleState, BackgroundTaskError> {
            refresh(supported_window()?);
            PUBLIC.with(|p| p.borrow().state())
        }

        fn last_run(&self) -> Result<Option<RunRecord>, BackgroundTaskError> {
            refresh(supported_window()?);
            PUBLIC.with(|p| p.borrow().last_run())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_from_name_maps_security_error_to_unsupported() {
        assert!(matches!(
            error_from_name(Some("SecurityError")),
            BackgroundTaskError::Unsupported("background task")
        ));
    }

    #[test]
    fn error_from_name_maps_not_allowed_to_permission_denied() {
        assert!(matches!(
            error_from_name(Some("NotAllowedError")),
            BackgroundTaskError::PermissionDenied("background sync")
        ));
    }

    #[test]
    fn error_from_name_maps_unknown_or_missing_to_internal() {
        assert!(matches!(
            error_from_name(Some("TypeError")),
            BackgroundTaskError::Internal("background task")
        ));
        assert!(matches!(
            error_from_name(None),
            BackgroundTaskError::Internal("background task")
        ));
    }

    #[test]
    fn schedule_state_is_scheduled_only_when_pending() {
        assert_eq!(schedule_state(true, false), ScheduleState::Scheduled);
        assert_eq!(schedule_state(true, true), ScheduleState::Scheduled);
    }

    #[test]
    fn schedule_state_is_ran_when_record_present_and_no_pending_or_tag() {
        assert_eq!(schedule_state(false, true), ScheduleState::Ran);
    }

    #[test]
    fn schedule_state_is_not_scheduled_without_pending_tag_or_record() {
        assert_eq!(schedule_state(false, false), ScheduleState::NotScheduled);
    }

    /// Service Worker のスクリプト（`web/background-task-sw.js`）が Rust 側と同じ DB 名・store 名・key・tag を使い、
    /// ファイル名が登録する URL と同じであること（どちらかを変えると予約が実行記録に届かなくなる）。
    #[test]
    fn sw_script_shares_names_with_rust() {
        let js = include_str!("../web/background-task-sw.js");
        for (name, value) in [
            ("DB_NAME", DB_NAME),
            ("STORE_NAME", STORE_NAME),
            ("PENDING_KEY", PENDING_KEY),
            ("RECORD_KEY", crate::RECORD_KEY),
            ("SYNC_TAG", SYNC_TAG),
        ] {
            let line = format!("const {name} = \"{value}\";");
            assert!(js.contains(&line), "{line} が SW のスクリプトに無い");
        }
        assert_eq!(SW_URL, "background-task-sw.js");
        assert_eq!(SW_SCOPE, "fandhe-background-task-scope/");
    }

    fn snapshot(state: ScheduleState) -> Option<Snapshot> {
        Some(Snapshot {
            state,
            last_run: Ok(None),
        })
    }

    /// 最初の読み出しが終わるまでと読み出しに失敗した回は `Err(Internal)`（未予約・未実行と見せない）。
    #[test]
    fn public_reads_are_err_until_read_and_after_read_failure() {
        let mut p = Public::default();
        assert!(matches!(p.state(), Err(BackgroundTaskError::Internal(_))));
        assert!(matches!(
            p.last_run(),
            Err(BackgroundTaskError::Internal(_))
        ));

        let epoch = p.start_read().expect("飛行中でなければ読み出しを始める");
        assert_eq!(p.start_read(), None, "読み出しは 1 本だけ");
        assert!(p.finish_read(epoch, snapshot(ScheduleState::Ran)));
        assert_eq!(p.state(), Ok(ScheduleState::Ran));
        assert_eq!(p.last_run(), Ok(None));

        let epoch = p.start_read().expect("終わった後は読み直せる");
        assert!(
            !p.finish_read(epoch, snapshot(ScheduleState::Ran)),
            "変わらなければ再描画しない"
        );
        let epoch = p.start_read().expect("終わった後は読み直せる");
        assert!(p.finish_read(epoch, None));
        assert!(matches!(p.state(), Err(BackgroundTaskError::Internal(_))));
    }

    /// 確定する前の依頼は busy。非同期の失敗は次の依頼まで `state` の `Err` に残る。
    #[test]
    fn public_requests_are_busy_until_finished_and_keep_failure() {
        let mut p = Public::default();
        p.begin().expect("最初の依頼は受け付ける");
        assert_eq!(
            p.begin(),
            Err(BackgroundTaskError::Internal("background task busy"))
        );
        p.finish(Err(BackgroundTaskError::PermissionDenied(
            "background sync",
        )));
        let epoch = p.start_read().expect("読み出しを始める");
        p.finish_read(epoch, snapshot(ScheduleState::NotScheduled));
        assert_eq!(
            p.state(),
            Err(BackgroundTaskError::PermissionDenied("background sync"))
        );
        assert_eq!(p.last_run(), Ok(None), "失敗は last_run には出さない");

        p.begin().expect("確定の後は受け付ける");
        assert_eq!(p.state(), Ok(ScheduleState::NotScheduled));
    }

    /// 依頼の確定を挟んだ読み出しの結果は古いので捨て、再描画で読み直させる。
    #[test]
    fn public_discards_read_that_straddles_a_request() {
        let mut p = Public::default();
        let epoch = p.start_read().expect("読み出しを始める");
        p.begin().expect("依頼を受け付ける");
        p.finish(Ok(()));
        assert!(p.finish_read(epoch, snapshot(ScheduleState::NotScheduled)));
        assert!(matches!(p.state(), Err(BackgroundTaskError::Internal(_))));

        let epoch = p.start_read().expect("読み直せる");
        assert!(p.finish_read(epoch, snapshot(ScheduleState::Scheduled)));
        assert_eq!(p.state(), Ok(ScheduleState::Scheduled));
    }
}

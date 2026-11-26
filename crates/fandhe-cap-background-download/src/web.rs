//! background-download の Web 経路（Background Fetch API と Cache Storage。親 #100、Issue #393、#1518 で `fandhe-web-dom` から移した）。
//!
//! 専用の Service Worker（本 crate の `web/background-download-sw.js`。機能の宣言の `web.files` で成果物の直下へ写る）で
//! ダウンロードをブラウザへ依頼する。Chromium だけが対応し、他のブラウザは `Unsupported` を返す。契約は `contract` の
//! 「Web（wasm32）」節。入口は 2 つで、表を共有しない。
//!
//! - 公開入口: `driver::platform_background_download` の wasm32 分岐が返す `WebBackgroundDownload`（ページに 1 つの表 [`Public`]）
//! - DOM 出力の画面: `driver` の wasm32 版 `background_download_effect`（マウントごとのポーリングとタイマー）。本ファイルの
//!   開始・取り消し・読み出しを呼ぶ
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。共有するのは判定 [`completion_status`]、
//! URL 検証 [`check_url`]、保存名 [`crate::FILE_NAME`] の 3 つ。
//!
//! # 構成と保存先（Cache Storage、ページと Service Worker の両方が読む）
//!
//! キャッシュ名 `fandhe-background-download` に 3 つの key を置く。
//!
//! - `current`: 今の世代の fetch id（ページが書く。開始・取り消しのたびに変える）
//! - `result`: その世代の結果 `{id, kind, status, bytes, url, reason}`（SW が書く。
//!   取り消しはページが書く）
//! - `FILE_NAME`: 2xx かつ 1 バイト以上の本文（SW が書く。key は世代別の `FILE_NAME/<id>`、結果も `-result/<id>`）
//!
//! SW の URL・scope は background-task（`fandhe-cap-background-task` の `web.rs`）と重ならない専用名にし、既存の SW を
//! 置き換えない。`register()` の戻り値をそのまま使い、`container.ready()` は使わない（別の登録を返し得るため）。
//!
//! # 世代（契約表 2）
//!
//! 開始・取り消しのたびに `current` の id を新しくする。SW は完了イベントの
//! `registration.id` が `current` と一致するときだけ書き、書いた後でもう一度 `current` を
//! 読んで食い違えば本文を消す。取り消しは先に `current` を差し替えてから本文を消すので、
//! 飛行中の古い完了が後から結果を上書きしても status には現れない（id 不一致で捨てる）。
//! id の連番は一意にするためだけの `Date::now()` で、経過時間は測らないので壁時計でよい。
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! - 守る: 1 マウント内の開始・取り消し・完了の順序、古い世代の完了の破棄、失敗・HTTP
//!   エラー・0 バイト・保存ファイル欠落・許可外の最終 URL を成功にしないこと、
//!   `fetch()` が拒否されたとき `current` を残さないこと（公開入口から呼んだときも同じ）
//! - 守らない: 複数タブの同時操作、公開入口と DOM 出力の画面の同時操作、再起動後の完了理由の正確さ、ブラウザ UI から
//!   取り消したときの表示反映の時間差、SW の完了処理が途中で死んだ場合の「転送中」の張り付き
//!   （`ponytail:` 張り付きを検知する期限は置かない）。実ブラウザでの継続確認は #380
//!
//! # 秘密値・ログ（security.md A09）
//!
//! 画面とログに URL・例外の `message`・`failureReason` の生文字列を出さない。
//! 最終 URL は Cache Storage に置くだけで表示しない。

use crate::contract::{DownloadStatus, completion_status};
use crate::error::BackgroundDownloadError;
use fandhe_device::http::check_url;
use fandhe_platform_web::ServiceWorkerError;

/// Service Worker 本体の URL（配布先ディレクトリ直下）と登録 scope。scope は background-task と重ならない専用のサブパス。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const SW_URL: &str = "background-download-sw.js";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const SW_SCOPE: &str = "fandhe-background-download-scope/";
/// Cache Storage のキャッシュ名と key（`web/background-download-sw.js` と一致させる）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const CACHE_NAME: &str = "fandhe-background-download";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const KEY_CURRENT: &str = "fandhe-background-download-current";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const KEY_RESULT: &str = "fandhe-background-download-result";

/// SW が `result` に書く結果の 1 世代分（`web/background-download-sw.js` と形を合わせる）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ResultRecord {
    id: String,
    /// `completed` / `failed` / `cancelled`。
    kind: String,
    http_status: Option<u16>,
    bytes: u64,
    final_url: String,
    reason: String,
}

/// `failureReason`（Background Fetch の失敗理由）を固定文言へ写す（A09）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn failure_text(reason: &str) -> &'static str {
    match reason {
        "bad-status" => "HTTP エラー",
        "fetch-error" => "接続できません",
        "quota-exceeded" => "保存領域が足りません",
        _ => "転送に失敗しました",
    }
}

/// 開始・取り消しが投げた例外の `name` を [`BackgroundDownloadError`] へ写す。`message` は読まない。
/// 分類は `fandhe-platform-web` の土台に任せ、ここは写すだけ。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn error_from_name(name: Option<&str>) -> BackgroundDownloadError {
    from_sw_error(fandhe_platform_web::service_worker_error_from_name(name))
}

/// 土台の [`ServiceWorkerError`] を [`BackgroundDownloadError`] へ写す（`register()` の失敗にも使う）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn from_sw_error(e: ServiceWorkerError) -> BackgroundDownloadError {
    match e {
        ServiceWorkerError::PermissionDenied => {
            BackgroundDownloadError::PermissionDenied("background fetch")
        }
        ServiceWorkerError::Unsupported => {
            BackgroundDownloadError::Unsupported("background download")
        }
        ServiceWorkerError::Other => BackgroundDownloadError::Internal("background download"),
    }
}

/// 登録の `active` 待ちが切れたときの失敗。移す前は background-task の `Internal` を写していたため、文言を変えない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const ACTIVATION_TIMEOUT: BackgroundDownloadError =
    BackgroundDownloadError::Internal("background task");

/// 観測した材料から状態を決める純関数（モジュール doc 参照）。
///
/// - `current_id`: 今の世代の id
/// - `running`: この id の Background Fetch 登録が残っていれば受信済みバイト数
/// - `record`: `result`（id が違えば無視する）
/// - `file_bytes`: キャッシュに保存された本文のバイト数
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn status_from(
    current_id: &str,
    running: Option<u64>,
    record: Option<&ResultRecord>,
    file_bytes: Option<u64>,
) -> DownloadStatus {
    if let Some(r) = record.filter(|r| r.id == current_id) {
        match r.kind.as_str() {
            "completed" => {
                if check_url(&r.final_url).is_err() {
                    return DownloadStatus::Failed("許可されていない転送先です".to_string());
                }
                return match completion_status(r.http_status, r.bytes) {
                    // 嘘の成功を防ぐ: 本文が実在しサイズが合うときだけ完了にする。
                    DownloadStatus::Completed { bytes } if file_bytes != Some(bytes) => {
                        DownloadStatus::Failed("保存したファイルが見つかりません".to_string())
                    }
                    other => other,
                };
            }
            "failed" => return DownloadStatus::Failed(failure_text(&r.reason).to_string()),
            "cancelled" => return DownloadStatus::Cancelled,
            _ => {}
        }
    }
    match running {
        Some(received) => DownloadStatus::Running {
            received,
            total: None,
        },
        None => DownloadStatus::Idle,
    }
}

/// 開始失敗時に `current` を消してよいか。マウントが生きていて、current が自分の世代のときだけ。
/// 旧マウントの遅れた失敗が、再マウント後の新世代（取り消し済みを含む）の current を消さないための判定。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn should_drop_failed_start(live: bool, current: Option<&str>, my_id: &str) -> bool {
    live && current == Some(my_id)
}

/// 公開入口の開始の失敗を、次の `start`・`cancel` まで `status` に出す固定文言へ写す（`contract` の「Web（wasm32）」、A09）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn start_failure_text(e: &BackgroundDownloadError) -> &'static str {
    match e {
        BackgroundDownloadError::PermissionDenied(_) => "許可されていません",
        _ => "開始できませんでした",
    }
}

/// 公開入口の表（ページに 1 つ。`contract` の「Web（wasm32）」）。ブラウザに触れないので native でも試験する。
///
/// 依頼（`start`・`cancel`）は確定まで 1 件だけ受け、開始の失敗は次の依頼まで `status` の `Failed` に残す。
/// 読み戻しは最後に読んだ値を返す。依頼の確定を挟んだ読み出しの結果は古いので捨てて読み直させる（`epoch`）。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Default)]
struct Public {
    busy: bool,
    failure: Option<&'static str>,
    /// 最後に読んだ値。最初の読み出しが終わるまでは `None`。
    last: Option<Result<DownloadStatus, BackgroundDownloadError>>,
    reading: bool,
    /// 依頼が確定するたびに進む。
    epoch: u64,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl Public {
    /// 依頼を受け付ける。前の依頼が確定する前なら busy で断る（待ち行列にしない）。
    fn begin(&mut self) -> Result<(), BackgroundDownloadError> {
        if self.busy {
            return Err(BackgroundDownloadError::Internal(
                "background download busy",
            ));
        }
        self.busy = true;
        self.failure = None;
        Ok(())
    }

    /// 依頼の確定。開始の失敗だけを残す（取り消しの失敗は世代を変えないので、読み戻しに転送中が残る）。
    /// 呼び出し側は続けて再描画を頼む。
    fn finish(&mut self, start: bool, result: Result<(), BackgroundDownloadError>) {
        self.busy = false;
        self.failure = match result {
            Err(e) if start => Some(start_failure_text(&e)),
            _ => None,
        };
        self.epoch += 1;
    }

    /// 読み出しが飛行中でなければ印を立て、始めたときの `epoch` を返す。
    fn start_read(&mut self) -> Option<u64> {
        if self.reading {
            return None;
        }
        self.reading = true;
        Some(self.epoch)
    }

    /// 読み出しの結果を置く。再描画が要るなら真（値が変わった・古い結果を捨てた）。
    fn finish_read(
        &mut self,
        epoch: u64,
        status: Result<DownloadStatus, BackgroundDownloadError>,
    ) -> bool {
        self.reading = false;
        if epoch != self.epoch {
            return true;
        }
        let status = Some(status);
        let changed = self.last != status;
        self.last = status;
        changed
    }

    fn status(&self) -> Result<DownloadStatus, BackgroundDownloadError> {
        if let Some(text) = self.failure {
            return Ok(DownloadStatus::Failed(text.to_string()));
        }
        self.last
            .clone()
            .unwrap_or(Err(BackgroundDownloadError::Internal(
                "background download status",
            )))
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{
    WebBackgroundDownload, do_cancel, do_start, do_status, is_supported, resolve_url,
};

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use fandhe_platform_web::{
        find_service_worker, register_service_worker, service_worker_available,
        wait_service_worker_active,
    };
    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::Window;

    use super::*;
    use crate::FILE_NAME;
    use crate::contract::BackgroundDownload;

    thread_local! {
        /// 公開入口の表（ページに 1 つ。DOM 出力の画面とは共有しない）。
        static PUBLIC: RefCell<Public> = RefCell::new(Public::default());
    }

    fn internal<E>(_: E) -> BackgroundDownloadError {
        BackgroundDownloadError::Internal("background download")
    }

    fn get(target: &JsValue, name: &str) -> JsValue {
        Reflect::get(target, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    fn js_error_name(e: &JsValue) -> Option<String> {
        get(e, "name").as_string()
    }

    /// `target[name](...args)` を呼び、返り値（Promise でなくてもよい）を待つ。
    /// web-sys に型が無い API（Background Fetch）と Cache Storage をまとめて Reflect で呼ぶ。
    async fn call(target: &JsValue, name: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let f: Function = Reflect::get(target, &JsValue::from_str(name))?
            .dyn_into()
            .map_err(|_| JsValue::from_str("not a function"))?;
        let list = Array::new();
        for a in args {
            list.push(a);
        }
        let v = Reflect::apply(&f, target, &list)?;
        JsFuture::from(Promise::resolve(&v)).await
    }

    pub(crate) fn is_supported(w: &Window) -> bool {
        // secure context と `navigator.serviceWorker` は土台が確かめる。
        if !service_worker_available(w) {
            return false;
        }
        let global: JsValue = js_sys::global().into();
        get(&global, "BackgroundFetchManager").is_function()
            && Reflect::has(&global, &JsValue::from_str("caches")).unwrap_or(false)
    }

    async fn open_cache(w: &Window) -> Result<JsValue, JsValue> {
        let caches = get(w.as_ref(), "caches");
        call(&caches, "open", &[JsValue::from_str(CACHE_NAME)]).await
    }

    /// key の本文を文字列で返す（無ければ `None`）。
    async fn cache_text(cache: &JsValue, key: &str) -> Result<Option<String>, JsValue> {
        let r = call(cache, "match", &[JsValue::from_str(key)]).await?;
        if r.is_undefined() {
            return Ok(None);
        }
        Ok(call(&r, "text", &[]).await?.as_string())
    }

    async fn cache_len(cache: &JsValue, key: &str) -> Result<Option<u64>, JsValue> {
        let r = call(cache, "match", &[JsValue::from_str(key)]).await?;
        if r.is_undefined() {
            return Ok(None);
        }
        let blob = call(&r, "blob", &[]).await?;
        Ok(get(&blob, "size").as_f64().map(|f| f as u64))
    }

    async fn cache_put(cache: &JsValue, key: &str, text: &str) -> Result<(), JsValue> {
        let resp = web_sys::Response::new_with_opt_str(Some(text))?;
        call(cache, "put", &[JsValue::from_str(key), resp.into()]).await?;
        Ok(())
    }

    async fn cache_delete(cache: &JsValue, key: &str) -> Result<(), JsValue> {
        call(cache, "delete", &[JsValue::from_str(key)]).await?;
        Ok(())
    }

    fn json(pairs: &[(&str, JsValue)]) -> String {
        let o = Object::new();
        for (k, v) in pairs {
            let _ = Reflect::set(&o, &JsValue::from_str(k), v);
        }
        js_sys::JSON::stringify(&o)
            .ok()
            .and_then(|s| s.as_string())
            .unwrap_or_default()
    }

    /// 壊れた記録は `Err`（成功や未観測へ畳まない、契約表 6）。
    fn parse_record(text: &str) -> Result<ResultRecord, BackgroundDownloadError> {
        let v = js_sys::JSON::parse(text).map_err(internal)?;
        let s = |k: &str| get(&v, k).as_string();
        Ok(ResultRecord {
            id: s("id").ok_or(internal(()))?,
            kind: s("kind").ok_or(internal(()))?,
            http_status: get(&v, "status").as_f64().map(|f| f as u16),
            bytes: get(&v, "bytes").as_f64().map(|f| f as u64).unwrap_or(0),
            final_url: s("url").unwrap_or_default(),
            reason: s("reason").unwrap_or_default(),
        })
    }

    /// `current` の id。無ければ `None`、壊れていれば `Err`。
    async fn current_id(cache: &JsValue) -> Result<Option<String>, BackgroundDownloadError> {
        let Some(text) = cache_text(cache, KEY_CURRENT).await.map_err(internal)? else {
            return Ok(None);
        };
        let v = js_sys::JSON::parse(&text).map_err(internal)?;
        get(&v, "id").as_string().map(Some).ok_or(internal(()))
    }

    /// 世代別の key。SW とページが同じ世代の key だけを触るため、古い世代の遅れた書き込みが
    /// 現世代の本文・結果を壊さない（契約表 2）。SW 側（background-download-sw.js）と一致させる。
    fn result_key(id: &str) -> String {
        format!("{KEY_RESULT}/{id}")
    }

    fn file_key(id: &str) -> String {
        format!("{FILE_NAME}/{id}")
    }

    /// 旧世代の本文と結果を消す。
    async fn drop_generation(cache: &JsValue, id: &str) -> Result<(), JsValue> {
        cache_delete(cache, &file_key(id)).await?;
        cache_delete(cache, &result_key(id)).await
    }

    fn new_id() -> String {
        format!("fandhe-background-download-{}", js_sys::Date::now() as u64)
    }

    async fn write_current(cache: &JsValue, id: &str) -> Result<(), JsValue> {
        cache_put(cache, KEY_CURRENT, &json(&[("id", JsValue::from_str(id))])).await
    }

    /// `id` の Background Fetch 登録（残っていれば）。
    async fn find_fetch(reg: &JsValue, id: &str) -> Result<Option<JsValue>, JsValue> {
        let bf = get(reg, "backgroundFetch");
        let r = call(&bf, "get", &[JsValue::from_str(id)]).await?;
        Ok((!r.is_undefined()).then_some(r))
    }

    /// `url` を document の base で絶対 URL にする。解決できなければ `None`。
    pub(crate) fn resolve_url(w: &Window, url: &str) -> Option<String> {
        let base = w.document().and_then(|d| d.base_uri().ok().flatten())?;
        web_sys::Url::new_with_base(url, &base)
            .ok()
            .map(|u| u.href())
    }

    /// 検査済みの絶対 URL `abs` で転送を始める。`live` が偽になったら副作用（current 差し替え・転送の開始・abort）を
    /// 起こさず戻る（旧画面の継続が、同じ root へ再マウントした新転送を壊さないための確認。公開入口は常に真）。
    /// `replace` が偽なら進行中の転送があるとき何もしない（DOM 出力の画面）、真なら abort してから始める（公開入口）。
    pub(crate) async fn do_start(
        w: Window,
        abs: String,
        live: impl Fn() -> bool,
        replace: bool,
    ) -> Result<(), BackgroundDownloadError> {
        let cache = open_cache(&w).await.map_err(internal)?;
        let reg = register_service_worker(&w, SW_URL, SW_SCOPE)
            .await
            .map_err(from_sw_error)?;
        wait_service_worker_active(&w, &reg)
            .await
            .map_err(|_| ACTIVATION_TIMEOUT)?;
        let reg: JsValue = reg.into();

        if !live() {
            return Ok(());
        }
        // 進行中なら、DOM 出力の画面は何もしない（二重開始を作らない）。公開入口は abort して置き換える。
        if let Some(id) = current_id(&cache).await?
            && let Some(f) = find_fetch(&reg, &id).await.map_err(internal)?
            && get(&f, "result").as_string().as_deref() == Some("")
        {
            if !replace {
                return Ok(());
            }
            call(&f, "abort", &[]).await.map_err(internal)?;
        }

        // 先に current を新 id へ差し替えてから旧世代を消す。逆順だと、旧 id が current の間に
        // SW が旧本文を書き戻し、誰からも参照されない本文が残る（取り消しと同じ順序）。
        let old = current_id(&cache).await?;
        if !live() {
            return Ok(());
        }
        let id = new_id();
        write_current(&cache, &id).await.map_err(internal)?;
        if let Some(old) = &old {
            drop_generation(&cache, old).await.map_err(internal)?;
        }
        if !live() {
            return Ok(());
        }

        let opts = Object::new();
        let _ = Reflect::set(&opts, &"title".into(), &"ダウンロード".into());
        let bf = get(&reg, "backgroundFetch");
        let requests = Array::of1(&JsValue::from_str(&abs));
        let args = [JsValue::from_str(&id), requests.into(), opts.into()];
        if let Err(e) = call(&bf, "fetch", &args).await {
            // 失敗した開始の世代を残さない（契約表 9）。await の間に再マウント・取り消しで
            // current が別世代へ進んでいたら触らない（契約表 2）。Cache API に CAS が無いため
            // 確認と削除の間に 1 await 分の窓が残る。
            // ponytail: 窓を閉じるなら Web Locks で start/cancel を直列化する。
            let cur = current_id(&cache).await.ok().flatten();
            if should_drop_failed_start(live(), cur.as_deref(), &id) {
                let _ = cache_delete(&cache, KEY_CURRENT).await;
            }
            return Err(error_from_name(js_error_name(&e).as_deref()));
        }
        Ok(())
    }

    /// 取り消し。`live` の意味は [`do_start`] と同じ。
    pub(crate) async fn do_cancel(
        w: Window,
        live: impl Fn() -> bool,
    ) -> Result<(), BackgroundDownloadError> {
        if !is_supported(&w) {
            return Err(BackgroundDownloadError::Unsupported("background download"));
        }
        let cache = open_cache(&w).await.map_err(internal)?;
        let old = current_id(&cache).await?;
        if !live() {
            return Ok(());
        }
        // 先に abort する。失敗したら current を変えずに Err を返し、表示と実転送を食い違わせない。
        // abort 後の古い完了は、続く世代差し替えで id 不一致になり捨てられる。
        if let (Some(old), Some(reg)) = (
            old.clone(),
            find_service_worker(&w, SW_SCOPE).await.map_err(internal)?,
        ) && let Some(f) = find_fetch(reg.as_ref(), &old).await.map_err(internal)?
        {
            call(&f, "abort", &[]).await.map_err(internal)?;
        }
        if !live() {
            return Ok(());
        }
        let id = new_id();
        write_current(&cache, &id).await.map_err(internal)?;
        if let Some(old) = &old {
            drop_generation(&cache, old).await.map_err(internal)?;
        }
        let rec = json(&[
            ("id", JsValue::from_str(&id)),
            ("kind", JsValue::from_str("cancelled")),
        ]);
        cache_put(&cache, &result_key(&id), &rec)
            .await
            .map_err(internal)
    }

    pub(crate) async fn do_status(w: &Window) -> Result<DownloadStatus, BackgroundDownloadError> {
        if !is_supported(w) {
            return Err(BackgroundDownloadError::Unsupported("background download"));
        }
        let cache = open_cache(w).await.map_err(internal)?;
        let Some(id) = current_id(&cache).await? else {
            return Ok(DownloadStatus::Idle);
        };
        let record = match cache_text(&cache, &result_key(&id))
            .await
            .map_err(internal)?
        {
            Some(t) => Some(parse_record(&t)?),
            None => None,
        };
        let file_bytes = cache_len(&cache, &file_key(&id)).await.map_err(internal)?;
        let mut running = None;
        if record.as_ref().is_none_or(|r| r.id != id) {
            // 専用 scope の登録を探すだけで、ポーリングで登録を作らない。
            if let Some(reg) = find_service_worker(w, SW_SCOPE).await.map_err(internal)?
                && let Some(f) = find_fetch(reg.as_ref(), &id).await.map_err(internal)?
            {
                // result が確定済みでも SW の完了処理が書き終えるまでは転送中に見せる。
                running = Some(get(&f, "downloaded").as_f64().unwrap_or(0.0) as u64);
            }
        }
        let status = status_from(&id, running, record.as_ref(), file_bytes);
        // 失敗で確定したのに本文が残る場合（許可外の最終 URL 等）は解放する。
        if matches!(status, DownloadStatus::Failed(_)) && file_bytes.is_some() {
            cache_delete(&cache, &file_key(&id))
                .await
                .map_err(internal)?;
        }
        Ok(status)
    }

    /// 対応している環境の `window`。無ければ `Unsupported`（同期に返す失敗）。
    fn supported_window() -> Result<Window, BackgroundDownloadError> {
        web_sys::window()
            .filter(is_supported)
            .ok_or(BackgroundDownloadError::Unsupported("background download"))
    }

    /// 公開入口の依頼。受け付けたら `Ok` を返し、確定は表へ置いて再描画を頼む。
    fn submit(w: Window, start: Option<String>) -> Result<(), BackgroundDownloadError> {
        PUBLIC.with(|p| p.borrow_mut().begin())?;
        wasm_bindgen_futures::spawn_local(async move {
            let is_start = start.is_some();
            let result = match start {
                Some(abs) => do_start(w, abs, || true, true).await,
                None => do_cancel(w, || true).await,
            };
            PUBLIC.with(|p| p.borrow_mut().finish(is_start, result));
            fandhe_runtime::request_repaint();
        });
        Ok(())
    }

    /// 読み出しが飛行中でなければ 1 回だけ読み直し、変わったら再描画を頼む。
    fn refresh(w: Window) {
        let Some(epoch) = PUBLIC.with(|p| p.borrow_mut().start_read()) else {
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            let status = do_status(&w).await;
            if PUBLIC.with(|p| p.borrow_mut().finish_read(epoch, status)) {
                fandhe_runtime::request_repaint();
            }
        });
    }

    /// `platform_background_download()` の wasm32 分岐が返す公開入口（状態は [`PUBLIC`] に置く）。
    pub(crate) struct WebBackgroundDownload;

    impl BackgroundDownload for WebBackgroundDownload {
        fn start(&self, url: &str) -> Result<(), BackgroundDownloadError> {
            let w = supported_window()?;
            // 公開入口に届く URL は Web でも検証する（A02・A03）。
            let abs = resolve_url(&w, url).ok_or(BackgroundDownloadError::InvalidInput(
                "background download url",
            ))?;
            check_url(&abs)?;
            submit(w, Some(abs))
        }

        fn cancel(&self) -> Result<(), BackgroundDownloadError> {
            submit(supported_window()?, None)
        }

        fn status(&self) -> Result<DownloadStatus, BackgroundDownloadError> {
            refresh(supported_window()?);
            PUBLIC.with(|p| p.borrow().status())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: &str) -> ResultRecord {
        ResultRecord {
            id: "a".into(),
            kind: kind.into(),
            http_status: Some(200),
            bytes: 40,
            final_url: "http://127.0.0.1:8787/items.json".into(),
            reason: String::new(),
        }
    }

    #[test]
    fn failed_start_keeps_other_generation_current() {
        // 自世代が current で生きているときだけ消す
        assert!(should_drop_failed_start(true, Some("a"), "a"));
        // 再マウント + 取り消しで current が新世代へ進んでいたら消さない
        assert!(!should_drop_failed_start(true, Some("b"), "a"));
        assert!(!should_drop_failed_start(true, None, "a"));
        // 破棄済みマウントは触らない
        assert!(!should_drop_failed_start(false, Some("a"), "a"));
    }

    #[test]
    fn running_without_record() {
        assert_eq!(
            status_from("a", Some(10), None, None),
            DownloadStatus::Running {
                received: 10,
                total: None
            }
        );
    }

    #[test]
    fn stale_record_is_ignored() {
        let mut r = rec("completed");
        r.id = "old".into();
        assert_eq!(
            status_from("a", None, Some(&r), Some(40)),
            DownloadStatus::Idle
        );
        assert!(matches!(
            status_from("a", Some(1), Some(&r), Some(40)),
            DownloadStatus::Running { .. }
        ));
    }

    #[test]
    fn nothing_observed_is_idle() {
        assert_eq!(status_from("a", None, None, None), DownloadStatus::Idle);
    }

    #[test]
    fn completed_requires_status_size_file_and_url() {
        let ok = rec("completed");
        assert_eq!(
            status_from("a", None, Some(&ok), Some(40)),
            DownloadStatus::Completed { bytes: 40 }
        );
        assert!(matches!(
            status_from("a", None, Some(&ok), None),
            DownloadStatus::Failed(_)
        ));
        assert!(matches!(
            status_from("a", None, Some(&ok), Some(3)),
            DownloadStatus::Failed(_)
        ));
        let mut r = rec("completed");
        r.http_status = Some(404);
        assert_eq!(
            status_from("a", None, Some(&r), None),
            DownloadStatus::Failed("HTTP 404".into())
        );
        let mut r = rec("completed");
        r.bytes = 0;
        assert!(matches!(
            status_from("a", None, Some(&r), Some(0)),
            DownloadStatus::Failed(_)
        ));
        let mut r = rec("completed");
        r.final_url = "http://example.com/x".into();
        assert_eq!(
            status_from("a", None, Some(&r), Some(40)),
            DownloadStatus::Failed("許可されていない転送先です".into())
        );
    }

    #[test]
    fn failed_and_cancelled() {
        let mut r = rec("failed");
        r.reason = "fetch-error".into();
        assert_eq!(
            status_from("a", None, Some(&r), None),
            DownloadStatus::Failed("接続できません".into())
        );
        assert_eq!(
            status_from("a", None, Some(&rec("cancelled")), None),
            DownloadStatus::Cancelled
        );
    }

    #[test]
    fn failure_text_maps_unknown_to_generic() {
        assert_eq!(failure_text("bad-status"), "HTTP エラー");
        assert_eq!(failure_text("quota-exceeded"), "保存領域が足りません");
        assert_eq!(
            failure_text("download-total-exceeded"),
            "転送に失敗しました"
        );
        assert_eq!(failure_text("???"), "転送に失敗しました");
    }

    #[test]
    fn error_names_map() {
        assert!(matches!(
            error_from_name(Some("NotAllowedError")),
            BackgroundDownloadError::PermissionDenied(_)
        ));
        assert!(matches!(
            error_from_name(Some("SecurityError")),
            BackgroundDownloadError::Unsupported(_)
        ));
        assert!(matches!(
            error_from_name(Some("TypeError")),
            BackgroundDownloadError::Internal(_)
        ));
        assert!(matches!(
            error_from_name(None),
            BackgroundDownloadError::Internal(_)
        ));
    }

    /// `active` 待ちが切れたときの失敗は、移す前から background-task の `Internal` を写した文言（土台へ寄せても変えない）。
    #[test]
    fn activation_timeout_keeps_its_message() {
        assert!(matches!(
            ACTIVATION_TIMEOUT,
            BackgroundDownloadError::Internal(_)
        ));
        assert_eq!(
            ACTIVATION_TIMEOUT.to_string(),
            "内部エラーが発生しました: background task"
        );
    }

    #[test]
    fn default_download_url_is_allowed_on_loopback() {
        assert!(check_url("http://127.0.0.1:8787/items.json").is_ok());
        assert!(check_url("http://example.com/items.json").is_err());
    }

    /// Service Worker のスクリプト（`web/background-download-sw.js`）が Rust 側と同じキャッシュ名・key を使い、
    /// ファイル名が登録する URL と同じであること（どちらかを変えると完了が status に届かなくなる）。
    #[test]
    fn sw_script_shares_names_with_rust() {
        let js = include_str!("../web/background-download-sw.js");
        for (name, value) in [
            ("CACHE_NAME", CACHE_NAME),
            ("KEY_CURRENT", KEY_CURRENT),
            ("KEY_RESULT", KEY_RESULT),
            ("KEY_FILE", crate::FILE_NAME),
        ] {
            let line = format!("const {name} = \"{value}\";");
            assert!(js.contains(&line), "{line} が SW のスクリプトに無い");
        }
        assert!(js.contains("const fileKey = (id) => `${KEY_FILE}/${id}`;"));
        assert!(js.contains("const resultKey = (id) => `${KEY_RESULT}/${id}`;"));
        assert_eq!(SW_URL, "background-download-sw.js");
        assert_eq!(SW_SCOPE, "fandhe-background-download-scope/");
    }

    /// 開始の失敗は 2 つの固定文言だけ（許可なし・それ以外）。
    #[test]
    fn start_failure_text_is_fixed() {
        assert_eq!(
            start_failure_text(&BackgroundDownloadError::PermissionDenied("x")),
            "許可されていません"
        );
        for e in [
            BackgroundDownloadError::Unsupported("x"),
            BackgroundDownloadError::Internal("x"),
            BackgroundDownloadError::Http("x".into()),
        ] {
            assert_eq!(start_failure_text(&e), "開始できませんでした");
        }
    }

    /// 最初の読み出しが終わるまでは `Err(Internal)`（`Idle` と見せない）。読み出しは 1 本だけ。
    #[test]
    fn public_status_is_err_until_first_read() {
        let mut p = Public::default();
        assert!(matches!(
            p.status(),
            Err(BackgroundDownloadError::Internal(_))
        ));
        let epoch = p.start_read().expect("飛行中でなければ読み出しを始める");
        assert_eq!(p.start_read(), None, "読み出しは 1 本だけ");
        assert!(p.finish_read(epoch, Ok(DownloadStatus::Idle)));
        assert_eq!(p.status(), Ok(DownloadStatus::Idle));

        let epoch = p.start_read().expect("終わった後は読み直せる");
        assert!(
            !p.finish_read(epoch, Ok(DownloadStatus::Idle)),
            "変わらなければ再描画しない"
        );
        let epoch = p.start_read().expect("終わった後は読み直せる");
        let failed = Err(BackgroundDownloadError::Internal("background download"));
        assert!(p.finish_read(epoch, failed.clone()));
        assert_eq!(p.status(), failed);
    }

    /// 確定する前の依頼は busy。開始の失敗は次の依頼まで `Failed` に残り、取り消しの失敗は残さない。
    #[test]
    fn public_requests_are_busy_until_finished_and_keep_start_failure() {
        let mut p = Public::default();
        p.begin().expect("最初の依頼は受け付ける");
        assert_eq!(
            p.begin(),
            Err(BackgroundDownloadError::Internal(
                "background download busy"
            ))
        );
        p.finish(
            true,
            Err(BackgroundDownloadError::PermissionDenied(
                "background fetch",
            )),
        );
        let epoch = p.start_read().expect("読み出しを始める");
        p.finish_read(epoch, Ok(DownloadStatus::Idle));
        assert_eq!(
            p.status(),
            Ok(DownloadStatus::Failed("許可されていません".into()))
        );

        p.begin().expect("確定の後は受け付ける");
        assert_eq!(p.status(), Ok(DownloadStatus::Idle));
        p.finish(
            false,
            Err(BackgroundDownloadError::Internal("background download")),
        );
        assert_eq!(p.status(), Ok(DownloadStatus::Idle));
    }

    /// 依頼の確定を挟んだ読み出しの結果は古いので捨て、再描画で読み直させる。
    #[test]
    fn public_discards_read_that_straddles_a_request() {
        let mut p = Public::default();
        let epoch = p.start_read().expect("読み出しを始める");
        p.begin().expect("依頼を受け付ける");
        p.finish(true, Ok(()));
        assert!(p.finish_read(epoch, Ok(DownloadStatus::Idle)));
        assert!(matches!(
            p.status(),
            Err(BackgroundDownloadError::Internal(_))
        ));

        let epoch = p.start_read().expect("読み直せる");
        let running = DownloadStatus::Running {
            received: 1,
            total: None,
        };
        assert!(p.finish_read(epoch, Ok(running.clone())));
        assert_eq!(p.status(), Ok(running));
    }
}

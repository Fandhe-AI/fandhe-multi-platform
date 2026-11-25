//! video-capture の Web 実装（`wasm32` 専用、#1515 で `fandhe-web-dom` の `video_capture.rs` から移した）。
//!
//! 契約は `contract` の「Web（wasm32）」節。`<input type="file" accept="video/*" capture="environment">` の生成・購読・解放は
//! `fandhe_platform_web` の隠した input の土台（`open_file_input`）が持ち、本モジュールは「開く → `File.size` と `<video>` の
//! `loadedmetadata` を読む → [`clip_from_browser`] で検査する」と、読み取り中の `<video>`・object URL を書く。
//! 呼び出し元は 2 つで、受け口を共有しない（input と `<video>` は要求ごとに独立した資源のため）。
//!
//! - 公開入口（`driver` の `raw_platform` の wasm32 の腕が返す [`implementation`]）: 持ち主は `InputOwner::Public`。
//!   ネイティブの OS 層と同じく `try_begin_present` で表示を記録してから開き、結果を `complete_from_os` で 1 回だけ送って
//!   `request_repaint()` で次フレームを起こす
//! - DOM 出力の画面（`driver` の wasm32 版 `video_capture_show_effect`。`fandhe-web-dom` の `demo.rs` が渡す）: 持ち主は
//!   `InputOwner::Mount`。本モジュールは [`capture_for_mount`] で契約の結果を返すだけで、画面の状態型には依存しない
//!   （`ShownClip` への写しと状態遷移は `driver` が持つ。`consumer-app-structure.md` §8.1）。input は土台がマウントの破棄で閉じ、
//!   本 crate は読み取り中の `<video>` だけを `on_mount_release` で reject して URL を外す（[`release_mount`]）
//!
//! ブラウザの制約: `click()` はボタンの click から続く同期区間で呼ぶ（土台の `open_file_input` が同期で開く）。`cancel` を出さない
//! ブラウザでは確定が来ず、画面は撮影中のまま残る（期限は張らない）。モバイルはカメラアプリへ移るとページが隠れるのが正常なため、
//! `pagehide`・`visibilitychange` でも取り消さない。
//! 資源: object URL・`<video>` の `src`・待ち受けは、成功・失敗・取り消し・画面の破棄のどの経路でも確定の時点で外す。
//! `Closure` は作らず（イベントを Promise の `resolve` / `reject` へ直接つなぐ）、動画の中身は `ArrayBuffer` へ読まない。
//! ファイル名・URL・例外の `message` はログにも画面にも出さない（契約表 8）。

use std::cell::RefCell;
use std::sync::Arc;

use fandhe_platform_web::{InputOwner, is_live, on_mount_release, open_file_input};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AddEventListenerOptions, File, HtmlVideoElement, Url};

use crate::contract::{
    VideoCaptureFailure, VideoCaptureOutcome, VideoCapturer, VideoClip, clip_from_browser,
};

/// 土台で入力を引く機能の id（`on_mount_release` の登録キーも兼ねる）。
const ID: &str = "video-capture";
const ACCEPT: &str = "video/*";
/// 背面カメラ。モバイルはカメラを開き、デスクトップは無視して通常のファイル選択になる（HTML Media Capture）。
const CAPTURE: &str = "environment";

type Outcome = Result<VideoCaptureOutcome, VideoCaptureFailure>;

/// メタデータ待ちの間だけ持つ資源。
struct Probe {
    owner: InputOwner,
    video: HtmlVideoElement,
    url: String,
    reject: js_sys::Function,
}

thread_local! {
    /// 読み取り中の `<video>` と object URL を持ち主ごとに 1 件持つ。全経路で [`release_probe`] を通して解放する。
    static PROBES: RefCell<Vec<Probe>> = const { RefCell::new(Vec::new()) };
}

/// `owner` の資源を外す（`src` を外す → `load()` で読み込みを止める → URL を revoke）。待ちを終わらせたい呼び出し側が
/// `reject` を使えるよう、取り出した記録を返す。
fn release_probe(owner: InputOwner) -> Option<Probe> {
    let probe = PROBES.with(|p| {
        let mut p = p.borrow_mut();
        let i = p.iter().position(|x| x.owner == owner)?;
        Some(p.swap_remove(i))
    })?;
    let _ = probe.video.remove_attribute("src");
    probe.video.load();
    let _ = Url::revoke_object_url(&probe.url);
    Some(probe)
}

/// 破棄されたマウントの読み取りを止める（`on_mount_release` から呼ばれる）。待ちは `reject` で終わらせ、future を残さない。
fn release_mount(mount_id: u64) {
    if let Some(probe) = release_probe(InputOwner::Mount(mount_id)) {
        let _ = probe.reject.call0(&JsValue::NULL);
    }
}

/// 選ばれた `File` のメタデータを読んで検査する。`<video>` を作れない環境は `Unsupported`。
async fn probe(owner: InputOwner, file: File) -> Result<VideoClip, VideoCaptureFailure> {
    let size = file.size();
    if !size.is_finite() || size <= 0.0 {
        // 0 バイトでは URL を作らない。
        return clip_from_browser(size, f64::NAN, 0, 0);
    }
    // 開始前にマウントが破棄されていたら URL を作らない（結果は apply で捨てられる）。
    if let InputOwner::Mount(id) = owner
        && !is_live(id)
    {
        return Err(VideoCaptureFailure::Unreadable);
    }
    let video = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.create_element("video").ok())
        .and_then(|e| e.dyn_into::<HtmlVideoElement>().ok())
        .ok_or(VideoCaptureFailure::Unsupported)?;
    video.set_muted(true);
    video.set_preload("metadata");
    let url =
        Url::create_object_url_with_blob(&file).map_err(|_| VideoCaptureFailure::Unreadable)?;
    // 同じ持ち主の前回分が残っていれば先に解放する。
    release_probe(owner);

    let once = AddEventListenerOptions::new();
    once.set_once(true);
    let mut executor = |resolve: js_sys::Function, reject: js_sys::Function| {
        let listening = video
            .add_event_listener_with_callback_and_add_event_listener_options(
                "loadedmetadata",
                &resolve,
                &once,
            )
            .and_then(|()| {
                video.add_event_listener_with_callback_and_add_event_listener_options(
                    "error", &reject, &once,
                )
            });
        PROBES.with(|p| {
            p.borrow_mut().push(Probe {
                owner,
                video: video.clone(),
                url: url.clone(),
                reject: reject.clone(),
            })
        });
        if listening.is_err() {
            let _ = reject.call0(&JsValue::NULL);
            return;
        }
        video.set_src(&url);
        // iOS Safari は `preload` を無視するため明示的に読み込みを始める。
        video.load();
    };
    let loaded = JsFuture::from(js_sys::Promise::new(&mut executor)).await;

    // 成功・失敗どちらでも、読み終えてから解放する。
    let (duration, w, h) = (video.duration(), video.video_width(), video.video_height());
    release_probe(owner);
    match loaded {
        Ok(_) => clip_from_browser(size, duration, w, h),
        Err(_) => Err(VideoCaptureFailure::Unreadable),
    }
}

/// `owner` の入力を開き、確定したら読み取って `done` を 1 回呼ぶ（ファイルなしの `change`・`cancel` は取り消し）。
/// 開けなければ `Err(Unsupported)` で、`done` は呼ばない。
fn open(
    owner: InputOwner,
    done: impl FnOnce(Outcome) + 'static,
) -> Result<(), VideoCaptureFailure> {
    open_file_input(ID, owner, Some(ACCEPT), Some(CAPTURE), move |file| {
        wasm_bindgen_futures::spawn_local(async move {
            done(match file {
                Some(file) => probe(owner, file).await.map(VideoCaptureOutcome::Captured),
                None => Ok(VideoCaptureOutcome::Cancelled),
            });
        });
    })
    .map_err(|_| VideoCaptureFailure::Unsupported)
}

/// 画面の入力を開く（`driver` の wasm32 版 effect が呼ぶ）。マウントの破棄で読み取り中の `<video>` を解くよう登録する。
pub(crate) fn capture_for_mount(
    mount_id: u64,
    done: impl FnOnce(Outcome) + 'static,
) -> Result<(), VideoCaptureFailure> {
    on_mount_release(ID, release_mount);
    open(InputOwner::Mount(mount_id), done)
}

/// 公開入口の実装。結果はネイティブの OS 層と同じ bridge の受け口へ届ける。
struct WebVideoCapturer;

impl VideoCapturer for WebVideoCapturer {
    /// `max_duration_secs` は `capture` 属性へ渡せないため使わない（`contract` の「Web（wasm32）」）。
    fn capture(&self, request_id: u64, _max_duration_secs: u32) -> Result<(), VideoCaptureFailure> {
        if !crate::driver::try_begin_present(request_id) {
            return Err(VideoCaptureFailure::Internal);
        }
        open(InputOwner::Public, move |outcome| {
            crate::driver::complete_from_os(request_id, outcome);
            fandhe_runtime::request_repaint();
        })
    }
}

/// `raw_platform` の wasm32 の腕が返す実装。
pub(crate) fn implementation() -> Arc<dyn VideoCapturer> {
    Arc::new(WebVideoCapturer)
}

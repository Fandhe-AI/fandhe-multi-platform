//! camera-capture の Web 実装（`wasm32` 専用、#1516 で `fandhe-web-dom` の `camera_capture.rs` から移した）。
//!
//! 契約は crate doc の「Web（wasm32）」節。ストリーム・`<video>`・`<canvas>` の生成と解放は `fandhe_platform_web` のカメラの土台
//! （`open_camera`・`Camera`。drop 1 か所で止まる）が持ち、本モジュールは「開く → 映像の準備を待つ → 元の寸法の RGBA を読む」と、
//! `pagehide`・非表示への遷移（`visibilitychange`）・期限を書く。結果は契約の形（`Result<Image, CameraError>`）で返し、画面の状態型には依存しない（§8.1）。
//!
//! 呼び出し元は 2 つで、記録は持ち主（[`Owner`]）ごとに 1 件。ストリームは要求ごとに独立しているため受け口を共有しない。
//!
//! - 公開入口（`driver` の `begin_/poll_/discard_camera_capture` の wasm32 分岐）: [`Owner::Public`]。自分だけの `RequestSlot`
//!   （[`public`]）に結果を置き、`request_repaint()` で次フレームを起こす
//! - DOM 出力の画面（`driver` の wasm32 版 `camera_capture_effect`）: [`Owner::Mount`]。マウントの破棄で [`discard`] する
//!
//! 許可ダイアログはページから閉じられないため、公開入口の要求を応答待ちの間に確定（discard・`pagehide`）しても、応答が届くまで
//! 記録を残して次の [`start`] を busy にする。届いたストリームはその場で止める。画面のマウントは記録をすぐ外し、届いたストリームは
//! 世代が合わないので止まる。期限はポーリングの回数で数え、`Instant::now()` は使わない。画素・デバイス名・例外の `message` は
//! ログへ出さない。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use fandhe_platform_web::{Camera, CameraFacing, open_camera};
use fandhe_runtime::request_slot::{PublicEntry, RequestSlot, SlotOwner};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{CameraError, Image, checked_rgba_len};

/// 失敗の識別子（ネイティブと同じ）。
const ID: &str = "camera";
/// 公開入口・同じマウントの要求が途中。
const BUSY: &str = "camera busy";
/// 映像の準備（`play()` と最初のフレーム）の待ちの上限（ミリ秒）。許可ダイアログの応答待ちには張らない。
const FRAME_TIMEOUT_MS: i32 = 5_000;
/// 映像の準備・hidden を見る間隔（ミリ秒）。
const POLL_INTERVAL_MS: i32 = 100;

/// 結果（元の寸法の画像・失敗・取り消し）。
pub(crate) type Outcome = Result<Image, CameraError>;

/// 記録の持ち主。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Owner {
    /// 公開入口。
    Public,
    /// DOM 出力の画面のマウント id。
    Mount(u64),
}

/// 要求 1 件。カメラは drop で止まる。
struct Session {
    generation: u64,
    /// `getUserMedia` の応答待ち。
    awaiting: bool,
    /// 応答が届いた後に入る。
    camera: Option<Camera>,
    /// 完了の手。確定（取り消し・discard を含む）で外す。外れたまま残る記録は応答待ちの公開入口だけ（busy）。
    done: Option<Box<dyn FnOnce(Outcome)>>,
}

type ListenerClosure = Closure<dyn FnMut()>;

thread_local! {
    static ACTIVE: RefCell<HashMap<Owner, Session>> = RefCell::new(HashMap::new());
    /// 全持ち主で 1 つの単調な世代。古い要求の遅れた応答を捨てる。
    static NEXT_GENERATION: Cell<u64> = const { Cell::new(0) };
    /// `pagehide` の購読（ページ寿命ぶん 1 つ）。
    static PAGEHIDE: RefCell<Option<ListenerClosure>> = const { RefCell::new(None) };
    /// `document` の `visibilitychange` の購読（ページ寿命ぶん 1 つ）。
    static VISIBILITYCHANGE: RefCell<Option<ListenerClosure>> = const { RefCell::new(None) };
}

fn map_open_error(e: fandhe_platform_web::CameraError) -> CameraError {
    use fandhe_platform_web::CameraError as E;
    match e {
        E::PermissionDenied => CameraError::PermissionDenied(ID),
        E::NoCamera | E::Unsupported => CameraError::Unsupported(ID),
        E::InUse | E::Other => CameraError::Internal(ID),
    }
}

fn is_hidden() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_some_and(|d| d.hidden())
}

/// `owner` の記録があるか（確定前か、応答待ちの公開入口）。画面の effect の再入で二重に始めないために使う。
pub(crate) fn is_running(owner: Owner) -> bool {
    ACTIVE.with(|a| a.borrow().contains_key(&owner))
}

/// `generation` の要求が確定前か。
fn is_live(owner: Owner, generation: u64) -> bool {
    ACTIVE.with(|a| {
        a.borrow()
            .get(&owner)
            .is_some_and(|s| s.generation == generation && s.done.is_some())
    })
}

/// 確定前の要求を確定する（`generation` が `None` なら世代を問わない）。カメラを止め、記録を外し（応答待ちの公開入口は残す）、
/// `outcome` があれば完了の手を呼ぶ（借用の外で）。`None` は discard・マウントの破棄で、何も届けない。
fn settle(owner: Owner, generation: Option<u64>, outcome: Option<Outcome>) {
    let taken = ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let s = a
            .get_mut(&owner)
            .filter(|s| generation.is_none_or(|g| s.generation == g))?;
        let done = s.done.take()?;
        let camera = s.camera.take();
        if !(s.awaiting && owner == Owner::Public) {
            a.remove(&owner);
        }
        Some((done, camera))
    });
    let Some((done, camera)) = taken else {
        return;
    };
    drop(camera);
    if let Some(outcome) = outcome {
        done(outcome);
    }
}

/// `owner` の要求を捨てる（公開入口の discard・マウントの破棄）。無ければ何もしない。
pub(crate) fn discard(owner: Owner) {
    settle(owner, None, None);
}

/// `pagehide`（タブを離れる・bfcache への退避）で全要求を取り消す。復帰しても再開しない。
fn cancel_all() {
    let owners: Vec<Owner> = ACTIVE.with(|a| a.borrow().keys().copied().collect());
    for owner in owners {
        settle(owner, None, Some(Err(CameraError::Cancelled(ID))));
    }
}

/// 非表示へ移ったら、映像を受け始めた要求（カメラが届いた後）を取り消してカメラを止める。許可ダイアログの応答待ちは
/// 取り消さない（モバイル Chromium はダイアログの表示中に hidden になるため）。
fn cancel_playing_on_hidden() {
    if !is_hidden() {
        return;
    }
    let owners: Vec<Owner> = ACTIVE.with(|a| {
        a.borrow()
            .iter()
            .filter(|(_, s)| s.camera.is_some())
            .map(|(owner, _)| *owner)
            .collect()
    });
    for owner in owners {
        settle(owner, None, Some(Err(CameraError::Cancelled(ID))));
    }
}

/// `target` の `event` を（未登録なら）1 度だけ購読する。購読できなければ `false`。
fn listen_once(
    cell: &'static std::thread::LocalKey<RefCell<Option<ListenerClosure>>>,
    target: Option<web_sys::EventTarget>,
    event: &str,
    handler: fn(),
) -> bool {
    cell.with(|cell| {
        if cell.borrow().is_some() {
            return true;
        }
        let Some(target) = target else {
            return false;
        };
        let closure = Closure::<dyn FnMut()>::new(handler);
        if target
            .add_event_listener_with_callback(event, closure.as_ref().unchecked_ref())
            .is_err()
        {
            return false;
        }
        *cell.borrow_mut() = Some(closure);
        true
    })
}

/// `pagehide` と `visibilitychange` を 1 度だけ購読する。応答待ちの間の離脱も取り消せるよう `getUserMedia` の前に呼ぶ
/// （`visibilitychange` は応答待ちを取り消さないので、先に購読しても許可ダイアログの間に失わない）。
fn register_listeners_once() -> bool {
    let window = web_sys::window();
    let document = window.as_ref().and_then(|w| w.document());
    listen_once(&PAGEHIDE, window.map(Into::into), "pagehide", cancel_all)
        && listen_once(
            &VISIBILITYCHANGE,
            document.map(Into::into),
            "visibilitychange",
            cancel_playing_on_hidden,
        )
}

/// `owner` の要求を始める。記録が残っていれば `Err(Internal(BUSY))`、secure context でない・`getUserMedia` が無ければ
/// `Err(Unsupported)`。`Err` のときは `done` を呼ばない。`Ok` なら `done` を 1 度だけ呼ぶ（discard・マウントの破棄では呼ばない）。
pub(crate) fn start(owner: Owner, done: impl FnOnce(Outcome) + 'static) -> Result<(), CameraError> {
    if is_running(owner) {
        return Err(CameraError::Internal(BUSY));
    }
    if !register_listeners_once() {
        return Err(CameraError::Internal(ID));
    }
    // 許可・カメラの有無は事前に問い合わせない。
    let opening = open_camera(CameraFacing::Any).map_err(map_open_error)?;
    let generation = NEXT_GENERATION.with(|n| n.replace(n.get().wrapping_add(1)));
    ACTIVE.with(|a| {
        a.borrow_mut().insert(
            owner,
            Session {
                generation,
                awaiting: true,
                camera: None,
                done: Some(Box::new(done)),
            },
        );
    });
    spawn_local(async move {
        let opened = opening.await;
        // 応答待ちの間に確定した要求は記録を外し、届いたカメラは drop する（その場で止まる）。
        if !claim(owner, generation) {
            return;
        }
        match opened {
            Ok(camera) => capture(owner, generation, camera).await,
            Err(e) => settle(owner, Some(generation), Some(Err(map_open_error(e)))),
        }
    });
    Ok(())
}

/// 許可の応答が届いた。確定前なら応答待ちを外して `true`。確定済み（応答待ちに残した公開入口の記録）なら外して `false`。
fn claim(owner: Owner, generation: u64) -> bool {
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(s) = a.get_mut(&owner).filter(|s| s.generation == generation) else {
            return false;
        };
        s.awaiting = false;
        if s.done.is_some() {
            return true;
        }
        a.remove(&owner);
        false
    })
}

/// `ms` ミリ秒待つ。`Promise` の executor が渡す `resolve` をそのまま `setTimeout` へ渡し、待つたびに `Closure` を作らない。
async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let scheduled = web_sys::window().is_some_and(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms)
                .is_ok()
        });
        if !scheduled {
            let _ = resolve.call0(&JsValue::NULL);
        }
    });
    let _ = JsFuture::from(promise).await;
}

/// 届いたカメラを記録へ入れ、再生して最初のフレームを待ち、元の寸法の RGBA を読んで確定する。
async fn capture(owner: Owner, generation: u64, camera: Camera) {
    let video = camera.video().clone();
    // `play()` の決着を見る。カメラの drop（`pause()`）が待ち中の Promise を確定させるので、この待ちは必ず終わる。
    let played: Rc<Cell<Option<bool>>> = Rc::default();
    match camera.play() {
        Some(promise) => {
            let played = Rc::clone(&played);
            spawn_local(async move {
                played.set(Some(JsFuture::from(promise).await.is_ok()));
            });
        }
        None => played.set(Some(false)),
    }
    ACTIVE.with(|a| {
        if let Some(s) = a.borrow_mut().get_mut(&owner) {
            s.camera = Some(camera);
        }
    });

    let mut waited_ms = 0;
    loop {
        if !is_live(owner, generation) {
            return;
        }
        // 届いた時点で既に hidden なら取り消し（遷移は `visibilitychange` が拾う。応答待ちの間は見ない）。
        if is_hidden() {
            settle(
                owner,
                Some(generation),
                Some(Err(CameraError::Cancelled(ID))),
            );
            return;
        }
        match played.get() {
            Some(false) => break,
            // `HAVE_CURRENT_DATA`（2）以上で、寸法が確定していれば読める。
            Some(true) if video.ready_state() >= 2 && video.video_width() > 0 => {
                let read = ACTIVE.with(|a| {
                    a.borrow_mut()
                        .get_mut(&owner)
                        .and_then(|s| s.camera.as_mut())
                        .map(read_image)
                });
                if let Some(result) = read {
                    settle(owner, Some(generation), Some(result));
                }
                return;
            }
            _ => {}
        }
        if waited_ms >= FRAME_TIMEOUT_MS {
            break;
        }
        sleep_ms(POLL_INTERVAL_MS).await;
        waited_ms += POLL_INTERVAL_MS;
    }
    // `play()` の失敗・期限切れ。
    settle(
        owner,
        Some(generation),
        Some(Err(CameraError::Internal(ID))),
    );
}

/// 今のフレームを元の寸法で読む。寸法は描く前に [`checked_rgba_len`] で確かめ、読んだ長さが合わなければ `Internal`。
fn read_image(camera: &mut Camera) -> Outcome {
    let (width, height) = (camera.video().video_width(), camera.video().video_height());
    let len = checked_rgba_len(width, height)?;
    let rgba = camera
        .read_frame(width, height)
        .filter(|rgba| rgba.len() == len)
        .ok_or(CameraError::Internal(ID))?;
    Ok(Image {
        width,
        height,
        rgba,
    })
}

/// 公開入口の記録。画面とは共有しない（crate doc の「Web（wasm32）」）。
mod public {
    use super::*;

    pub(super) static SLOT: RequestSlot<Outcome> = RequestSlot::new();
    pub(super) static ENTRY: PublicEntry = PublicEntry::new();
    /// 画面は slot を共有しないため、持ち主の印は常に空（`PublicEntry::begin` の引数を埋めるだけ）。
    pub(super) static NO_SCREEN: SlotOwner = SlotOwner::new();
}

/// `begin_camera_capture` の wasm32 分岐。
pub(crate) fn begin_public() -> Result<u64, CameraError> {
    let id = public::ENTRY
        .begin(&public::SLOT, &public::NO_SCREEN)
        .ok_or(CameraError::Internal(BUSY))?;
    let started = start(Owner::Public, move |result| {
        public::SLOT.deliver(id, result);
        // `#[fandhe::main]` の画面が poll し直すよう、次の描画を起こす。
        fandhe_runtime::request_repaint();
    });
    if let Err(e) = started {
        public::ENTRY.abort(&public::SLOT, id);
        return Err(e);
    }
    Ok(id)
}

/// `poll_camera_capture` の wasm32 分岐。取り出すと同時に記録から外す。
pub(crate) fn poll_public(request_id: u64) -> Option<Outcome> {
    public::ENTRY.poll(&public::SLOT, request_id, || {
        Err(CameraError::Internal("camera lost"))
    })
}

/// `discard_camera_capture` の wasm32 分岐。記録を捨ててカメラを止める。応答待ちなら応答が届くまで [`start`] が busy を返す。
pub(crate) fn discard_public(request_id: u64) -> bool {
    if !public::ENTRY.discard(&public::SLOT, request_id) {
        return false;
    }
    discard(Owner::Public);
    public::SLOT.clear(request_id);
    true
}

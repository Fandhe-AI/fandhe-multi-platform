//! `fandhe_core::screens::camera_capture` の effect ドライバ（camera-capture 機能 crate の `driver`）。
//!
//! 画面の `CapturePhase::Requested` を観測して [`Camera`] で撮影し、`CompletionSender` 経由で
//! `mark_capturing` / `finish_capture` を送る。呼び出し元は `fandhe-gallery` の `screens/registry.rs` の
//! `effect "camera_capture"` 行。画面の状態型を参照してよいのは本モジュールだけ
//! （契約・OS 実装は `crate` 直下・`android` / `ios`。`consumer-app-structure.md` §8.1）。
//!
//! # Web（wasm32）
//!
//! Web の実装は本 crate の `web.rs`（#1516 で `fandhe-web-dom` から移した）。公開入口の [`begin_camera_capture`] /
//! [`poll_camera_capture`] / [`discard_camera_capture`] の wasm32 分岐と、DOM 出力の画面用の同名の wasm32 版
//! `camera_capture_effect`（`fandhe_platform_web::Applier` を受け取る）が `web.rs` を使う。公開入口と画面は slot を共有しない。
//! ネイティブ版の effect はワーカースレッドで撮るため wasm32 では外す（crate doc の「Web（wasm32）」）。

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use fandhe_core::screens::camera_capture::{
    CameraCaptureState, CaptureFailure, CapturePhase, Thumbnail, cancel_capture, finish_capture,
    mark_capturing, thumbnail_from_rgba,
};
#[cfg(not(target_arch = "wasm32"))]
use fandhe_runtime::CompletionSender;

use crate::{Camera, CameraError, Image};

/// [`CameraError`] を `fandhe_core::screens::camera_capture::CaptureFailure` へ変換する。
/// `fandhe-core` へ内部構造を漏らさず、`Other` の場合のみ `Display` の文言を転送する
/// （security.md A09 準拠）。
fn to_capture_failure(e: CameraError) -> CaptureFailure {
    match e {
        CameraError::PermissionDenied(_) => CaptureFailure::PermissionDenied,
        CameraError::Unsupported(_) => CaptureFailure::Unsupported,
        other => CaptureFailure::Other(other.to_string()),
    }
}

/// [`Camera::capture`] を呼び、成功時は [`thumbnail_from_rgba`] で長辺 160px の実画素へ縮小する。
/// 間引きに失敗した場合（[`Image`] の寸法・バイト長が矛盾する不正データ）は
/// `CaptureFailure::Other` として扱う（契約違反があっても panic しない防御。coding-rust.md）。
pub fn capture_thumbnail(camera: &dyn Camera) -> Result<Thumbnail, CaptureFailure> {
    let image = camera.capture().map_err(to_capture_failure)?;
    thumbnail_from_rgba(image.width, image.height, &image.rgba)
        .ok_or_else(|| CaptureFailure::Other("画像データが不正です".to_string()))
}

/// `Requested` のときのみ撮影を起動する。`mark_capturing` を同期送信してから
/// 別スレッドで [`Camera::capture`] を実行し、完了時に `finish_capture` を送信する
/// （`DummyCamera::capture` 自体は同期だが、Android/iOS の実カメラが非同期コールバックのため、
/// 経路を統一する設計判断）。
///
/// 送信失敗（受信側 `ProxyApp` がドロップ済み）は `let _ =` で無視する
/// （panic を API 契約にしない、coding-rust.md 準拠）。Android の Activity 再生成時も
/// 同じ経路で無視される（モジュール doc「Activity 再生成と完了の配送（#881 の判断）」参照）。
#[cfg(not(target_arch = "wasm32"))]
fn spawn_capture(
    state: &CameraCaptureState,
    sender: &CompletionSender<CameraCaptureState>,
    camera: Arc<dyn Camera>,
) {
    if !matches!(state.phase, CapturePhase::Requested) {
        return;
    }
    let _ = sender.send(Box::new(mark_capturing));

    let sender = sender.clone();
    std::thread::spawn(move || {
        // `CameraError::Cancelled` は利用者による正常な操作（`UIImagePickerController`
        // のキャンセル等）であり、`to_capture_failure` の catch-all で `Other` に丸めて
        // `Failed` として表示すると内部識別子入りの失敗表示になってしまう。ここで先に分岐し、
        // `Capturing → Idle` へ静かに戻す。
        match camera.capture() {
            Err(CameraError::Cancelled(_)) => {
                let _ = sender.send(Box::new(cancel_capture));
            }
            outcome => {
                let result = outcome.map_err(to_capture_failure).and_then(|image| {
                    thumbnail_from_rgba(image.width, image.height, &image.rgba)
                        .ok_or_else(|| CaptureFailure::Other("画像データが不正です".to_string()))
                });
                let _ = sender.send(Box::new(move |state: &mut CameraCaptureState| {
                    finish_capture(state, result);
                }));
            }
        }
    });
}

/// 画面カタログの `effect "camera_capture"` 行から呼ばれる effect ドライバ
/// （`fn(&S, &CompletionSender<S>)`）。[`screen_camera`] が返す実装を撮影対象にする。
#[cfg(not(target_arch = "wasm32"))]
pub fn camera_capture_effect(
    state: &CameraCaptureState,
    sender: &CompletionSender<CameraCaptureState>,
) {
    spawn_capture(state, sender, screen_camera());
}

/// 画面カタログが撮る実装。Android・iOS・macOS・Windows は公開入口 [`crate::platform_camera_capture`] と同じ実カメラ、Linux は
/// 確認用の [`crate::DummyCamera`]。公開入口は Linux で `Unsupported` を返すため、格子画像の成功はこの画面の中に閉じる（#1467）。
#[cfg(not(target_arch = "wasm32"))]
fn screen_camera() -> Arc<dyn Camera> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return crate::platform_camera_capture();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    return Arc::new(crate::desktop::DesktopCamera::screen());
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )))]
    Arc::new(crate::DummyCamera {
        width: crate::DUMMY_WIDTH,
        height: crate::DUMMY_HEIGHT,
    })
}

/// 画面の `Other` に出す文言（移す前の DOM 出力の画面と同じ）。
#[cfg(any(target_arch = "wasm32", test))]
const WEB_CAPTURE_FAILED: &str = "カメラの映像を取得できませんでした";

/// Web の結果（元の寸法の [`Image`]）→ 画面の結果。縮小はネイティブと同じ [`thumbnail_from_rgba`]。権限・非対応以外の失敗は
/// 移す前と同じ固定の文言へ畳む（内部識別子を画面へ出さない）。取り消しは呼び出し側が先に `cancel_capture` へ分ける。
#[cfg(any(target_arch = "wasm32", test))]
fn web_screen_result(raw: Result<Image, CameraError>) -> Result<Thumbnail, CaptureFailure> {
    let failed = || CaptureFailure::Other(WEB_CAPTURE_FAILED.to_string());
    match raw {
        Ok(image) => thumbnail_from_rgba(image.width, image.height, &image.rgba).ok_or_else(failed),
        Err(CameraError::PermissionDenied(_)) => Err(CaptureFailure::PermissionDenied),
        Err(CameraError::Unsupported(_)) => Err(CaptureFailure::Unsupported),
        Err(_) => Err(failed()),
    }
}

/// Web の結果を画面へ書き戻す。取り消しは `Idle` へ静かに戻す（ネイティブと同じ）。
#[cfg(target_arch = "wasm32")]
fn apply_web_result(
    applier: &fandhe_platform_web::Applier<CameraCaptureState>,
    raw: Result<Image, CameraError>,
) {
    if let Err(CameraError::Cancelled(_)) = raw {
        applier.apply(cancel_capture);
        return;
    }
    let result = web_screen_result(raw);
    applier.apply(move |s| finish_capture(s, result));
}

/// マウントの破棄（`fandhe_platform_web::on_mount_release`）。そのマウントのカメラを drop して表から外す。画面へは書き戻さない。
#[cfg(target_arch = "wasm32")]
fn release_mount(mount_id: u64) {
    crate::web::discard(crate::web::Owner::Mount(mount_id));
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）から呼ばれる wasm32 版の effect（`demo.rs` が渡す。#1516）。
/// `Requested` で、そのマウントの撮影が途中でなければ `Capturing` へ進めて撮る（effect の再入で二重に始めない）。
/// 撮影は `web.rs`（画面の状態型に依存しない）、状態遷移と縮小はここが持つ（§8.1）。
#[cfg(target_arch = "wasm32")]
pub fn camera_capture_effect(
    state: &CameraCaptureState,
    applier: &fandhe_platform_web::Applier<CameraCaptureState>,
) {
    fandhe_platform_web::on_mount_release("camera-capture", release_mount);
    if !matches!(state.phase, CapturePhase::Requested) {
        return;
    }
    let owner = crate::web::Owner::Mount(applier.mount_id());
    if crate::web::is_running(owner) {
        return;
    }
    applier.apply(mark_capturing);
    let done = applier.clone();
    if let Err(e) = crate::web::start(owner, move |raw| apply_web_result(&done, raw)) {
        apply_web_result(applier, Err(e));
    }
}

/// カメラで 1 枚撮って、[`poll_camera_capture`] で受け取るための要求 id を返す（Web）。結果は元の寸法の RGBA の [`Image`]。
/// 公開入口の要求が途中なら `Err(Internal("camera busy"))`、secure context でない・`getUserMedia` が無いなら
/// `Err(Unsupported("camera"))`（どちらも結果は届かない）。許可・取り消し・期限は crate doc の「Web（wasm32）」。
/// 画面の状態型に依存しない入口で、フレームワークの外のアプリも使える。
#[cfg(target_arch = "wasm32")]
pub fn begin_camera_capture() -> Result<u64, CameraError> {
    crate::web::begin_public()
}

/// Web 以外は `Unsupported`（成功へは倒さない。Android・iOS・macOS・Windows の撮影は同期の [`crate::platform_camera_capture`] を使う）。
#[cfg(not(target_arch = "wasm32"))]
pub fn begin_camera_capture() -> Result<u64, CameraError> {
    Err(CameraError::Unsupported("camera"))
}

/// [`begin_camera_capture`] の結果を 1 度だけ取り出す。未着・他人の id・取り出し済み・0 は `None`。Web 以外は常に `None`。
pub fn poll_camera_capture(request_id: u64) -> Option<Result<Image, CameraError>> {
    #[cfg(target_arch = "wasm32")]
    return crate::web::poll_public(request_id);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        None
    }
}

/// [`begin_camera_capture`] の要求を捨てる。公開入口の現在の要求のときだけ `true`（他人の id・取り出し済み・0 は `false`）。
/// 映像を受けていればその場でカメラを止める。許可ダイアログの応答待ちなら、応答が届くまで次の begin は busy で、届いたストリームは
/// すぐ止める（ダイアログはページから閉じられない）。Web 以外は常に `false` で何もしない。
pub fn discard_camera_capture(request_id: u64) -> bool {
    #[cfg(target_arch = "wasm32")]
    return crate::web::discard_public(request_id);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = request_id;
        false
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use fandhe_runtime::{Completion, RepaintWaker};

    use super::*;
    use crate::DummyCamera;

    /// 起床を捨てるだけの waker（テストは受信側で完了を直接確かめる）。
    struct NoopWaker;
    impl RepaintWaker for NoopWaker {
        fn wake(&self) {}
        fn wake_after(&self, _delay: Duration) {}
    }

    fn sender_with_channel() -> (
        CompletionSender<CameraCaptureState>,
        Receiver<Completion<CameraCaptureState>>,
    ) {
        let (tx, rx) = channel();
        (CompletionSender::new(tx, Arc::new(NoopWaker)), rx)
    }

    /// 常に固定結果を返すモック [`Camera`]。
    struct MockCamera(Result<Image, CameraError>);

    impl Camera for MockCamera {
        fn capture(&self) -> Result<Image, CameraError> {
            self.0.clone()
        }
    }

    fn checkerboard_image(width: u32, height: u32) -> Image {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _y in 0..height {
            for x in 0..width {
                let v = if x % 2 == 0 { 255 } else { 0 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        Image {
            width,
            height,
            rgba,
        }
    }

    #[test]
    fn capture_thumbnail_success_path() {
        let camera = MockCamera(Ok(checkerboard_image(16, 8)));
        let thumb = capture_thumbnail(&camera).expect("成功する");
        assert_eq!(thumb.width, 16);
        assert_eq!(thumb.height, 8);
    }

    #[test]
    fn capture_thumbnail_maps_errors() {
        let denied = MockCamera(Err(CameraError::PermissionDenied("camera")));
        assert_eq!(
            capture_thumbnail(&denied).unwrap_err(),
            CaptureFailure::PermissionDenied
        );

        let unsupported = MockCamera(Err(CameraError::Unsupported("camera")));
        assert_eq!(
            capture_thumbnail(&unsupported).unwrap_err(),
            CaptureFailure::Unsupported
        );

        let invalid = MockCamera(Err(CameraError::InvalidImageSize(0, 0)));
        assert!(matches!(
            capture_thumbnail(&invalid).unwrap_err(),
            CaptureFailure::Other(_)
        ));
    }

    /// Web の結果の画面への写像: 縮小して元の寸法を保ち、権限・非対応は分け、それ以外は移す前の固定の文言。
    #[test]
    fn web_screen_result_maps_like_before_the_move() {
        let thumb = web_screen_result(Ok(checkerboard_image(640, 480))).expect("成功する");
        assert_eq!((thumb.width, thumb.height), (640, 480));
        assert!(thumb.pixels.width() <= 160 && thumb.pixels.height() <= 160);
        assert_eq!(
            web_screen_result(Err(CameraError::PermissionDenied("camera"))),
            Err(CaptureFailure::PermissionDenied)
        );
        assert_eq!(
            web_screen_result(Err(CameraError::Unsupported("camera"))),
            Err(CaptureFailure::Unsupported)
        );
        let failed = Err(CaptureFailure::Other(WEB_CAPTURE_FAILED.to_string()));
        for e in [
            CameraError::Internal("camera"),
            CameraError::Internal("camera busy"),
            CameraError::InvalidImageSize(0, 0),
        ] {
            assert_eq!(web_screen_result(Err(e)), failed);
        }
        // 寸法と長さが合わない画像も成功にしない。
        let broken = Image {
            width: 4,
            height: 4,
            rgba: vec![0; 3],
        };
        assert_eq!(web_screen_result(Ok(broken)), failed);
    }

    /// Web 以外の公開入口は成功へ倒さない。
    #[test]
    fn public_entry_is_unsupported_off_web() {
        assert!(matches!(
            begin_camera_capture(),
            Err(CameraError::Unsupported("camera"))
        ));
        for id in [0, 1, u64::MAX] {
            assert!(poll_camera_capture(id).is_none());
            assert!(!discard_camera_capture(id));
        }
    }

    /// 実カメラの無いデスクトップの画面カタログは公開入口が `Unsupported` でも確認用のダミーで撮れること（#1467）。
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )))]
    #[test]
    fn desktop_screen_still_captures_dummy() {
        assert!(matches!(
            drive(screen_camera()).phase,
            CapturePhase::Captured(_)
        ));
    }

    #[test]
    fn spawn_capture_ignores_non_requested_state() {
        let (sender, rx) = sender_with_channel();
        let state = CameraCaptureState::default(); // Idle
        spawn_capture(
            &state,
            &sender,
            Arc::new(DummyCamera {
                width: 4,
                height: 4,
            }),
        );
        assert!(rx.try_recv().is_err(), "Idle 状態では起動要求を送らない");
    }

    /// `Requested` から始めて `mark_capturing` と終端の完了を順に受け、適用後の状態を返す。
    fn drive(camera: Arc<dyn Camera>) -> CameraCaptureState {
        let (sender, rx) = sender_with_channel();
        let state = CameraCaptureState {
            phase: CapturePhase::Requested,
        };
        spawn_capture(&state, &sender, camera);

        let mut applied = CameraCaptureState {
            phase: CapturePhase::Requested,
        };
        let mark = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("mark_capturing 完了を受信する");
        mark(&mut applied);
        assert_eq!(applied.phase, CapturePhase::Capturing);

        let finish = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("終端の完了を受信する");
        finish(&mut applied);
        applied
    }

    #[test]
    fn spawn_capture_drives_requested_to_captured_via_dummy_camera() {
        let applied = drive(Arc::new(DummyCamera {
            width: 4,
            height: 4,
        }));
        assert!(matches!(applied.phase, CapturePhase::Captured(_)));
    }

    #[test]
    fn spawn_capture_drives_requested_to_failed_on_permission_denied() {
        let applied = drive(Arc::new(MockCamera(Err(CameraError::PermissionDenied(
            "camera",
        )))));
        assert_eq!(
            applied.phase,
            CapturePhase::Failed(CaptureFailure::PermissionDenied)
        );
    }

    /// キャンセルは `Failed` ではなく `Idle` へ戻る
    /// （`CaptureFailure::Other` 経由で内部識別子 "camera" が表示されないことの回帰防止）。
    #[test]
    fn spawn_capture_drives_requested_to_idle_on_cancel() {
        let applied = drive(Arc::new(MockCamera(Err(CameraError::Cancelled("camera")))));
        assert_eq!(applied.phase, CapturePhase::Idle);
    }
}

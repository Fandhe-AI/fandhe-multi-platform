//! カメラ撮影（camera-capture）の機能 crate（REQ-21 / TASK-21.3、Issue #1170）。
//!
//! 契約（[`Camera`]・[`Image`]・[`CameraError`]・[`DummyCamera`]）、OS 別の実装（Android: JNI 経由で
//! `CameraCaptureHelper`、iOS: `ios/fandhe_ios_camera.m`、macOS: `macos.rs`、Windows: `windows.rs`、それ以外: 非対応）、画面の状態機械
//! （`fandhe_core::screens::camera_capture`）へ橋渡しする effect ドライバ（`driver`:
//! [`camera_capture_effect`]。画面の状態型を参照してよいのは `driver` だけ）、機能宣言（`Cargo.toml` の `[package.metadata.fandhe]`）を 1 つに集める。
//!
//! 依存方向は本 crate → `fandhe-core` / `fandhe-runtime` / `fandhe-platform-*` の一方向で、
//! egui・`fandhe-device` には依存しない。呼び出し元は画面カタログ
//! （`fandhe-gallery` の `screens/registry.rs` の `effect "camera_capture"` 行）で、
//! `ProxyApp::update` のフレーム末尾から毎フレーム [`camera_capture_effect`] が呼ばれる。
//! 画面の状態機械は `fandhe-web-dom` も使うため `fandhe-core` に残している
//! （`docs/architecture/consumer-app-structure.md` §8）。
//!
//! # Web（wasm32）
//!
//! Web の実装は `web.rs`（#1516 で `fandhe-web-dom` から移した）。`getUserMedia`（許可ダイアログを含む）・`play()`・フレーム待ちは
//! どれも非同期で、[`Camera::capture`] の同期の戻り値では返せない。同期の [`platform_camera_capture`] は wasm32 でも
//! `UnsupportedCamera` のまま（[`DummyCamera`] の格子画像を成功にしない、#1456）。
//!
//! - 入口: [`begin_camera_capture`] / [`poll_camera_capture`] / [`discard_camera_capture`]（`fandhe-cap-on-device-llm` と同じ形）。
//!   wasm32 以外は begin が `Err(Unsupported("camera"))`・poll が `None`・discard が `false`（Android・iOS・macOS・Windows は同期の [`platform_camera_capture`] を使う）
//! - begin: 公開入口の要求が途中 → `Err(Internal("camera busy"))`。secure context でない・`getUserMedia` が無い →
//!   `Err(Unsupported("camera"))`。どちらも結果は届かない。`fandhe_platform_web` のカメラの土台で、`video: true` を begin の中で
//!   同期に開いてから要求 id を返す
//! - 結果（poll で 1 度だけ）: 映像が読めたら、その時点のフレームを元の寸法のまま RGBA で読んで `Ok(Image)`。寸法は [`DummyCamera`] と
//!   同じ検査（0・`width * height * 4` のあふれ・`MAX_IMAGE_BYTES` 超）を `<canvas>` に描く前に通し、外れたら
//!   `Err(InvalidImageSize(w, h))`。読んだ長さが合わなければ `Err(Internal("camera"))`。縮小は呼び出し側に任せる（ネイティブの
//!   公開入口と同じ）。結果を置いたら `fandhe_runtime::request_repaint()` で次フレームを起こす
//! - 失敗の写像（土台の分類から）: 許可なし → `PermissionDenied("camera")`、カメラなし・非対応 → `Unsupported("camera")`、使用中・
//!   それ以外・`play()` の失敗・フレーム待ちの期限切れ → `Internal("camera")`（画面では移す前と同じ `CaptureFailure::Other` の文言）
//! - 取り消し: `pagehide` と、映像を受け始めた後の `document.hidden` → `Err(Cancelled("camera"))`（画面の `cancel_capture` と同じ扱い）。
//!   許可ダイアログの応答待ちの間の hidden では取り消さない（モバイル Chromium はダイアログの表示中に hidden になるため）
//! - 期限: 映像の準備（`play()` と最初のフレーム）の待ちだけに 5 秒を張る。許可ダイアログの応答待ちには張らない。
//!   `Instant::now()`・`SystemTime::now()` は使わない（wasm32 で panic する）
//! - discard: 記録を捨てる。映像を受けていればその場でカメラを drop する。許可ダイアログはページから閉じられないため、応答が届くまでは
//!   次の begin を busy にし、届いたストリームはすぐ止める（mic-record と同じ。#1509）
//! - 公開入口は自分だけの `RequestSlot` を持ち、画面（DOM 出力。マウントごと）と共有しない（ストリームは要求ごとに
//!   独立していて、片方の解放が他方を壊さないため。#1512 の例外と同じ）。RGBA は poll で渡すまでの間だけ記録に持つ
//! - DOM 出力の画面は、同名の wasm32 版 `driver::camera_capture_effect`（`fandhe_platform_web::Applier` を受け取る）。元の寸法の
//!   `Image` をネイティブと同じ `thumbnail_from_rgba` で縮小し、文言・三値は移す前と同じ。マウントの破棄は `on_mount_release` で
//!   そのマウントのカメラを drop して表から外す
//! - ネイティブ版の effect（`std::thread::spawn` で撮る）は wasm32 では外す。画素・デバイス名・例外の `message` はログへ出さない
//!
//! # Activity 再生成と完了の配送（#881 の判断）
//!
//! `driver::spawn_capture` のワーカースレッドは要求元の `ProxyApp` が持つ `CompletionSender` を clone
//! して持ち出す（push 型）。Android で Activity が再生成される（`configChanges` で止められない
//! 再生成。回転や uiMode / locale は抑止済み）と `ProxyApp` ごと作り直されるため、持ち出し済み
//! sender は旧チャンネルを指したまま実送信は `let _ =` で無視される。
//!
//! 同型の課題を pull 型で解消した機能（ファイル選択、#871）もあるが、camera は push 型を維持する。
//! 理由: Java `CameraCaptureHelper` の復元処理は `pendingCaptureRequestId` を復元し、即座に
//! `nativeOnCameraResult(id, …, 7)` を送って撮影を中断決着させる。これにより新 `ProxyApp` の
//! 画面は常に `CapturePhase::Idle` から始まり、`finish_capture` は `Capturing` 以外の phase を
//! 無視するため、旧 sender への送信が届いても no-op で実害は無い。pull 型へ寄せて中断センチネル
//! （status 7 相当）まで復元させると、再生成直後の画面に「失敗しました」を出す改悪になる。

// unsafe は Android の JNI エクスポート 1 関数と iOS・macOS の FFI に限る（それぞれ `# Safety` /
// `// SAFETY:` を付ける）。それ以外のターゲットでは使えないようにする（coding-rust.md）。
#![cfg_attr(
    not(any(target_os = "android", target_os = "ios", target_os = "macos")),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(target_os = "android", target_os = "ios", target_os = "macos"),
    deny(unsafe_code)
)]

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod desktop;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(any(target_os = "android", test))]
mod mailbox;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(any(target_os = "windows", test))]
mod windows;

use std::sync::Arc;

/// 画面の状態型（`fandhe_core::screens`）とつなぐ effect ドライバ。カタログ（`fandhe-gallery`）が使い、
/// 入口 crate `fandhe` からは再公開しない（consumer-app-structure.md §8.1）。
pub mod driver;
pub use driver::{begin_camera_capture, discard_camera_capture, poll_camera_capture};
// OS 実装（`apple.rs` 等）が crate 直下の名前で使うドライバ内の共有の状態・関数。
#[allow(unused_imports)]
pub(crate) use driver::*;

/// 画像 1 枚あたりの RGBA バイト数上限（メモリ枯渇防止・オーバーフロー対策、security.md A05）。
/// Java 側 `CameraCaptureHelper.MAX_IMAGE_BYTES` と同値（片側を正にして手で合わせている既存の複製）。
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// `width` x `height` の RGBA のバイト数。0・`width * height * 4` のあふれ・[`MAX_IMAGE_BYTES`] 超は
/// [`CameraError::InvalidImageSize`]（[`DummyCamera`] と Web の実装が確保の前に通す）。
fn checked_rgba_len(width: u32, height: u32) -> Result<usize, CameraError> {
    // 0 だと積が 0 になり上限の検査を素通りする（0 x 大きな高さでループが u32::MAX 回近く回りかねない）。
    // u32 のままの積はあふれうる（65536 x 65536 は release で確保量が暴走し、debug では panic する）。
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|&len| len > 0 && len <= MAX_IMAGE_BYTES)
        .ok_or(CameraError::InvalidImageSize(width, height))
}

/// Linux の画面カタログが撮る [`DummyCamera`] の撮影サイズ（`driver` の effect が使う。公開入口は使わない）。
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32"
)))]
pub(crate) const DUMMY_WIDTH: u32 = 160;
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32"
)))]
pub(crate) const DUMMY_HEIGHT: u32 = 120;

/// 撮影結果の画像。`rgba.len()` は常に `width * height * 4`（RGBA・行優先・パディングなし）。
#[derive(Debug, Clone)]
pub struct Image {
    /// 画像の幅（ピクセル）。
    pub width: u32,
    /// 画像の高さ（ピクセル）。
    pub height: u32,
    /// RGBA・行優先・パディングなしの生バイト列（長さは `width * height * 4`）。
    pub rgba: Vec<u8>,
}

/// 撮影の失敗。文言は移行前の共通エラー型（`DeviceError`、#1194 で撤去）の同名バリアントと同じにしてあり、
/// `CaptureFailure::Other` に出る表示を移行前から変えない。第 1 引数は内部識別子のみ
/// （端末固有情報は含めない、security.md A09）。
#[derive(Debug, Clone, thiserror::Error)]
pub enum CameraError {
    /// 端末側の権限設定でアクセスが拒否された。
    #[error("権限が拒否されました: {0}")]
    PermissionDenied(&'static str),
    /// 現在のプラットフォーム・端末では提供できない（カメラ非搭載・カメラアプリなし等）。
    #[error("このプラットフォームでは未対応です: {0}")]
    Unsupported(&'static str),
    /// 利用者が撮影 UI を能動的にキャンセルした（正常系）。
    #[error("操作がキャンセルされました: {0}")]
    Cancelled(&'static str),
    /// 画像サイズが許容範囲外（0 または上限超過、`width * height * 4` のオーバーフロー）。
    #[error("画像サイズが不正または大きすぎます: {0}x{1}")]
    InvalidImageSize(u32, u32),
    /// 機能自体は使えるが、今回の呼び出しが一時的な内部要因で失敗した。
    /// `Unsupported`（機種として非対応）と区別する。
    #[error("内部エラーが発生しました: {0}")]
    Internal(&'static str),
}

/// 撮影の契約。実装はスレッド間で共有されうる。
pub trait Camera: Send + Sync {
    /// 1 枚撮影して [`Image`] を返す。サイズが `MAX_IMAGE_BYTES` を超える、または
    /// `width * height` がオーバーフローする場合は [`CameraError::InvalidImageSize`]
    /// を返す（前提条件なし・失敗は回復可能なエラーとして返す契約）。
    fn capture(&self) -> Result<Image, CameraError>;
}

/// 固定の格子パターン RGBA を返すダミー実装（実カメラの無い環境での画面の動作確認用）。Linux の画面カタログの effect が使う。
/// [`platform_camera_capture`] はこれを返さない（格子画像を撮影の成功として利用者のアプリへ届けない、#1467）。
pub struct DummyCamera {
    /// 撮影する画像の幅（ピクセル）。
    pub width: u32,
    /// 撮影する画像の高さ（ピクセル）。
    pub height: u32,
}

impl Camera for DummyCamera {
    fn capture(&self) -> Result<Image, CameraError> {
        let byte_len = checked_rgba_len(self.width, self.height)?;
        let mut rgba = Vec::with_capacity(byte_len);
        for y in 0..self.height {
            for x in 0..self.width {
                // 8px 格子の市松模様（実カメラでないことが見て分かるダミー画像）。
                let on = ((x / 8) + (y / 8)) % 2 == 0;
                let v = if on { 220 } else { 40 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        Ok(Image {
            width: self.width,
            height: self.height,
            rgba,
        })
    }
}

/// 常に非対応を返す実装（wasm32・Linux の [`platform_camera_capture`] が返す）。
/// [`DummyCamera`] の格子画像を撮影の成功として返さない。Web は同期の [`Camera::capture`] では返せないためこれを返し、
/// begin / poll / discard を使う（crate doc の「Web（wasm32）」）。Linux は実カメラの実装を持たない。
#[cfg(any(
    not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )),
    test
))]
struct UnsupportedCamera;

#[cfg(any(
    not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )),
    test
))]
impl Camera for UnsupportedCamera {
    fn capture(&self) -> Result<Image, CameraError> {
        Err(CameraError::Unsupported("camera"))
    }
}

/// 実行対象プラットフォームに応じたカメラ実装を返す。Android・iOS・macOS・Windows は実カメラ、それ以外（wasm32・Linux）は
/// 常に [`CameraError::Unsupported`] を返す実装（[`DummyCamera`] の格子画像を成功として返さない、#1456・#1467）。
/// 状態型に依存しない入口（consumer-app-structure.md §8.2）。フレームワークの外のアプリも、自分の状態型の effect から使える。
/// 画面カタログの effect（`driver`）は、実カメラのある OS では同じカメラを、Linux では確認用の [`DummyCamera`] を撮る。
pub fn platform_camera_capture() -> Arc<dyn Camera> {
    #[cfg(target_os = "android")]
    {
        Arc::new(android::AndroidCamera::new())
    }
    #[cfg(target_os = "ios")]
    {
        Arc::new(ios::IosCamera)
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        Arc::new(desktop::DesktopCamera::public())
    }
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )))]
    {
        Arc::new(UnsupportedCamera)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_camera_never_returns_image() {
        assert!(matches!(
            UnsupportedCamera.capture(),
            Err(CameraError::Unsupported("camera"))
        ));
    }

    /// 実カメラの無い OS の dispatch が [`DummyCamera`]（格子画像の嘘の成功）へ落ちないこと（#1456・#1467）。
    /// wasm32 のテストは CI で走らないため、wasm32 を含む分岐の cfg を本ファイルの source で確かめる。
    #[test]
    fn dispatch_without_camera_returns_unsupported() {
        let src = include_str!("lib.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        let needle = concat!("Arc::new(", "UnsupportedCamera)");
        let at = src
            .find(needle)
            .expect("実カメラの無い OS の dispatch が無い");
        let (_, cfg) = src[..at].rsplit_once("#[cfg(").expect("cfg が無い");
        // 改行と字下げは整形で変わる。
        let cfg: String = cfg.split_whitespace().collect();
        assert!(
            cfg.starts_with(
                "not(any(target_os=\"android\",target_os=\"ios\",target_os=\"macos\",target_os=\"windows\")))]"
            ),
            "{cfg}"
        );
    }

    /// 実カメラの無いデスクトップの公開入口が撮影の成功を返さないこと（#1467。画面カタログの確認用のダミーは effect の中だけ）。
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows"
    )))]
    #[test]
    fn desktop_public_entry_returns_unsupported() {
        assert!(matches!(
            platform_camera_capture().capture(),
            Err(CameraError::Unsupported("camera"))
        ));
    }

    #[test]
    fn dummy_rgba_length_matches_dimensions() {
        let camera = DummyCamera {
            width: 4,
            height: 3,
        };
        let image = camera.capture().expect("capture は成功する");
        assert_eq!(image.rgba.len(), 4 * 3 * 4);
    }

    #[test]
    fn dummy_oversized_dimensions_return_error_instead_of_overflow() {
        // 65536 x 65536 は u32 乗算がオーバーフローする組み合わせ（回帰テスト）。
        let camera = DummyCamera {
            width: 65536,
            height: 65536,
        };
        assert!(matches!(
            camera.capture(),
            Err(CameraError::InvalidImageSize(65536, 65536))
        ));
    }

    #[test]
    fn dummy_zero_width_or_height_returns_error_instead_of_empty_image() {
        let zero_width = DummyCamera {
            width: 0,
            height: 1,
        };
        assert!(matches!(
            zero_width.capture(),
            Err(CameraError::InvalidImageSize(0, 1))
        ));
        let zero_height = DummyCamera {
            width: 1,
            height: 0,
        };
        assert!(matches!(
            zero_height.capture(),
            Err(CameraError::InvalidImageSize(1, 0))
        ));
    }

    #[test]
    fn error_messages_match_device_error() {
        // `CaptureFailure::Other` に出る文言を移行前（fandhe-device）から変えない。
        assert_eq!(
            CameraError::InvalidImageSize(1, 2).to_string(),
            "画像サイズが不正または大きすぎます: 1x2"
        );
        assert_eq!(
            CameraError::Internal("camera bridge").to_string(),
            "内部エラーが発生しました: camera bridge"
        );
    }
}

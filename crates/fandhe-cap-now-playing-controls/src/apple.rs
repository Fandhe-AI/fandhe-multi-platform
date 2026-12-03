//! macOS・iOS 共用のロック画面・OS のメディア操作実装（Issue #381、親 #98、契約は `crate::contract`）。
//! 本 crate の `driver::platform_now_playing` の macOS・iOS 経路（`ios`）から呼ばれる。
//! `apple/fandhe_apple_now_playing.m`（MediaPlayer の `MPNowPlayingInfoCenter` / `MPRemoteCommandCenter`、
//! `build.rs` の macOS・iOS 分岐がコンパイル）を C ABI で呼ぶ薄いラッパー。曲名は
//! `crate::contract::DEMO_TITLE` を長さ付き UTF-8 の引数で渡し、`.m` が同期でコピーする
//! （SSOT を 1 か所にし、ポインタを保持させない）。
//!
//! OS からの操作は `.m` の handler が [`fandhe_rust_now_playing_command`] を呼び、
//! 今の受け口へ置くだけ（画面の状態には触れない、契約表 11）。受け口が無ければ拒否を OS へ返す。
//! `publish` の失敗は OS の表示を変える前に返るので、前の番号の表示は残る。
//!
//! 結果は `.m` の戻りコードを [`result_from_code`] で固定の種別へ写す。Apple は表示の確定が返らないので
//! `Ok` は「OS へ渡した」までを意味する。`unsafe` は extern 呼び出しと `#[no_mangle]` の受け口に閉じ、
//! 曲名・位置・OS の生エラーはログに出さない。iOS（#382）は handler が結果を共有状態へ入れた直後に
//! `fandhe_runtime::request_repaint` で次フレームを起こす（入力が無いと egui が止まる。契約表 4）。

#[cfg(any(target_os = "macos", target_os = "ios"))]
use std::sync::Arc;

#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::contract::NowPlaying;
use crate::contract::OsMediaCommand;
use crate::error::NowPlayingControlsError;

/// `.m` が呼ぶ `fandhe_apple_media_playback_snapshot` は `fandhe-cap-media-playback` の静的ライブラリが定義する。
/// 依存 crate を実際に参照して、最終成果物のリンク対象から外れないようにする（macOS・iOS の `.m` 間の記号参照）。
#[cfg(any(target_os = "macos", target_os = "ios"))]
const _: fn() -> Arc<dyn fandhe_cap_media_playback::MediaPlayback> =
    fandhe_cap_media_playback::platform_media_playback;

/// 現在の OS 向け実装を返す。
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn implementation() -> Arc<dyn NowPlaying> {
    Arc::new(AppleNowPlaying)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
struct AppleNowPlaying;

/// `.m` の戻りコードを契約へ写す純関数。OS の生値は見ず固定の種別へ畳む。
fn result_from_code(code: i32) -> Result<(), NowPlayingControlsError> {
    match code {
        0 => Ok(()),
        2 => Err(NowPlayingControlsError::InvalidInput),
        _ => Err(NowPlayingControlsError::Internal),
    }
}

/// `.m` から届く操作コード（1 = Play、2 = Pause、3 = Toggle）。未知のコードは `None`（成功にしない）。
fn command_from_code(code: i32) -> Option<OsMediaCommand> {
    match code {
        1 => Some(OsMediaCommand::Play),
        2 => Some(OsMediaCommand::Pause),
        3 => Some(OsMediaCommand::Toggle),
        _ => None,
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod imp {
    use super::*;
    use crate::contract::{DEMO_TITLE, NowPlayingInfo, SharedOsCommand};
    use crate::router::ROUTER;

    // SAFETY: `apple/fandhe_apple_now_playing.m` が定義する C ABI（`build.rs` がコンパイルし
    // MediaPlayer をリンク）。契約は `.m` 冒頭コメントに集約する。
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn fandhe_apple_now_playing_publish(
            title: *const u8,
            len: usize,
            playing: i32,
            pos_ms: i64,
            dur_ms: i64,
        ) -> i32;
        fn fandhe_apple_now_playing_clear();
        fn fandhe_apple_now_playing_shutdown();
    }

    /// 未取得は負（`.m` が項目を入れない）。
    fn ms_or_unknown(v: Option<u64>) -> i64 {
        v.and_then(|v| i64::try_from(v).ok()).unwrap_or(-1)
    }

    impl AppleNowPlaying {
        fn os_publish(&self, info: NowPlayingInfo) -> Result<(), NowPlayingControlsError> {
            let title = DEMO_TITLE.as_bytes();
            // SAFETY: `title` はこの呼び出しの間だけ有効な長さ付きバッファで、`.m` は同期でコピーし
            // ポインタを保持しない。その他は値渡し。
            #[allow(unsafe_code)]
            let code = unsafe {
                fandhe_apple_now_playing_publish(
                    title.as_ptr(),
                    title.len(),
                    i32::from(info.playing),
                    ms_or_unknown(info.position_ms),
                    ms_or_unknown(info.duration_ms),
                )
            };
            result_from_code(code)
        }

        fn os_clear(&self) {
            // SAFETY: 引数なしの冪等な後片付け。
            #[allow(unsafe_code)]
            unsafe {
                fandhe_apple_now_playing_clear()
            }
        }

        fn os_shutdown(&self) {
            // SAFETY: 引数なしの冪等な後片付け。
            #[allow(unsafe_code)]
            unsafe {
                fandhe_apple_now_playing_shutdown()
            }
        }
    }

    impl NowPlaying for AppleNowPlaying {
        fn publish(
            &self,
            info: NowPlayingInfo,
            commands: &SharedOsCommand,
        ) -> Result<u64, NowPlayingControlsError> {
            ROUTER.publish(commands, || self.os_publish(info).map(|()| 0))
        }
        fn clear_if(&self, number: u64) {
            ROUTER.clear(Some(number), || self.os_clear());
        }
        fn clear(&self) {
            ROUTER.clear(None, || self.os_clear());
        }
        fn shutdown(&self) {
            ROUTER.clear(None, || self.os_shutdown());
        }
    }

    /// `.m` の handler から OS のスレッドで呼ばれる受け口。受け付けたら非 0、拒否（未知のコード・
    /// 受付停止中）は 0。panic しない。
    #[allow(unsafe_code)]
    #[unsafe(no_mangle)]
    pub extern "C" fn fandhe_rust_now_playing_command(code: i32) -> i32 {
        let accepted = match command_from_code(code) {
            Some(cmd) => i32::from(ROUTER.push(0, cmd)),
            None => 0,
        };
        #[cfg(target_os = "ios")]
        fandhe_runtime::request_repaint();
        accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_codes_map_without_false_success() {
        assert!(result_from_code(0).is_ok());
        assert!(matches!(
            result_from_code(2),
            Err(NowPlayingControlsError::InvalidInput)
        ));
        for code in [1, 3, 4, -1, 99] {
            assert!(matches!(
                result_from_code(code),
                Err(NowPlayingControlsError::Internal)
            ));
        }
    }

    #[test]
    fn command_codes_map_and_unknown_is_rejected() {
        assert_eq!(command_from_code(1), Some(OsMediaCommand::Play));
        assert_eq!(command_from_code(2), Some(OsMediaCommand::Pause));
        assert_eq!(command_from_code(3), Some(OsMediaCommand::Toggle));
        for code in [0, 4, -1, i32::MAX] {
            assert_eq!(command_from_code(code), None);
        }
    }
}

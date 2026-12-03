//! Android 向けロック画面・OS のメディア操作実装（Issue #383、親 #98）。
//! 本 crate の `driver::platform_now_playing` の Android 経路から呼ばれ、契約は
//! `crate::contract`。Java 側の SSOT は `NowPlayingHelper`（コード表・UI スレッドへの
//! 橋渡し・`MediaSession` と通知）で、egui スレッドから static の `publish` /
//! `clear`（第 1 引数は Activity）を JNI で同期呼び出しする。
//!
//! OS からの再生・一時停止は `NowPlayingHelper.nativeOnNowPlayingCommand` で届き、
//! 今の受け口へ置くだけにして、続けて `request_repaint` で次フレームを起こす（Android は 250ms ポーリングを使わない）。
//! メディアキーのトグルは `MediaSession` の既定処理が Play / Pause に振り分けるため `Toggle` は来ない。
//!
//! 同期呼び出し: 待ちは Java 側で最長 1 秒。期限切れは `Internal`（未開始なら UI 側は何も変えない）。
//! `Unsupported` / `PermissionDenied` は返さない（API 21+ の機能で minSdk は 24、権限不要）。
//!
//! Activity 再生成: Java の `onDestroy` が session を解放して知らせ、新インスタンスの
//! `reset_pending_tracking` が `clear` する。旧インスタンスの操作は新しい再生に効かない。
//!
//! 番号と受け口は `router.rs` が持つ。Java の session id は番号ではなく OS への登録の id として渡し、
//! 別の session の操作と、失った session を見分ける。
//!
//! 守る範囲: 1 プロセス内の操作順、取り下げ後の古い操作で再開しないこと、嘘の成功の禁止、
//! session と通知の解放。守らない範囲: 通知を消した後の再表示、通知を切った端末でのシェード表示、
//! API 24〜32 の通知ボタン、背景中の操作、UI スレッドが塞がっている間の取り下げの遅れ、複数プロセス。
//!
//! no-op スタブは置かない: Java の native は Rust の `publish` で session を作った後でしか呼ばれない。

use std::sync::Arc;

use crate::contract::{NowPlaying, OsMediaCommand};
#[cfg(target_os = "android")]
use crate::{error::NowPlayingControlsError, router::ROUTER};

/// 操作コード（SSOT は Java 側 `NowPlayingHelper.CMD_*`）。
const CMD_PLAY: i32 = 0;
const CMD_PAUSE: i32 = 1;

/// 操作コードを契約の操作へ写す純関数。未知の値は捨てる。
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn decode_command(code: i32) -> Option<OsMediaCommand> {
    match code {
        CMD_PLAY => Some(OsMediaCommand::Play),
        CMD_PAUSE => Some(OsMediaCommand::Pause),
        _ => None,
    }
}

/// 位置・長さを JNI の `long` へ。未取得と `i64` の溢れは `-1`（値域の検証は
/// `NowPlayingInfo::new` が変換前に済ませている）。
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn to_jni_ms(v: Option<u64>) -> i64 {
    v.and_then(|x| i64::try_from(x).ok()).unwrap_or(-1)
}

#[cfg(target_os = "android")]
struct AndroidNowPlaying;

/// `NowPlayingHelper.publish(Activity, String, boolean, long, long)`（`Some`）または
/// `clear(Activity)`（`None`）を JNI の static 呼び出しで行う。`publish` の戻りは session id（負は失敗）、`clear` は 0。
/// `None` は呼び出し失敗。`unsafe` は共通層 `fandhe_platform_android::with_activity_class` に閉じている。
#[cfg(target_os = "android")]
fn call_activity(publish: Option<(bool, i64, i64)>) -> Option<i64> {
    use fandhe_platform_android::JniCallFailed;
    let app = fandhe_platform_android::android_app()?;
    fandhe_platform_android::with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.NowPlayingHelper"),
        |env, activity, class| -> Result<i64, JniCallFailed> {
            match publish {
                Some((playing, position, duration)) => {
                    let title = env.new_string(crate::contract::DEMO_TITLE)?;
                    Ok(env
                        .call_static_method(
                            class,
                            jni::jni_str!("publish"),
                            jni::jni_sig!((android.app.Activity, java.lang.String, boolean, long, long) -> long),
                            &[
                                jni::objects::JValue::Object(activity),
                                jni::objects::JValue::Object(&title),
                                jni::objects::JValue::Bool(playing),
                                jni::objects::JValue::Long(position),
                                jni::objects::JValue::Long(duration),
                            ],
                        )?
                        .j()?)
                }
                None => {
                    env.call_static_method(
                        class,
                        jni::jni_str!("clear"),
                        jni::jni_sig!((android.app.Activity) -> ()),
                        &[jni::objects::JValue::Object(activity)],
                    )?;
                    Ok(0)
                }
            }
        },
    )
    .ok()
}

/// 取り下げの失敗は無視する（Java 側は Activity 破棄時に自分で解放する）。
#[cfg(target_os = "android")]
fn os_clear() {
    let _ = call_activity(None);
}

#[cfg(target_os = "android")]
impl NowPlaying for AndroidNowPlaying {
    fn publish(
        &self,
        info: crate::contract::NowPlayingInfo,
        commands: &crate::contract::SharedOsCommand,
    ) -> Result<u64, NowPlayingControlsError> {
        let mut lost = false;
        let result = ROUTER.publish(commands, || {
            match call_activity(Some((
                info.playing,
                to_jni_ms(info.position_ms),
                to_jni_ms(info.duration_ms),
            ))) {
                Some(id) if id > 0 => Ok(id),
                // Java は失敗すると前の表示も解放する。JNI の失敗では残りうるので、ここでも取り下げる。
                _ => {
                    os_clear();
                    lost = ROUTER.lose(None);
                    Err(NowPlayingControlsError::Internal)
                }
            }
        });
        if lost {
            fandhe_runtime::request_repaint();
        }
        result
    }

    fn clear_if(&self, number: u64) {
        ROUTER.clear(Some(number), os_clear);
    }

    fn clear(&self) {
        ROUTER.clear(None, os_clear);
    }

    fn shutdown(&self) {
        self.clear();
    }
}

/// 現在の OS 向け実装を返す。
#[cfg(target_os = "android")]
pub(crate) fn implementation() -> Arc<dyn NowPlaying> {
    Arc::new(AndroidNowPlaying)
}

/// `lib.rs` の `cfg(any(target_os = "android", test))` でホストのテストビルドにも載るための形。
/// dispatch は Android でしか呼ばない。非対応を返し、成功へは倒さない。
#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(crate) fn implementation() -> Arc<dyn NowPlaying> {
    Arc::new(crate::contract::UnsupportedNowPlaying)
}

/// `NowPlayingHelper.nativeOnNowPlayingCommand`（Java 側）から呼ばれる JNI エクスポート。
/// 操作を受け口へ置くだけで、画面への反映は driver が毎フレーム行う。値はログへ出さない。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`#[no_mangle]` は JNI 命名規約上の固定
/// シンボル名で、本クレートは cdylib として 1 つの Android 実行単位にのみリンクされる
/// ため他シンボルと衝突しない（既存の JNI エクスポートと同じ根拠）。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_NowPlayingHelper_nativeOnNowPlayingCommand<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    code: jni::sys::jint,
    session_id: jni::sys::jlong,
) {
    let Some(cmd) = decode_command(code) else {
        return;
    };
    if ROUTER.push(session_id, cmd) {
        // 入力が無いと egui が描画せず操作が画面へ届かないため次フレームを起こす。
        fandhe_runtime::request_repaint();
    }
}

/// `NowPlayingHelper.nativeOnNowPlayingFailed`（Java 側）から呼ばれる JNI エクスポート。publish 成功後の
/// onPause / onResume / onDestroy で session を失ったとき、その表示の番号を終えて受け口に
/// 残す（画面は次フレームで `Failed` になる）。根拠は上の JNI エクスポートと同じ。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`#[no_mangle]` の根拠は上と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_NowPlayingHelper_nativeOnNowPlayingFailed<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    session_id: jni::sys::jlong,
) {
    if ROUTER.lose(Some(session_id)) {
        fandhe_runtime::request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_command_maps_known_codes_only() {
        assert_eq!(decode_command(0), Some(OsMediaCommand::Play));
        assert_eq!(decode_command(1), Some(OsMediaCommand::Pause));
        assert_eq!(decode_command(2), None);
        assert_eq!(decode_command(-1), None);
    }

    #[test]
    fn to_jni_ms_uses_minus_one_for_missing_or_overflow() {
        assert_eq!(to_jni_ms(None), -1);
        assert_eq!(to_jni_ms(Some(5)), 5);
        assert_eq!(to_jni_ms(Some(u64::MAX)), -1);
    }
}

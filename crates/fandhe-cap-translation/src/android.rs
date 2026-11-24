//! Android 向け端末内翻訳（Issue #537、親 #115）。`crate::driver` の dispatch の
//! Android 経路から呼ばれ、`android.view.translation`（API 31 以上）で固定文を 1 回訳す。
//! Java 側は `TranslationHelper`（状態確認・Translator の生成と破棄・取り消し）。
//!
//! 流れ: `TextTranslator::translate`（ドライバのワーカースレッド）→ [`RequestSlot::begin`] で
//! id 採番 → JNI `TranslationHelper.request(activity, id, text, source, target)` → Java が結果コードと
//! 訳文を `nativeOnTranslationResult` で返す → [`decode`] で契約の失敗種別へ写像 → ワーカーが
//! 周期的に slot を見て受け取る。期限は引数 `remaining`（ドライバが 30 秒を渡す）だけで、
//! 切れたら `cancelTranslation(id)` で OS 側の翻訳を止めて `Internal(TIMEOUT)`。
//!
//! 写像（SSOT は `crate::contract`）: API 31 未満・翻訳サービスなしは `Unsupported`、
//! 言語の組が非対応は `LANGUAGE_UNSUPPORTED`、言語パック未導入・取得中は `NOT_INSTALLED`
//! （ダウンロードは始めない）、中断・OS の失敗は `Internal("translation")`、空の訳文は
//! ドライバの `check_result` が `EMPTY` にする。
//!
//! ライフサイクル: Activity 再生成（`onDestroy`）で保留中の要求を Java が中断扱いで確定し、
//! Translator を破棄する。`SLOT` の id は単調増加で、新しい `TranslationHelper` は未追跡から
//! 始まるため旧結果が新しい要求を消費しない。
//!
//! 守る範囲: 1 プロセス内の要求順序・嘘の成功の禁止・Translator の解放。守らない範囲: 期限後も
//! OS 側の翻訳が走り切ること、端末ごとの翻訳サービスの有無による結果の違い。
//!
//! no-op スタブは置かない: Java の native は Rust の `requestTranslation` を経た後でしか
//! 呼ばれず、この crate を選ばないアプリではその経路に到達しない（pedometer と同じ）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::contract::{EMPTY, LANGUAGE_UNSUPPORTED, NOT_INSTALLED, TIMEOUT, TextTranslator};
#[cfg(target_os = "android")]
use crate::contract::{check_result, validate_request};
use crate::error::TranslationError;

use fandhe_runtime::request_slot::{POLL_INTERVAL, RequestSlot};

/// 結果コード（SSOT は Java 側 `TranslationHelper.RESULT_*`）。
const RESULT_OK: i32 = 0;
const RESULT_UNSUPPORTED: i32 = 1;
const RESULT_LANGUAGE_UNSUPPORTED: i32 = 2;
const RESULT_NOT_INSTALLED: i32 = 3;
/// Activity 破棄による中断。Rust 側では未知のコードと同じ失敗へ写すため、値の記録とテスト用。
#[allow(dead_code)]
const RESULT_INTERRUPTED: i32 = 4;
const RESULT_FAILED: i32 = 5;

type Outcome = Result<String, TranslationError>;
/// slot に置く生の結果（結果コード, 訳文）。`TranslationError` は `Clone` でないため、写像は受け取る側で行う。
type Raw = (i32, Option<String>);

/// Java の結果コードと訳文を契約の結果へ写像する。空かどうかはドライバが判定する（trim しない）。
fn decode(code: i32, text: Option<String>) -> Outcome {
    match code {
        RESULT_OK => text.ok_or(TranslationError::Internal(EMPTY)),
        RESULT_UNSUPPORTED => Err(TranslationError::Unsupported),
        RESULT_LANGUAGE_UNSUPPORTED => Err(TranslationError::Internal(LANGUAGE_UNSUPPORTED)),
        RESULT_NOT_INSTALLED => Err(TranslationError::Internal(NOT_INSTALLED)),
        // 中断（RESULT_INTERRUPTED）・OS の失敗・未知のコード。
        _ => Err(TranslationError::Internal("translation")),
    }
}

/// 要求 1 件を出して期限まで結果を待つ。`start` は OS へ要求を渡す（false は呼び出し失敗）、
/// `cancel` は期限切れ・差し替え時に OS 側の翻訳を止めさせる。
fn translate_with(
    slot: &RequestSlot<Raw>,
    remaining: Duration,
    start: impl FnOnce(u64) -> bool,
    cancel: impl FnOnce(u64),
) -> Outcome {
    // 期限は呼び出し開始時点から数える（JNI 呼び出しの所要時間も含める）。
    let deadline = Instant::now() + remaining;
    let id = slot.begin();
    if !start(id) {
        slot.clear(id);
        return Err(TranslationError::Internal("translation"));
    }
    loop {
        // 結果の受理より先に期限を確認する（期限後に届いた結果は捨てる）。
        let now = Instant::now();
        if now >= deadline {
            slot.clear(id);
            cancel(id);
            return Err(TranslationError::Internal(TIMEOUT));
        }
        match slot.snapshot() {
            Some((cur, Some(outcome))) if cur == id => {
                slot.clear(id);
                return decode(outcome.0, outcome.1);
            }
            Some((cur, None)) if cur == id => {}
            // 差し替え済み（他人の slot は消さない）。Java 側に残る翻訳は止めさせる。
            _ => {
                cancel(id);
                return Err(TranslationError::Internal("translation"));
            }
        }
        std::thread::sleep(POLL_INTERVAL.min(deadline - now));
    }
}

#[cfg(target_os = "android")]
static SLOT: RequestSlot<Raw> = RequestSlot::new();

#[cfg(target_os = "android")]
struct AndroidTextTranslator;

#[cfg(target_os = "android")]
impl TextTranslator for AndroidTextTranslator {
    fn translate(&self, text: &str, source: &str, target: &str, remaining: Duration) -> Outcome {
        // 公開入口（`platform_translation`）から直接呼ばれても、JNI へ渡す前に入力を検査する。
        validate_request(text, source, target)?;
        // 空・空白だけの訳文は成功にしない（Apple 実装と同じく入口で拒否する）。
        check_result(translate_with(
            &SLOT,
            remaining,
            |id| call_request(id, text, source, target),
            call_cancel,
        )?)
    }
}

/// `TranslationHelper.request(Activity, long, String, String, String)`（`Some`）または
/// `TranslationHelper.cancel(Activity, long)`（`None`）を JNI で呼ぶ。`false` は呼び出し失敗。
/// `unsafe` は共通層 `fandhe_platform_android::with_activity_class` に閉じている。
#[cfg(target_os = "android")]
fn call_helper(id: u64, args: Option<(&str, &str, &str)>) -> bool {
    use fandhe_platform_android::{JniCallFailed, with_activity_class};
    let Some(app) = fandhe_platform_android::android_app() else {
        return false;
    };
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.TranslationHelper"),
        |env, activity, class| -> Result<(), JniCallFailed> {
            let r = (|| -> Result<(), jni::errors::Error> {
                match args {
                    Some((text, source, target)) => {
                        let j_text = env.new_string(text)?;
                        let j_source = env.new_string(source)?;
                        let j_target = env.new_string(target)?;
                        env.call_static_method(
                            class,
                            jni::jni_str!("request"),
                            jni::jni_sig!((android.app.Activity, long, java.lang.String, java.lang.String, java.lang.String) -> ()),
                            &[
                                jni::objects::JValue::Object(activity),
                                jni::objects::JValue::Long(id as jni::sys::jlong),
                                jni::objects::JValue::Object(&j_text),
                                jni::objects::JValue::Object(&j_source),
                                jni::objects::JValue::Object(&j_target),
                            ],
                        )?;
                    }
                    None => {
                        env.call_static_method(
                            class,
                            jni::jni_str!("cancel"),
                            jni::jni_sig!((android.app.Activity, long) -> ()),
                            &[
                                jni::objects::JValue::Object(activity),
                                jni::objects::JValue::Long(id as jni::sys::jlong),
                            ],
                        )?;
                    }
                }
                Ok(())
            })();
            if r.is_err() && env.exception_check() {
                // 例外は自動クリアされない（jni 0.22）。後続 JNI に影響させない。
                env.exception_clear();
            }
            Ok(r?)
        },
    )
    .is_ok()
}

#[cfg(target_os = "android")]
fn call_request(id: u64, text: &str, source: &str, target: &str) -> bool {
    call_helper(id, Some((text, source, target)))
}

/// 失敗しても期限切れの確定は変わらない。
#[cfg(target_os = "android")]
fn call_cancel(id: u64) {
    let _ = call_helper(id, None);
}

/// `TranslationHelper.nativeOnTranslationResult`（Java 側）から呼ばれる JNI エクスポート。
/// 原文・訳文は一切ログへ出さない。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`EnvUnowned::with_env` が JNI アタッチメントの
/// 安全な取り扱い（`catch_unwind` による panic の遮断込み）を担う。`#[no_mangle]` は
/// JNI 命名規約上の固定シンボル名で、既存の JNI エクスポートと同じ根拠。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_TranslationHelper_nativeOnTranslationResult<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    request_id: jni::sys::jlong,
    code: jni::sys::jint,
    text: jni::objects::JString<'caller>,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let text = if text.is_null() {
            None
        } else {
            Some(text.try_to_string(env)?)
        };
        SLOT.deliver(request_id as u64, (code, text));
        Ok(())
    });
    if !matches!(outcome.into_outcome(), jni::Outcome::Ok(_)) {
        // JNI 例外などで訳文を読めなかった。要求を放置せず失敗で確定する。
        SLOT.deliver(request_id as u64, (RESULT_FAILED, None));
    }
}

/// Android の `TextTranslator` 実装を返す（本 crate の `driver.rs` の dispatch から呼ばれる）。
#[cfg(target_os = "android")]
pub(crate) fn implementation() -> Arc<dyn TextTranslator> {
    Arc::new(AndroidTextTranslator)
}

/// `lib.rs` の `cfg(any(android, test))` でホストのテストビルドにも載るための形。
/// dispatch は Android でしか呼ばない。非対応を返し、成功へは倒さない。
#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(crate) fn implementation() -> Arc<dyn TextTranslator> {
    Arc::new(crate::contract::UnsupportedTextTranslator)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const T: Duration = Duration::from_millis(500);

    fn is_internal(r: &Outcome, s: &str) -> bool {
        matches!(r, Err(TranslationError::Internal(x)) if *x == s)
    }

    #[test]
    fn decode_maps_codes() {
        assert_eq!(decode(RESULT_OK, Some("hi".into())).unwrap(), "hi");
        assert!(is_internal(&decode(RESULT_OK, None), EMPTY));
        assert!(matches!(
            decode(RESULT_UNSUPPORTED, None),
            Err(TranslationError::Unsupported)
        ));
        assert!(is_internal(
            &decode(RESULT_LANGUAGE_UNSUPPORTED, None),
            LANGUAGE_UNSUPPORTED
        ));
        assert!(is_internal(
            &decode(RESULT_NOT_INSTALLED, None),
            NOT_INSTALLED
        ));
        assert!(is_internal(
            &decode(RESULT_INTERRUPTED, None),
            "translation"
        ));
        assert!(is_internal(&decode(RESULT_FAILED, None), "translation"));
        assert!(is_internal(&decode(99, Some("x".into())), "translation"));
    }

    #[test]
    fn delivers_result() {
        let slot = Arc::new(RequestSlot::<Raw>::new());
        let s = slot.clone();
        let r = translate_with(
            &slot,
            T,
            move |id| {
                let s = s.clone();
                std::thread::spawn(move || {
                    s.deliver(id, (RESULT_OK, Some("hello".into())));
                });
                true
            },
            |_| panic!("cancel must not run"),
        );
        assert_eq!(r.unwrap(), "hello");
        assert!(slot.snapshot().is_none());
    }

    #[test]
    fn timeout_cancels_once_and_is_timeout() {
        let slot = RequestSlot::<Raw>::new();
        let cancelled = Cell::new(0);
        let r = translate_with(
            &slot,
            Duration::from_millis(150),
            |_| true,
            |_| cancelled.set(cancelled.get() + 1),
        );
        assert!(is_internal(&r, TIMEOUT));
        assert_eq!(cancelled.get(), 1);
        assert!(slot.snapshot().is_none());
    }

    /// 期限が POLL_INTERVAL より短くても、1 回の待ちで期限を越えて寝過ごさない。期限を短く取り、
    /// 寝過ごしたとき（POLL_INTERVAL 以上）との差を広げて、混んだ runner の遅れで落ちないようにする（#1463）。
    #[test]
    fn timeout_is_not_overshot_by_poll_interval() {
        let slot = RequestSlot::<Raw>::new();
        let t0 = Instant::now();
        let _ = translate_with(&slot, Duration::from_millis(10), |_| true, |_| {});
        let e = t0.elapsed();
        assert!(e >= Duration::from_millis(10), "期限より前に戻った: {e:?}");
        assert!(e < POLL_INTERVAL, "POLL_INTERVAL ぶん寝過ごした: {e:?}");
    }

    #[test]
    fn result_delivered_after_deadline_is_timeout() {
        let slot = RequestSlot::<Raw>::new();
        let cancelled = Cell::new(0);
        let r = translate_with(
            &slot,
            Duration::from_millis(10),
            |id| {
                std::thread::sleep(Duration::from_millis(20));
                assert!(slot.deliver(id, (RESULT_OK, Some("late".into()))));
                true
            },
            |_| cancelled.set(cancelled.get() + 1),
        );
        assert!(is_internal(&r, TIMEOUT));
        assert_eq!(cancelled.get(), 1);
        assert!(slot.snapshot().is_none());
    }

    #[test]
    fn start_failure_is_failed_and_clears() {
        let slot = RequestSlot::<Raw>::new();
        let r = translate_with(&slot, T, |_| false, |_| panic!("no cancel"));
        assert!(is_internal(&r, "translation"));
        assert!(slot.snapshot().is_none());
    }

    #[test]
    fn stale_id_is_ignored_until_timeout() {
        let slot = RequestSlot::<Raw>::new();
        let r = translate_with(
            &slot,
            Duration::from_millis(150),
            |id| {
                assert!(!slot.deliver(id + 100, (RESULT_OK, Some("x".into()))));
                true
            },
            |_| {},
        );
        assert!(is_internal(&r, TIMEOUT));
    }

    #[test]
    fn replaced_request_returns_immediately_and_keeps_new_slot() {
        let slot = RequestSlot::<Raw>::new();
        let new_id = Cell::new(0);
        let cancelled = Cell::new(0);
        let t0 = Instant::now();
        let r = translate_with(
            &slot,
            Duration::from_secs(5),
            |_| {
                new_id.set(slot.begin());
                true
            },
            |_| cancelled.set(cancelled.get() + 1),
        );
        assert_eq!(cancelled.get(), 1);
        assert!(is_internal(&r, "translation"));
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(
            slot.snapshot().map(|(i, o)| (i, o.is_none())),
            Some((new_id.get(), true))
        );
    }
}

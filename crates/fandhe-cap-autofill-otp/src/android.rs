//! Android の自動入力のヒント。Java の受け皿 View（`AutofillOtpView`）へ JNI でヒントと編集中の欄を渡す。
//!
//! `driver` の [`AndroidAutofillOtp`] がヒントを立て、effect が毎フレーム [`track_focused_field`] で
//! 編集中の欄を読み、変わったときだけ受け皿へ送る（入る・外れる・移る）。どちらも描画スレッドから呼ばれ、
//! View の操作は Java 側が UI スレッドへ渡す。設計は `docs/architecture/android-autofill-virtual-view.md`。
//!
//! 送った欄はプロセスに 1 つの static に持つ。Activity の破棄でプロセスを終えるため（`MainActivity`）、
//! 受け皿 View と寿命が揃う。値は扱わない（`autofill` の値の受け口はまだ無い）。

use crate::contract::AutofillOtp;
use crate::error::AutofillOtpError;
use fandhe_runtime::{FocusedTextField, HostView};
use std::sync::Mutex;

/// 結果コード（SSOT は Java 側 `AutofillOtpView.RESULT_*`）。
const RESULT_OK: i32 = 0;
const RESULT_UNSUPPORTED: i32 = 1;

/// 受け皿 View へ渡す欄。`rect` は受け皿 View 基準の px（左・上・幅・高さ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Field {
    id: u64,
    rect: [i32; 4],
}

/// ヒントが立っているかと、受け皿へ最後に送った欄。
#[derive(Debug, Default, PartialEq)]
struct Tracker {
    hint: bool,
    sent: Option<Field>,
}

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker {
    hint: false,
    sent: None,
});

/// 結果コードを契約の結果へ写す。未知の値は `Internal`。
fn decode(code: i32) -> Result<(), AutofillOtpError> {
    match code {
        RESULT_OK => Ok(()),
        RESULT_UNSUPPORTED => Err(AutofillOtpError::Unsupported),
        _ => Err(AutofillOtpError::Internal("autofill_otp hint")),
    }
}

/// 編集中の欄（point）を px へ写す。画素密度が読めなければ欄が無いものとして扱う（位置を推測しない）。
fn to_field(field: Option<FocusedTextField>, pixels_per_point: Option<f32>) -> Option<Field> {
    let (f, ppp) = (field?, pixels_per_point?);
    let px = |v: f32| (v * ppp).round() as i32;
    Some(Field {
        id: f.id,
        rect: [
            px(f.rect.x),
            px(f.rect.y),
            px(f.rect.width),
            px(f.rect.height),
        ],
    })
}

/// ヒントが立っていて欄が前回と変わったときだけ `send` を呼ぶ。送れたら覚え、失敗なら次フレームで送り直す。
fn track(t: &mut Tracker, field: Option<Field>, send: impl FnOnce(Option<Field>) -> bool) {
    if t.hint && t.sent != field && send(field) {
        t.sent = field;
    }
}

/// ヒントの切り替えを追跡へ写す。Java の `applyHint` と同じく、前回と同じ `on` では何もしない
/// （切り替えたときだけ Java も欄を忘れるので、送った欄も忘れて次フレームで送り直す）。
fn apply_hint(t: &mut Tracker, on: bool) {
    if t.hint != on {
        *t = Tracker {
            hint: on,
            sent: None,
        };
    }
}

/// 画面の破棄でヒントを下ろし、追跡を初期値へ戻す。JNI が失敗しても戻す（画面はもう無い）。
fn drop_hint(t: &mut Tracker, set_hint: impl FnOnce(bool) -> Option<i32>) {
    if t.hint {
        let _ = set_hint(false);
    }
    *t = Tracker::default();
}

fn tracker() -> std::sync::MutexGuard<'static, Tracker> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner())
}

/// 受け皿 View へヒントを立てる・下ろす。`Ok` は受け皿に渡せたことだけを意味する（候補が出るかは分からない）。
pub(crate) struct AndroidAutofillOtp;

impl AutofillOtp for AndroidAutofillOtp {
    fn set_one_time_code_hint(&self, on: bool) -> Result<(), AutofillOtpError> {
        let result = call_set_hint(on)
            .ok_or(AutofillOtpError::Internal("autofill_otp hint"))
            .and_then(decode);
        if result.is_ok() {
            apply_hint(&mut tracker(), on);
        }
        result
    }
}

/// 毎フレーム、編集中の欄を受け皿 View へ写す（effect から呼ぶ）。ヒントが立っていなければ何もしない。
pub(crate) fn track_focused_field(view: &dyn HostView) {
    let mut t = tracker();
    if !t.hint {
        return;
    }
    let field = to_field(
        view.focused_text_field(),
        view.window_state().pixels_per_point,
    );
    track(&mut t, field, call_set_field);
}

/// 画面の破棄でヒントを下ろす（`teardown` の `on_screen_drop`。設計書 5 節 7）。下ろすと受け皿 View は
/// `importantForAutofill` を戻し、仮想構造を返さなくなる。Activity の破棄はプロセスごと終わるので登録しない。
fn on_screen_drop() {
    drop_hint(&mut tracker(), call_set_hint);
}

/// 片付けを登録表へ登録する（effect の先頭で毎回呼ぶ。2 回目以降は何もしない）。
pub(crate) fn register_teardown() {
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("autofill-otp").on_screen_drop(on_screen_drop),
    );
}

/// `AutofillOtpView.setHint(Activity, boolean)` を JNI で呼ぶ。`None` は呼び出し失敗。
#[cfg(target_os = "android")]
fn call_set_hint(on: bool) -> Option<i32> {
    use jni::objects::JValue;
    with_view_class(|env, activity, class| {
        let args = [JValue::Object(activity), JValue::Bool(on)];
        env.call_static_method(
            class,
            jni::jni_str!("setHint"),
            jni::jni_sig!((android.app.Activity, boolean) -> int),
            &args,
        )
        .and_then(|v| v.i())
    })
}

/// `AutofillOtpView.setField(Activity, boolean, int, int, int, int)` を JNI で呼ぶ。`false` は呼び出し失敗。
#[cfg(target_os = "android")]
fn call_set_field(field: Option<Field>) -> bool {
    use jni::objects::JValue;
    let [l, t, w, h] = field.map_or([0; 4], |f| f.rect);
    with_view_class(|env, activity, class| {
        let args = [
            JValue::Object(activity),
            JValue::Bool(field.is_some()),
            JValue::Int(l),
            JValue::Int(t),
            JValue::Int(w),
            JValue::Int(h),
        ];
        env.call_static_method(
            class,
            jni::jni_str!("setField"),
            jni::jni_sig!((android.app.Activity, boolean, int, int, int, int) -> ()),
            &args,
        )
        .map(|_| ())
    })
    .is_some()
}

/// `AutofillOtpView` のクラスを Activity の class loader で引いて `f` を呼ぶ。例外は消して `None` にする。
/// `unsafe` は共通層 `fandhe_platform_android::with_activity_class` に閉じている。
#[cfg(target_os = "android")]
fn with_view_class<T>(
    f: impl FnOnce(
        &mut jni::Env<'_>,
        &jni::objects::JObject<'_>,
        &jni::objects::JClass<'_>,
    ) -> jni::errors::Result<T>,
) -> Option<T> {
    use fandhe_platform_android::{JniCallFailed, android_app, with_activity_class};
    let app = android_app()?;
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.AutofillOtpView"),
        |env, activity, class| -> Result<T, JniCallFailed> {
            let r = f(env, activity, class);
            if r.is_err() && env.exception_check() {
                // 例外は自動クリアされない（jni 0.22）。後続 JNI に影響させない。
                env.exception_clear();
            }
            Ok(r?)
        },
    )
    .ok()
}

/// `lib.rs` の `cfg(any(target_os = "android", test))` でホストのテストにも載るための形。呼ばれない。
#[cfg(not(target_os = "android"))]
fn call_set_hint(_on: bool) -> Option<i32> {
    None
}

#[cfg(not(target_os = "android"))]
fn call_set_field(_field: Option<Field>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use fandhe_runtime::WindowRect;

    #[test]
    fn decode_maps_codes() {
        assert!(decode(RESULT_OK).is_ok());
        assert!(matches!(
            decode(RESULT_UNSUPPORTED),
            Err(AutofillOtpError::Unsupported)
        ));
        assert!(matches!(decode(9), Err(AutofillOtpError::Internal(_))));
    }

    #[test]
    fn field_is_scaled_to_px_and_needs_density() {
        let f = FocusedTextField {
            id: 7,
            rect: WindowRect {
                x: 10.0,
                y: 20.5,
                width: 100.0,
                height: 30.0,
            },
        };
        let got = to_field(Some(f), Some(2.0));
        assert_eq!(
            got,
            Some(Field {
                id: 7,
                rect: [20, 41, 200, 60]
            })
        );
        assert_eq!(to_field(Some(f), None), None);
        assert_eq!(to_field(None, Some(2.0)), None);
    }

    /// 入る・同じ欄では送らない・移る・外れる・失敗は送り直す・ヒントが無ければ送らない。
    #[test]
    fn sends_only_changes_while_hint_is_on() {
        let a = Some(Field {
            id: 1,
            rect: [0, 0, 10, 10],
        });
        let moved = Some(Field {
            id: 1,
            rect: [0, 5, 10, 10],
        });
        let mut sent = Vec::new();
        let mut t = Tracker::default();
        track(&mut t, a, |f| {
            sent.push(f);
            true
        });
        assert!(sent.is_empty());

        t.hint = true;
        for f in [a, a, moved, None, None] {
            track(&mut t, f, |f| {
                sent.push(f);
                true
            });
        }
        assert_eq!(sent, vec![a, moved, None]);

        track(&mut t, a, |_| false);
        assert_eq!(t.sent, None);
        track(&mut t, a, |f| {
            sent.push(f);
            true
        });
        assert_eq!(t.sent, a);
    }

    /// 欄にいる間に同じヒントをもう一度立てても欄を忘れず、外れたら `None`（exit）を送る。
    #[test]
    fn same_hint_again_keeps_field_so_exit_is_sent() {
        let a = Some(Field {
            id: 1,
            rect: [0, 0, 10, 10],
        });
        let mut t = Tracker::default();
        apply_hint(&mut t, true);
        track(&mut t, a, |_| true);
        apply_hint(&mut t, true);
        assert_eq!(t.sent, a);
        let mut sent = Vec::new();
        track(&mut t, None, |f| {
            sent.push(f);
            true
        });
        assert_eq!(sent, vec![None]);

        apply_hint(&mut t, false);
        assert_eq!(t, Tracker::default());
    }

    /// 破棄でヒントを下ろし（失敗しても）追跡を戻す。後の画面では欄を送らない。立っていなければ JNI を呼ばない。
    #[test]
    fn screen_drop_lowers_hint_and_resets() {
        let a = Some(Field {
            id: 1,
            rect: [0, 0, 10, 10],
        });
        let mut t = Tracker {
            hint: true,
            sent: a,
        };
        let mut calls = Vec::new();
        drop_hint(&mut t, |on| {
            calls.push(on);
            None
        });
        assert_eq!(calls, vec![false]);
        assert_eq!(t, Tracker::default());
        track(&mut t, a, |_| panic!("ヒントの無い画面で欄を送った"));

        drop_hint(&mut t, |_| panic!("立っていないヒントを下ろした"));
    }
}

//! Android の自動入力のヒント。Java の受け皿 View（`AutofillOtpView`）へ JNI でヒントと編集中の欄を渡す。
//!
//! `driver` の [`AndroidAutofillOtp`] がヒントを立て、effect が毎フレーム [`track_focused_field`] で
//! 編集中の欄を読み、変わったときだけ受け皿へ送る（入る・外れる・移る）。どちらも描画スレッドから呼ばれ、
//! View の操作は Java 側が UI スレッドへ渡す。設計は `docs/architecture/android-autofill-virtual-view.md`。
//!
//! 受け皿が OS から受けた値は JNI（`nativeOnAutofill`）で受けて置き、effect が次フレームで
//! [`fill_autofilled`] の条件を満たすときだけ GameTextInput の状態バッファへ書く。値はログ・`Debug` に出さない。
//! 送った欄と値はプロセスに 1 つの static に持つ。Activity の破棄でプロセスを終えるため（`MainActivity`）、
//! 受け皿 View と寿命が揃う。

use crate::contract::{AutofillOtp, OtpCode, should_fill};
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

/// 受け皿が受け取る値の上限（UTF-16 単位）。超える値は切り詰めずに捨てる。
const CODE_MAX_UNITS: i32 = 64;

/// ヒントが立っているかと、受け皿へ最後に送った欄とその世代。
#[derive(Debug, Default, PartialEq)]
struct Tracker {
    hint: bool,
    sent: Option<Field>,
    /// 欄を送るたびに進める（外れたときも）。受け皿は値と一緒に、その欄を受けたときの世代を返す。
    generation: u64,
}

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker {
    hint: false,
    sent: None,
    generation: 0,
});

/// 受け皿が OS から受けた値と、そのときの欄の世代。
#[derive(Debug)]
struct Pending {
    generation: u64,
    code: OtpCode,
}

/// 受けた値を effect が取り出すまで置く。新しい値が来たら古い値を捨てて置き換える。
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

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

/// ヒントが立っていて欄が前回と変わったときだけ、次の世代と一緒に `send` を呼ぶ。
/// 送れたら欄と世代を覚え、失敗なら次フレームで送り直す。
fn track(t: &mut Tracker, field: Option<Field>, send: impl FnOnce(Option<Field>, u64) -> bool) {
    let next = t.generation.wrapping_add(1);
    if t.hint && t.sent != field && send(field, next) {
        t.sent = field;
        t.generation = next;
    }
}

/// ヒントの切り替えを追跡へ写す。Java の `applyHint` と同じく、前回と同じ `on` では何もしない
/// （切り替えたときだけ Java も欄を忘れるので、送った欄も忘れて次フレームで送り直す）。
/// 世代は戻さない（前の欄で受けた値を、次に送る欄で使わないため）。
fn apply_hint(t: &mut Tracker, on: bool) {
    if t.hint != on {
        t.hint = on;
        t.sent = None;
    }
}

/// 画面の破棄でヒントを下ろし、送った欄を忘れる。JNI が失敗しても忘れる（画面はもう無い）。世代は戻さない。
fn drop_hint(t: &mut Tracker, set_hint: impl FnOnce(bool) -> Option<i32>) {
    if t.hint {
        let _ = set_hint(false);
    }
    t.hint = false;
    t.sent = None;
}

/// 受け皿が受けた値を書いてよいか。次の全部を満たすときだけ `true`。
/// - ヒントが立っていて、値が来た欄の世代が最後に送った欄の世代と同じ（欄の識別子か矩形が変わる・外れると世代が進む）
/// - 送った欄に今もフォーカスがある（`focused` は今フォーカスのある欄の識別子）
/// - 画面の欄の値と状態バッファの両方が空（[`should_fill`]）。バッファはフォーカスが移ると空に戻るため欄の値も見る
fn accepts(
    t: &Tracker,
    generation: u64,
    focused: Option<u64>,
    field_value: &str,
    buffer: &str,
) -> bool {
    t.hint
        && generation == t.generation
        && t.sent.is_some_and(|f| Some(f.id) == focused)
        && should_fill(field_value)
        && should_fill(buffer)
}

fn tracker() -> std::sync::MutexGuard<'static, Tracker> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner())
}

fn pending() -> std::sync::MutexGuard<'static, Option<Pending>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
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

/// 受け皿が受けた値があれば取り出し、[`accepts`] を満たすときだけ状態バッファへ書く（effect から毎フレーム、
/// [`track_focused_field`] の後に呼ぶ）。満たさない値は捨て、後で書き直さない。`field_value` は画面の欄の値。
/// egui へは入口の差分（`soft_keyboard::keyboard_events`）で打鍵と同じ形で届く。
pub(crate) fn fill_autofilled(view: &dyn HostView, field_value: &str) {
    // `PENDING` のロックは取り出した時点で放す（JNI の受け口を待たせない）。
    let Some(p) = pending().take() else {
        return;
    };
    let focused = view.focused_text_field().map(|f| f.id);
    let Some(buffer) = read_buffer() else {
        return;
    };
    // `TRACKER` のロックは判定の間だけ持つ（持ったまま FFI を呼ばない）。
    let ok = accepts(&tracker(), p.generation, focused, field_value, &buffer);
    if ok {
        write_buffer(p.code.into_string());
    }
}

/// 画面の破棄でヒントを下ろす（`teardown` の `on_screen_drop`。設計書 5 節 7）。下ろすと受け皿 View は
/// `importantForAutofill` を戻し、仮想構造を返さなくなる。Activity の破棄はプロセスごと終わるので登録しない。
fn on_screen_drop() {
    drop_hint(&mut tracker(), call_set_hint);
    pending().take();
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

/// `AutofillOtpView.setField(Activity, boolean, long, int, int, int, int)` を JNI で呼ぶ。`false` は呼び出し失敗。
#[cfg(target_os = "android")]
fn call_set_field(field: Option<Field>, generation: u64) -> bool {
    use jni::objects::JValue;
    let [l, t, w, h] = field.map_or([0; 4], |f| f.rect);
    with_view_class(|env, activity, class| {
        let args = [
            JValue::Object(activity),
            JValue::Bool(field.is_some()),
            JValue::Long(generation as i64),
            JValue::Int(l),
            JValue::Int(t),
            JValue::Int(w),
            JValue::Int(h),
        ];
        env.call_static_method(
            class,
            jni::jni_str!("setField"),
            jni::jni_sig!((android.app.Activity, boolean, long, int, int, int, int) -> ()),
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

/// 状態バッファ（GameTextInput）の今の文字列。`AndroidApp` が無ければ `None`。
#[cfg(target_os = "android")]
fn read_buffer() -> Option<String> {
    Some(
        fandhe_platform_android::android_app()?
            .text_input_state()
            .text,
    )
}

/// 状態バッファを `text` にし、カーソルを末尾へ置く。位置は UTF-16 単位（GameTextInput の規約）。
/// 描画スレッドから呼んでよい（GameActivity が UI スレッドへ渡し、IME の側の文字列も揃える）。
#[cfg(target_os = "android")]
fn write_buffer(text: String) {
    use fandhe_platform_android::{TextInputState, TextSpan};
    let Some(app) = fandhe_platform_android::android_app() else {
        return;
    };
    let end = text.encode_utf16().count();
    app.set_text_input_state(TextInputState {
        text,
        selection: TextSpan { start: end, end },
        compose_region: None,
    });
}

/// `AutofillOtpView.nativeOnAutofill`（Java 側、UI スレッド）から呼ばれる JNI エクスポート。
/// 値を置いて次フレームを起こすだけで、書くかは effect の [`fill_autofilled`] が決める。
/// 空・null・[`CODE_MAX_UNITS`] を超える値は捨てる。値はログに出さない。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`EnvUnowned::with_env` が JNI アタッチメントの扱い
/// （`catch_unwind` によるパニックの遮断込み）を担う。`#[no_mangle]` は JNI 命名規約上の固定シンボル名で、
/// 本クレートは cdylib として 1 つの Android 実行単位にのみリンクされるため他シンボルと衝突しない。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_AutofillOtpView_nativeOnAutofill<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    generation: jni::sys::jlong,
    value: jni::objects::JString<'caller>,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let code = fandhe_platform_android::read_bounded_string(env, &value, CODE_MAX_UNITS)
            .and_then(|v| OtpCode::new(v).ok());
        if let Some(code) = code {
            *pending() = Some(Pending {
                generation: generation as u64,
                code,
            });
        }
        Ok(())
    });
    // JVM 境界を越えて panic させない（`with_env` が `catch_unwind` 済み）。
    let _ = outcome.into_outcome();
    // 入力が無いと egui が描画せず effect も回らないため次フレームを起こす。
    fandhe_runtime::request_repaint();
}

/// `lib.rs` の `cfg(any(target_os = "android", test))` でホストのテストにも載るための形。呼ばれない。
#[cfg(not(target_os = "android"))]
fn call_set_hint(_on: bool) -> Option<i32> {
    None
}

#[cfg(not(target_os = "android"))]
fn call_set_field(_field: Option<Field>, _generation: u64) -> bool {
    false
}

#[cfg(not(target_os = "android"))]
fn read_buffer() -> Option<String> {
    None
}

#[cfg(not(target_os = "android"))]
fn write_buffer(_text: String) {}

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
        track(&mut t, a, |f, _| {
            sent.push(f);
            true
        });
        assert!(sent.is_empty());

        t.hint = true;
        for f in [a, a, moved, None, None] {
            track(&mut t, f, |f, _| {
                sent.push(f);
                true
            });
        }
        assert_eq!(sent, vec![a, moved, None]);

        track(&mut t, a, |_, _| false);
        assert_eq!(t.sent, None);
        track(&mut t, a, |f, _| {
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
        track(&mut t, a, |_, _| true);
        apply_hint(&mut t, true);
        assert_eq!(t.sent, a);
        let mut sent = Vec::new();
        track(&mut t, None, |f, _| {
            sent.push(f);
            true
        });
        assert_eq!(sent, vec![None]);

        apply_hint(&mut t, false);
        assert!(!t.hint && t.sent.is_none());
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
            generation: 3,
        };
        let mut calls = Vec::new();
        drop_hint(&mut t, |on| {
            calls.push(on);
            None
        });
        assert_eq!(calls, vec![false]);
        assert_eq!(
            t,
            Tracker {
                hint: false,
                sent: None,
                generation: 3,
            }
        );
        track(&mut t, a, |_, _| panic!("ヒントの無い画面で欄を送った"));

        drop_hint(&mut t, |_| panic!("立っていないヒントを下ろした"));
    }

    const FIELD: Option<Field> = Some(Field {
        id: 1,
        rect: [0, 0, 10, 10],
    });

    /// ヒントを立て、欄 1 を受け皿へ送った追跡。
    fn sent_tracker() -> Tracker {
        let mut t = Tracker::default();
        apply_hint(&mut t, true);
        track(&mut t, FIELD, |_, _| true);
        t
    }

    // 失敗メッセージに値を出さないため、assert には固定の文言を付ける。

    /// 欄の値とバッファの両方が空のときだけ書く。埋まっている欄・入力中のバッファは変えない。
    #[test]
    fn fills_only_empty_field() {
        let t = sent_tracker();
        let g = t.generation;
        assert!(accepts(&t, g, Some(1), "", ""), "空欄に書かなかった");
        assert!(
            !accepts(&t, g, Some(1), "9", ""),
            "入力済みの欄を上書きした"
        );
        assert!(
            !accepts(&t, g, Some(1), "", "9"),
            "入力中のバッファを上書きした"
        );
    }

    /// 送った欄と違う世代の値は捨てる。同じ欄でも出入りすると世代が進む。
    #[test]
    fn drops_other_generation() {
        let mut t = sent_tracker();
        let old = t.generation;
        assert!(
            !accepts(&t, old.wrapping_add(1), Some(1), "", ""),
            "先の世代を受けた"
        );
        assert!(
            !accepts(&t, old.wrapping_sub(1), Some(1), "", ""),
            "前の世代を受けた"
        );
        track(&mut t, None, |_, _| true);
        track(&mut t, FIELD, |_, _| true);
        assert!(!accepts(&t, old, Some(1), "", ""), "入り直す前の値を受けた");
        assert!(
            accepts(&t, t.generation, Some(1), "", ""),
            "入り直した欄の値を捨てた"
        );
    }

    /// フォーカスの無い欄・別の欄・ヒントを下ろした後の値は捨てる。
    #[test]
    fn drops_unfocused_field() {
        let mut t = sent_tracker();
        let g = t.generation;
        assert!(!accepts(&t, g, None, "", ""), "フォーカスが無いのに書いた");
        assert!(!accepts(&t, g, Some(2), "", ""), "別の欄に書いた");
        apply_hint(&mut t, false);
        assert!(
            !accepts(&t, g, Some(1), "", ""),
            "ヒントを下ろした後に書いた"
        );
    }

    /// ヒントの立て直し・画面の作り直しで世代は戻らず、前に受けた値を次の欄で使わない。
    #[test]
    fn next_hint_or_screen_does_not_reuse_generation() {
        let mut t = sent_tracker();
        let g = t.generation;
        apply_hint(&mut t, false);
        apply_hint(&mut t, true);
        track(&mut t, FIELD, |_, _| true);
        assert!(!accepts(&t, g, Some(1), "", ""), "立て直す前の値を受けた");

        let g = t.generation;
        drop_hint(&mut t, |_| Some(RESULT_OK));
        apply_hint(&mut t, true);
        track(&mut t, FIELD, |_, _| true);
        assert!(!accepts(&t, g, Some(1), "", ""), "前の画面の値を受けた");
    }

    /// 画面の破棄で置いた値を捨てる。値は `Debug` に出ない。
    #[test]
    fn screen_drop_discards_pending_code_and_debug_hides_it() {
        let code = OtpCode::new("482913".to_string()).expect("空でない");
        *pending() = Some(Pending {
            generation: 1,
            code,
        });
        let shown = format!("{:?}", pending());
        assert!(!shown.contains("482913"), "Debug に値が出た");
        on_screen_drop();
        assert!(pending().is_none(), "破棄の後も値が残った");
    }
}

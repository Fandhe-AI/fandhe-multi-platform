//! Android の自動入力のヒント。Java の受け皿 View（`AutofillOtpView`）へ JNI でヒントと編集中の欄を渡す。
//!
//! `driver` の [`AndroidAutofillOtp`] がヒントを立て、effect が毎フレーム [`track_focused_field`] で
//! 編集中の欄を読み、変わったときだけ受け皿へ送る（入る・外れる・移る）。どちらも描画スレッドから呼ばれ、
//! View の操作は Java 側が UI スレッドへ渡す。設計は `docs/architecture/android-autofill-virtual-view.md`。
//!
//! OS が渡す値は Rust を通さず、受け皿が UI スレッドで空の入力欄にだけ書く。Rust は欄の世代から仮想 id を作り
//! （[`virtual_id`]）、値を受けてよい仮想 id を毎フレーム受け皿へ渡す（[`armed_generation`]）。
//! 送った欄はプロセスに 1 つの static に持つ。
//! Activity の破棄でプロセスを終えるため（`MainActivity`）、受け皿 View と寿命が揃う。

use crate::contract::{AutofillOtp, should_fill};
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

/// ヒントが立っているかと、受け皿へ最後に送った欄・世代・値を受けてよい世代。
#[derive(Debug, Default, PartialEq)]
struct Tracker {
    hint: bool,
    sent: Option<Field>,
    /// 欄に入り直すたびに進める（[`track`]）。受け皿へは [`virtual_id`] にして渡す。
    generation: u64,
    /// 受け皿へ最後に渡した、値を受けてよい欄の世代（0 は受けない）。
    armed: u64,
}

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker {
    hint: false,
    sent: None,
    generation: 0,
    armed: 0,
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

/// ヒントが立っていて欄が前回と変わったときだけ、欄の世代と一緒に `send` を呼ぶ。
/// 送れたら欄と世代を覚え、失敗なら次フレームで送り直す。
/// - 世代を進める: 欄に入る（外れていた・ヒントの立て直し・画面の作り直しの後を含む）、欄の識別子が変わる
/// - 進めない: 矩形だけが変わる（同じ仮想 id で伝え直す）、外れる（受け皿は外れた欄の値を受けない）
fn track(t: &mut Tracker, field: Option<Field>, send: impl FnOnce(Option<Field>, u64) -> bool) {
    if !t.hint || t.sent == field {
        return;
    }
    let same_field = matches!((t.sent, field), (Some(a), Some(b)) if a.id == b.id);
    let generation = if same_field || field.is_none() {
        t.generation
    } else {
        t.generation.wrapping_add(1)
    };
    if send(field, generation) {
        t.sent = field;
        t.generation = generation;
    }
}

/// 世代を受け皿の仮想 id（1 以上の `int`）へ写す。0 は「受けない」に使うので返さない。
/// ponytail: `i32::MAX` 回の入り直しで id が一巡する。一巡まで前の候補が残ることは無いとみる。
fn virtual_id(generation: u64) -> i32 {
    (generation % i32::MAX as u64) as i32 + 1
}

/// ヒントの切り替えを追跡へ写す。Java の `applyHint` と同じく、前回と同じ `on` では何もしない
/// （切り替えたときだけ Java も欄を忘れるので、送った欄も忘れて次フレームで送り直す）。
/// 下ろしたら値を受けない（Java の `setHint(false)` も `armedId` をすぐ 0 にする）。
/// 世代は戻さない（前の欄で受けた値を、次に送る欄で使わないため）。
fn apply_hint(t: &mut Tracker, on: bool) {
    if t.hint != on {
        t.hint = on;
        t.sent = None;
    }
    if !on {
        t.armed = 0;
    }
}

/// 画面の破棄でヒントを下ろし、送った欄と値を受けてよい世代を忘れる。JNI が失敗しても忘れる（画面はもう無い）。
/// 世代は戻さない。
fn drop_hint(t: &mut Tracker, set_hint: impl FnOnce(bool) -> Option<i32>) {
    if t.hint {
        let _ = set_hint(false);
    }
    t.hint = false;
    t.sent = None;
    t.armed = 0;
}

/// 受け皿が値を受けてよい欄の世代。0 は受けない。次の全部を満たすときだけ最後に送った欄の世代を返す。
/// - ヒントが立っていて、送った欄が今の欄（`focused`）と同じ
/// - 画面の欄の値が空（[`should_fill`]）。入力欄のバッファはフォーカスが移ると空に戻るため、欄の値はここで見る
///
/// 受け皿はこの世代の仮想 id に届いた値だけを、UI スレッドで入力欄のバッファが空かを見て書く。
fn armed_generation(t: &Tracker, focused: Option<u64>, field_value: &str) -> u64 {
    if t.hint && t.sent.is_some_and(|f| Some(f.id) == focused) && should_fill(field_value) {
        t.generation
    } else {
        0
    }
}

/// 値を受けてよい世代が前回と変わったときだけ `send` を呼ぶ。失敗なら次フレームで送り直す。
fn arm(t: &mut Tracker, armed: u64, send: impl FnOnce(u64) -> bool) {
    if t.armed != armed && send(armed) {
        t.armed = armed;
    }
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

/// 毎フレーム、編集中の欄と値を受けてよい世代を受け皿 View へ写す（effect から呼ぶ）。`field_value` は画面の欄の値。
/// ヒントが立っていなければ何もしない（受け皿はヒントが無い間は値を書かない）。
pub(crate) fn track_focused_field(view: &dyn HostView, field_value: &str) {
    let mut t = tracker();
    if !t.hint {
        return;
    }
    let field = to_field(
        view.focused_text_field(),
        view.window_state().pixels_per_point,
    );
    track(&mut t, field, call_set_field);
    let armed = armed_generation(&t, field.map(|f| f.id), field_value);
    arm(&mut t, armed, call_set_armed);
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

/// `AutofillOtpView.setField(Activity, boolean, int, int, int, int, int)` を JNI で呼ぶ。`false` は呼び出し失敗。
#[cfg(target_os = "android")]
fn call_set_field(field: Option<Field>, generation: u64) -> bool {
    use jni::objects::JValue;
    let [l, t, w, h] = field.map_or([0; 4], |f| f.rect);
    with_view_class(|env, activity, class| {
        let args = [
            JValue::Object(activity),
            JValue::Bool(field.is_some()),
            JValue::Int(virtual_id(generation)),
            JValue::Int(l),
            JValue::Int(t),
            JValue::Int(w),
            JValue::Int(h),
        ];
        env.call_static_method(
            class,
            jni::jni_str!("setField"),
            jni::jni_sig!((android.app.Activity, boolean, int, int, int, int, int) -> ()),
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

/// `AutofillOtpView.setArmed(Activity, int)` を JNI で呼ぶ。世代 0 は仮想 id 0（受けない）。`false` は呼び出し失敗。
#[cfg(target_os = "android")]
fn call_set_armed(generation: u64) -> bool {
    use jni::objects::JValue;
    let id = if generation == 0 {
        0
    } else {
        virtual_id(generation)
    };
    with_view_class(|env, activity, class| {
        let args = [JValue::Object(activity), JValue::Int(id)];
        env.call_static_method(
            class,
            jni::jni_str!("setArmed"),
            jni::jni_sig!((android.app.Activity, int) -> ()),
            &args,
        )
        .map(|_| ())
    })
    .is_some()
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
fn call_set_armed(_generation: u64) -> bool {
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
            armed: 3,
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
                armed: 0,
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

    /// ヒントを下ろした直後から値を受けない（次のフレームの `arm` を待たない）。
    #[test]
    fn lowering_hint_disarms_at_once() {
        let mut t = sent_tracker();
        let g = armed_generation(&t, Some(1), "");
        arm(&mut t, g, |_| true);
        assert_ne!(t.armed, 0);
        apply_hint(&mut t, false);
        assert_eq!(t.armed, 0, "下ろした後も受けてよい世代が残った");
    }

    /// 送った欄にフォーカスがあり、画面の欄の値が空のときだけ、その欄の世代で受ける。
    #[test]
    fn arms_only_focused_empty_field() {
        let t = sent_tracker();
        let g = t.generation;
        assert_ne!(g, 0);
        assert_eq!(armed_generation(&t, Some(1), ""), g);
        assert_eq!(
            armed_generation(&t, Some(1), "9"),
            0,
            "入力済みの欄で受けた"
        );
        assert_eq!(
            armed_generation(&t, None, ""),
            0,
            "フォーカスが無いのに受けた"
        );
        assert_eq!(armed_generation(&t, Some(2), ""), 0, "別の欄で受けた");
    }

    /// 出入り・ヒントの立て直し・画面の作り直しで世代が進み、前の欄で出た候補の値を受けない。
    #[test]
    fn reentry_or_next_hint_moves_generation() {
        let mut t = sent_tracker();
        let g = t.generation;
        track(&mut t, None, |_, _| true);
        assert_eq!(armed_generation(&t, Some(1), ""), 0, "外れた欄で受けた");
        track(&mut t, FIELD, |_, _| true);
        let reentered = armed_generation(&t, Some(1), "");
        assert!(reentered != 0 && reentered != g, "入り直す前の世代で受けた");

        apply_hint(&mut t, false);
        assert_eq!(
            armed_generation(&t, Some(1), ""),
            0,
            "ヒントを下ろした後に受けた"
        );
        apply_hint(&mut t, true);
        track(&mut t, FIELD, |_, _| true);
        assert!(armed_generation(&t, Some(1), "") > reentered);

        let before = t.generation;
        drop_hint(&mut t, |_| Some(RESULT_OK));
        apply_hint(&mut t, true);
        track(&mut t, FIELD, |_, _| true);
        assert!(armed_generation(&t, Some(1), "") > before);
    }

    /// 矩形だけが変わっても世代（仮想 id）は変えず、動く前に出た候補の値も受ける。
    #[test]
    fn rect_only_change_keeps_virtual_id() {
        let mut t = sent_tracker();
        let g = t.generation;
        let moved = Some(Field {
            id: 1,
            rect: [0, 300, 10, 10],
        });
        let mut sent = Vec::new();
        track(&mut t, moved, |f, g| {
            sent.push((f, g));
            true
        });
        assert_eq!(sent, vec![(moved, g)], "矩形を同じ世代で伝え直していない");
        assert_eq!(armed_generation(&t, Some(1), ""), g);
    }

    /// 入り直す・別の欄へ移ると仮想 id が変わり、前の世代の id に届いた値は受けない（受け皿は今の id だけを読む）。
    #[test]
    fn stale_virtual_id_is_not_armed() {
        let mut t = sent_tracker();
        let stale = virtual_id(t.generation);
        track(&mut t, None, |_, _| true);
        track(&mut t, FIELD, |_, _| true);
        let armed = virtual_id(armed_generation(&t, Some(1), ""));
        assert_ne!(armed, stale, "入り直す前の仮想 id の値を受けた");

        let other = Some(Field {
            id: 2,
            rect: [0, 0, 10, 10],
        });
        track(&mut t, other, |_, _| true);
        assert_ne!(
            virtual_id(armed_generation(&t, Some(2), "")),
            armed,
            "別の欄で前の id の値を受けた"
        );
    }

    /// 仮想 id は 0（受けない）にならず、続く世代で重ならない。
    #[test]
    fn virtual_id_is_nonzero_and_moves() {
        for g in [0, 1, 2, i32::MAX as u64 - 1, i32::MAX as u64, u64::MAX] {
            assert_ne!(virtual_id(g), 0);
            assert_ne!(virtual_id(g), virtual_id(g.wrapping_add(1)));
        }
    }

    /// 変わったときだけ受け皿へ渡し、失敗したら次で渡し直す。
    #[test]
    fn arm_sends_only_changes() {
        let mut t = Tracker::default();
        let mut sent = Vec::new();
        for g in [2, 2, 0, 0] {
            arm(&mut t, g, |g| {
                sent.push(g);
                true
            });
        }
        assert_eq!(sent, vec![2, 0]);
        arm(&mut t, 3, |_| false);
        assert_eq!(t.armed, 0);
        arm(&mut t, 3, |_| true);
        assert_eq!(t.armed, 3);
    }
}

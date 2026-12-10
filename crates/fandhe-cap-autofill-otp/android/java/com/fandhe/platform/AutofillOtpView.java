package com.fandhe.platform;

import android.annotation.TargetApi;
import android.app.Activity;
import android.content.Context;
import android.graphics.Rect;
import android.os.Build;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.util.SparseArray;
import android.view.MotionEvent;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewStructure;
import android.view.autofill.AutofillManager;
import android.view.autofill.AutofillValue;
import android.widget.EditText;

import com.google.androidgamesdk.gametextinput.InputConnection;

import java.util.HashMap;
import java.util.Map;

// 描画面の上に重ねる自動入力の受け皿 View（docs/architecture/android-autofill-virtual-view.md 4 節）。
// 描画も入力の消費もせず、ヒントが立っている間だけ `smsOTPCode` の仮想ノードを 1 つ OS へ見せる。
// Rust の `src/android.rs` が描画スレッドから static の `setHint` / `setField` を JNI で呼び、View の操作は
// UI スレッドへ渡す。受け皿は `AutofillOtpLifecycle` が生成時に描画面の兄弟として足し、破棄時に外す。
// API 25 以下と、描画面が見つからない Activity には足さない（`setHint` は RESULT_UNSUPPORTED）。
// OS が `autofill` で渡す値は持たず、UI スレッドで GameTextInput の入力欄が空のときだけ書く。値はログに出さない。
@TargetApi(Build.VERSION_CODES.O)
final class AutofillOtpView extends View {
    // 結果コード。SSOT はここで、Rust 側 `android.rs::decode` が同じ値で写像する。
    static final int RESULT_OK = 0;
    static final int RESULT_UNSUPPORTED = 1;

    // androidx の `HintConstants.AUTOFILL_HINT_SMS_OTP` と同じ文字列（androidx.autofill は足さない）。
    private static final String[] HINTS = {"smsOTPCode"};
    // 受ける値の上限（UTF-16 単位）。超える値は切り詰めずに捨てる。
    private static final int CODE_MAX_UNITS = 64;

    // Activity ごとの受け皿。値の View が Activity を参照するので、`detach` で明示的に外す。
    // 描画スレッドと UI スレッドの両方から引くので同期化する。
    private static final Map<Activity, AutofillOtpView> VIEWS = new HashMap<>();

    private final SurfaceView surface;
    // 値を受けてよい仮想 id（0 は受けない）。描画スレッドの `setArmed` が書き、UI スレッドの `autofill` が読む。
    private volatile int armedId;

    // 以下は UI スレッド専用。`field` は受け皿 View 基準の px。`fieldId` は Rust が世代から作る今の仮想 id で、
    // 欄に入り直すたびに変わり、矩形だけの変化では変わらない（設計書 5.1 節）。`enteredId` は enter した id（0 は未入場）。
    private boolean hint;
    private boolean hasField;
    private int enteredId;
    private final Rect field = new Rect();
    private int fieldId;

    private AutofillOtpView(Context context, SurfaceView surface) {
        super(context);
        this.surface = surface;
        setWillNotDraw(true);
        setClickable(false);
        setFocusable(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
    }

    // UI スレッド（`Activity.onCreate` の中）。GameActivity は super.onCreate より前に描画面を content へ付けている。
    static void attach(Activity activity) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return;
        }
        SurfaceView surface = findSurface(activity.findViewById(android.R.id.content));
        if (surface == null || !(surface.getParent() instanceof ViewGroup)) {
            return;
        }
        AutofillOtpView view = new AutofillOtpView(activity, surface);
        // 描画面と同じ位置・大きさにする（矩形を描画面の座標のまま使うため）。後に足すので描画面より手前に来る。
        ((ViewGroup) surface.getParent()).addView(view, new ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        synchronized (VIEWS) {
            VIEWS.put(activity, view);
        }
    }

    // UI スレッド（`Activity.onDestroy`）。
    static void detach(Activity activity) {
        AutofillOtpView view;
        synchronized (VIEWS) {
            view = VIEWS.remove(activity);
        }
        if (view == null) {
            return;
        }
        view.exit();
        if (view.getParent() instanceof ViewGroup) {
            ((ViewGroup) view.getParent()).removeView(view);
        }
    }

    // JNI（描画スレッド）から。受け皿が無ければ RESULT_UNSUPPORTED。反映は UI スレッドで後から行う。
    // 下ろすときは値の受け付けだけすぐ止める（反映までに届く値を捨てる。`setArmed` と同じ理由）。
    static int setHint(Activity activity, boolean on) {
        AutofillOtpView view = get(activity);
        if (view == null) {
            return RESULT_UNSUPPORTED;
        }
        if (!on) {
            view.armedId = 0;
        }
        activity.runOnUiThread(() -> view.applyHint(on));
        return RESULT_OK;
    }

    // JNI（描画スレッド）から。編集中の欄の矩形（受け皿 View 基準の px）。`present = false` は欄から外れた。
    // `virtualId` はこの欄の仮想 id（0 以外）。enter・exit・構造・`autofill` の照合に使う。
    static void setField(Activity activity, boolean present, int virtualId,
            int left, int top, int width, int height) {
        AutofillOtpView view = get(activity);
        if (view != null) {
            activity.runOnUiThread(
                    () -> view.applyField(present, virtualId, left, top, width, height));
        }
    }

    // JNI（描画スレッド）から。Rust が欄のフォーカスと欄の値が空かを見て、値を受けてよい仮想 id を渡す（0 は受けない）。
    // UI スレッドへ渡さずにすぐ書く（欄を離れたフレームで、後から届く値を捨てるため）。
    static void setArmed(Activity activity, int virtualId) {
        AutofillOtpView view = get(activity);
        if (view != null) {
            view.armedId = virtualId;
        }
    }

    private static AutofillOtpView get(Activity activity) {
        synchronized (VIEWS) {
            return VIEWS.get(activity);
        }
    }

    private static SurfaceView findSurface(View root) {
        if (root instanceof SurfaceView) {
            return (SurfaceView) root;
        }
        if (root instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) root;
            for (int i = 0; i < group.getChildCount(); i++) {
                SurfaceView found = findSurface(group.getChildAt(i));
                if (found != null) {
                    return found;
                }
            }
        }
        return null;
    }

    // ヒントを下ろすと欄も忘れる（Rust 側も送った欄を忘れ、次に立てたとき今の欄を送り直す）。
    private void applyHint(boolean on) {
        if (hint == on) {
            return;
        }
        exit();
        hint = on;
        hasField = false;
        field.setEmpty();
        setImportantForAutofill(on
                ? IMPORTANT_FOR_AUTOFILL_YES
                : IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
    }

    // 欄の出入りと移動。移動も exit → enter で伝え直す。同じ id の enter だけでは OS が矩形を更新しない（5.1 節）。
    private void applyField(boolean present, int virtualId,
            int left, int top, int width, int height) {
        if (!hint) {
            return;
        }
        exit();
        if (present && virtualId != fieldId) {
            // 新しい id は新しいセッションで始める。続きのセッションでは OS が矩形を記録しない（5.1 節）。
            AutofillManager manager = getContext().getSystemService(AutofillManager.class);
            if (manager != null) {
                manager.cancel();
            }
        }
        hasField = present;
        fieldId = virtualId;
        if (present) {
            field.set(left, top, left + width, top + height);
            enter();
        } else {
            field.setEmpty();
        }
    }

    private void enter() {
        AutofillManager manager = getContext().getSystemService(AutofillManager.class);
        if (manager == null) {
            return;
        }
        // `notifyViewEntered` の矩形は画面基準。
        int[] origin = new int[2];
        getLocationOnScreen(origin);
        Rect bounds = new Rect(field);
        bounds.offset(origin[0], origin[1]);
        manager.notifyViewEntered(this, fieldId, bounds);
        enteredId = fieldId;
    }

    // enter したときと同じ id で exit する。
    private void exit() {
        if (enteredId == 0) {
            return;
        }
        int id = enteredId;
        enteredId = 0;
        AutofillManager manager = getContext().getSystemService(AutofillManager.class);
        if (manager != null) {
            manager.notifyViewExited(this, id);
        }
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        return false; // タッチは下の描画面へ渡す。
    }

    // 利用者が候補を選ぶと OS が UI スレッドで呼ぶ。IME の編集も同じ UI スレッドで走るため、入力欄が空かの確認と
    // 書き込みの間に IME の文字は入らない。egui へは打鍵と同じく入口の差分で届く。
    // 今の仮想 id の値だけを読む。前の世代の id に届いた値（入り直す前の候補への応答）は捨てる。
    @Override
    public void autofill(SparseArray<AutofillValue> values) {
        int armed = armedId;
        if (!hint || !hasField || armed == 0 || armed != fieldId) {
            return;
        }
        AutofillValue value = values.get(armed);
        if (value == null || !value.isText()) {
            return;
        }
        String text = value.getTextValue().toString();
        InputConnection input = inputConnection();
        Editable editable = input == null ? null : input.getEditable();
        if (text.isEmpty() || text.length() > CODE_MAX_UNITS
                || editable == null || editable.length() != 0) {
            return;
        }
        editable.append(text);
        Selection.setSelection(editable, editable.length());
        // `endBatchEdit` が今の文字列を GameActivity（Rust の `text_input_state()`）へ渡す。
        // `commitText` と `setState` は値をログに出すため使わない。`restartInput` で IME 側の文字列も揃える。
        input.endBatchEdit();
        input.restartInput();
    }

    // GameActivity の描画面が持つ GameTextInput の接続。ソフトキーボードが出ていなければ null。
    // GameActivity の `onCreateInputConnection(null)` は持っている接続を返すだけで作り直さない。
    private InputConnection inputConnection() {
        android.view.inputmethod.InputConnection connection = surface.onCreateInputConnection(null);
        return connection instanceof InputConnection ? (InputConnection) connection : null;
    }

    // 今の仮想 id で出す。ヒントか欄が無ければ出さない（ヒントの無い間は `importantForAutofill` でも外れる）。
    // 入力中の値（`setAutofillValue`）は載せない。
    @Override
    public void onProvideAutofillVirtualStructure(ViewStructure structure, int flags) {
        if (!hint || !hasField) {
            return;
        }
        structure.setChildCount(1);
        ViewStructure child = structure.newChild(0);
        child.setAutofillId(structure.getAutofillId(), fieldId);
        child.setAutofillType(AUTOFILL_TYPE_TEXT);
        child.setAutofillHints(HINTS);
        child.setClassName(EditText.class.getName());
        child.setInputType(InputType.TYPE_CLASS_NUMBER);
        child.setDataIsSensitive(true);
        child.setVisibility(View.VISIBLE);
        // 受け皿自体はフォーカスを持たないため、編集中の欄であることを構造で示す。
        child.setFocused(true);
        child.setDimens(field.left, field.top, 0, 0, field.width(), field.height());
    }
}

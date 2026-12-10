package com.fandhe.platform;

import android.annotation.TargetApi;
import android.app.Activity;
import android.content.Context;
import android.graphics.Rect;
import android.os.Build;
import android.text.InputType;
import android.util.SparseArray;
import android.view.MotionEvent;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewStructure;
import android.view.autofill.AutofillManager;
import android.view.autofill.AutofillValue;
import android.widget.EditText;

import java.util.HashMap;
import java.util.Map;

// 描画面の上に重ねる自動入力の受け皿 View（docs/architecture/android-autofill-virtual-view.md 4 節）。
// 描画も入力の消費もせず、ヒントが立っている間だけ `smsOTPCode` の仮想ノードを 1 つ OS へ見せる。
// Rust の `src/android.rs` が描画スレッドから static の `setHint` / `setField` を JNI で呼び、View の操作は
// UI スレッドへ渡す。受け皿は `AutofillOtpLifecycle` が生成時に描画面の兄弟として足し、破棄時に外す。
// API 25 以下と、描画面が見つからない Activity には足さない（`setHint` は RESULT_UNSUPPORTED）。
// OS が `autofill` で渡す値は持たずに Rust へ渡し、入力欄へ書くかは Rust が決める。値はログに出さない。
@TargetApi(Build.VERSION_CODES.O)
final class AutofillOtpView extends View {
    // 結果コード。SSOT はここで、Rust 側 `android.rs::decode` が同じ値で写像する。
    static final int RESULT_OK = 0;
    static final int RESULT_UNSUPPORTED = 1;

    private static final int VIRTUAL_ID = 1;
    // androidx の `HintConstants.AUTOFILL_HINT_SMS_OTP` と同じ文字列（androidx.autofill は足さない）。
    private static final String[] HINTS = {"smsOTPCode"};

    // Activity ごとの受け皿。値の View が Activity を参照するので、`detach` で明示的に外す。
    // 描画スレッドと UI スレッドの両方から引くので同期化する。
    private static final Map<Activity, AutofillOtpView> VIEWS = new HashMap<>();

    // 以下は UI スレッド専用。`field` は受け皿 View 基準の px、`fieldGeneration` は Rust が欄ごとに進める世代。
    private boolean hint;
    private boolean hasField;
    private boolean entered;
    private final Rect field = new Rect();
    private long fieldGeneration;

    private AutofillOtpView(Context context) {
        super(context);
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
        AutofillOtpView view = new AutofillOtpView(activity);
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
    static int setHint(Activity activity, boolean on) {
        AutofillOtpView view = get(activity);
        if (view == null) {
            return RESULT_UNSUPPORTED;
        }
        activity.runOnUiThread(() -> view.applyHint(on));
        return RESULT_OK;
    }

    // JNI（描画スレッド）から。編集中の欄の矩形（受け皿 View 基準の px）。`present = false` は欄から外れた。
    // `generation` は値と一緒に Rust へ返し、欄が変わった後に届いた値を Rust が捨てるのに使う。
    static void setField(Activity activity, boolean present, long generation,
            int left, int top, int width, int height) {
        AutofillOtpView view = get(activity);
        if (view != null) {
            activity.runOnUiThread(
                    () -> view.applyField(present, generation, left, top, width, height));
        }
    }

    // 値と、値を受けた欄の世代を Rust の `android.rs` へ渡す（UI スレッドから）。
    private static native void nativeOnAutofill(long generation, String value);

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

    // 欄の出入りと移動。移動は出てから入り直す（OS が候補の位置を矩形から決めるため）。
    private void applyField(boolean present, long generation,
            int left, int top, int width, int height) {
        if (!hint) {
            return;
        }
        exit();
        hasField = present;
        fieldGeneration = generation;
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
        manager.notifyViewEntered(this, VIRTUAL_ID, bounds);
        entered = true;
    }

    private void exit() {
        if (!entered) {
            return;
        }
        entered = false;
        AutofillManager manager = getContext().getSystemService(AutofillManager.class);
        if (manager != null) {
            manager.notifyViewExited(this, VIRTUAL_ID);
        }
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        return false; // タッチは下の描画面へ渡す。
    }

    // 利用者が候補を選ぶと OS が UI スレッドで呼ぶ。ヒントと欄があるときの文字列の値だけを渡す。
    @Override
    public void autofill(SparseArray<AutofillValue> values) {
        if (!hint || !hasField) {
            return;
        }
        AutofillValue value = values.get(VIRTUAL_ID);
        if (value == null || !value.isText()) {
            return;
        }
        nativeOnAutofill(fieldGeneration, value.getTextValue().toString());
    }

    // ヒントの無い間は `importantForAutofill` で構造ごと外れるが、念のためここでも出さない。
    // 入力中の値（`setAutofillValue`）は載せない。
    @Override
    public void onProvideAutofillVirtualStructure(ViewStructure structure, int flags) {
        if (!hint) {
            return;
        }
        structure.setChildCount(1);
        ViewStructure child = structure.newChild(0);
        child.setAutofillId(structure.getAutofillId(), VIRTUAL_ID);
        child.setAutofillType(AUTOFILL_TYPE_TEXT);
        child.setAutofillHints(HINTS);
        child.setClassName(EditText.class.getName());
        child.setInputType(InputType.TYPE_CLASS_NUMBER);
        child.setDataIsSensitive(true);
        child.setVisibility(View.VISIBLE);
        // 受け皿自体はフォーカスを持たないため、編集中の欄であることを構造で示す。
        child.setFocused(hasField);
        child.setDimens(field.left, field.top, 0, 0, field.width(), field.height());
    }
}

// GameActivity サブクラス（TASK-9.3-S1 / REQ-9 / M4）。
//
// android-activity（"android-game-activity" feature、crates/fandhe-gallery・
// fandhe-winit-ime の Cargo.toml 参照）は GameActivity バックエンドを使うが、
// GameActivity 自体は Java/Kotlin 側でサブクラス化しないと動作しない
// （com.google.androidgamesdk.GameActivity は抽象的な起動口のみを提供し、
// NativeActivity と異なりネイティブライブラリの自動ロードを行わない。
// developer.android.com/games/agdk/game-activity/get-started の
// 「Implement GameActivity in your game」節。
// 決定記録: docs/architecture/android-activity-method.md）。
//
// 本クラスの責務は「ライブラリロードの宣言」と生成時に入力欄の状態を空で 1 回流すこと、描画面の既定のフォーカス強調を切ること、a11y 無効時のイベント遮断、
// 破棄時に共通層の終了の入口を呼ぶことだけ。
// 機能の JNI 入口と Activity への参加は、各機能 crate の Java（static 入口と非公開 provider）が持つためここには無い。
// window insets 中継は共通層 `HostInsets` が持つ。
// これ以外の実描画・入力処理はすべて cdylib 側（fandhe-gallery が公開する
// android_main、crates/fandhe-gallery/src/lib.rs 参照）に委譲する
// （Java/Kotlin コードを最小限に保つ方針）。
// AndroidManifest.xml の android:name はこのクラスを指す。
package com.fandhe.platform;

import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.IntentFilter;
import android.content.IntentSender;
import android.content.SharedPreferences;
import android.icu.text.BreakIterator;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.os.VibratorManager;
import android.provider.CalendarContract;
import android.provider.DocumentsContract;
import android.view.DragAndDropPermissions;
import android.view.DragEvent;
import android.view.Surface;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewParent;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityManager;
import com.google.androidgamesdk.GameActivity;
import java.util.Calendar;
import java.util.GregorianCalendar;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.atomic.AtomicInteger;

public class MainActivity extends GameActivity {
    static {
        // ライブラリ名は AndroidManifest.xml の android.app.lib_name meta-data
        // （値 "fandhe_gallery"）および crates/fandhe-gallery/Cargo.toml の
        // [lib] name と一致させること（3 箇所の SSOT はこのライブラリ名文字列）。
        System.loadLibrary("fandhe_gallery");
    }

    @Override
    protected void onStart() {
        super.onStart();
    }


    // 機能は、機能 crate が JNI の入口（static）と Activity への参加（非公開 provider）を持つため、
    // ここには何も書かない（docs/architecture/consumer-app-structure.md §Android の MainActivity）。

    /**
     * a11y 無効時の accesskit イベント送信を親 View で止める。
     *
     * <p>役割: accesskit_android は `send_completed_event` で UI スレッドから
     * `host.getParent().requestSendAccessibilityEvent` を呼び、結果を `unwrap()` する。a11y
     * サービスが一時接続して adapter が活性化したまま a11y が OFF に戻ると、Android が
     * `IllegalStateException("Accessibility off")` を投げ、Rust の panic（SIGABRT）になる。
     * host（`mSurfaceView`）の親 FrameLayout で、Android 標準の `View.sendAccessibilityEvent`
     * と同じ `isEnabled()` 確認を行い、無効なら false を返して親への伝播（例外）を断つ。
     *
     * <p>守備範囲: UI スレッド直列・1 プロセス内。a11y OFF 中のイベント破棄は Android 標準と
     * 同じ扱い。upstream の accesskit_android が修正されたら外す。イベント内容はログに出さない。
     */
    private void installAccessibilityOffGuard() {
        ViewParent parent = mSurfaceView != null ? mSurfaceView.getParent() : null;
        if (!(parent instanceof ViewGroup)) {
            return;
        }
        final AccessibilityManager a11y = getSystemService(AccessibilityManager.class);
        ((ViewGroup) parent).setAccessibilityDelegate(new View.AccessibilityDelegate() {
            @Override
            public boolean onRequestSendAccessibilityEvent(
                    ViewGroup host, View child, AccessibilityEvent event) {
                if (a11y != null && !a11y.isEnabled()) {
                    return false;
                }
                return super.onRequestSendAccessibilityEvent(host, child, event);
            }
        });
    }

    // 入力欄の状態を空で 1 回流し、GameTextInput の文字列を NULL でなくする。IME の状態が届くまで NULL のままだと、
    // android-activity 0.6.1 の `text_input_state()` が NULL を slice にして UB になる（fandhe の poll_soft_keyboard が読む）。
    // 描画の最初のフレームはこの後の surfaceCreated より後なので、Rust が読むのは必ずこの後。殻の MainActivity も同じ。
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        stateChanged(new com.google.androidgamesdk.gametextinput.State("", 0, 0, -1, -1), false);
        disableFocusHighlight();
        installAccessibilityOffGuard();
    }

    // 描画面に OS の既定のフォーカス強調（白の半透明）を重ねさせない。面は画面全体で 1 つの View のため、キー操作の後に
    // 起動すると、キーボードが出たときなどに画面全体が明るくなる。項目ごとのフォーカスは egui が描く。殻の MainActivity も同じ。
    private void disableFocusHighlight() {
        if (mSurfaceView != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            mSurfaceView.setDefaultFocusHighlightEnabled(false);
        }
    }

    // 破棄ではプロセスを終わらせる。GameActivity の onDestroy が UI スレッドで止まるため、super より前に
    // 共通層の終了の入口を呼ぶ（docs/architecture/android-process-lifecycle.md）。
    @Override
    protected void onDestroy() {
        FeatureLifecycleProvider.endHostProcess(this);
        super.onDestroy();
    }

    // WorkManager の `Operation`（背景アップロードの予約・取り消し）の結果を、確定するまで待つ。
    // 待ち上限を設けると、上限を過ぎた後に操作が確定して戻り値と実際の予約が
    // 食い違い、取り消しで巻き戻そうとすると置き換え前の予約まで失う。
    // 呼び出し元（Rust 側 `AndroidBackgroundTask`）は UI スレッド外の
    // 作業スレッドから呼ぶため、無期限に待っても画面は固まらない（システムトレイと
    // 同じ判断）。割込みでも中断せず
    // 確定まで待ち、割込み状態は最後に戻す。戻り値: 0 = 成功、1 = 失敗。
    static int awaitOperation(androidx.work.Operation operation) {
        boolean interrupted = false;
        try {
            while (true) {
                try {
                    operation.getResult().get();
                    return 0;
                } catch (InterruptedException e) {
                    interrupted = true;
                } catch (ExecutionException | RuntimeException e) {
                    return 1;
                }
            }
        } finally {
            if (interrupted) {
                Thread.currentThread().interrupt();
            }
        }
    }
}

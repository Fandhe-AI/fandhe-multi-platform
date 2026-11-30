package com.fandhe.platform;

import androidx.activity.ComponentActivity;

import java.lang.ref.WeakReference;

// `InAppBrowserHelper` が Activity を強く握らないことの JVM 上の確認（tests/activity_ref.rs が回す）。
// 失敗は非 0 で終える。
public final class InAppBrowserActivityRefCheck {
    public static void main(String[] args) {
        // detach が来ない（破棄の通知が届かない）まま参照が消えた Activity は回収される（#755）。
        // helper が強参照で持つと、HELPERS の値が鍵を握り続けて回収されない。
        WeakReference<ComponentActivity> ref = attachAndDrop();
        for (int i = 0; i < 100 && ref.get() != null; i++) {
            System.gc();
        }
        if (ref.get() != null) {
            System.err.println("FAILED: attach した Activity が helper に握られたまま回収されない");
            System.exit(1);
        }
    }

    private static WeakReference<ComponentActivity> attachAndDrop() {
        ComponentActivity activity = new ComponentActivity();
        InAppBrowserHelper.attach(activity);
        return new WeakReference<>(activity);
    }
}

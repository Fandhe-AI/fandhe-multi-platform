package com.fandhe.platform;

import android.os.Bundle;

import androidx.activity.ComponentActivity;

// environment-sensors が Activity のライフサイクルへ参加するための非公開 ContentProvider。
// 宣言は `fandhe-cap-environment-sensors` の Cargo.toml（`android.components`）にあり、OS がプロセス開始時に生成する。
// 実処理は `EnvironmentSensorsHelper` に任せる（仕組みは `FeatureLifecycleProvider` 参照）。
//
// Started / Stopped / Resumed / Paused は `super.onXxx()` の中で届く。helper の状態は main thread の同じ経路で冪等に決まり、`super` に対する前後の違いで結果は変わらない。
public final class EnvironmentSensorsLifecycle extends FeatureLifecycleProvider {
    @Override
    protected void onHostCreated(ComponentActivity activity, Bundle savedInstanceState) {
        EnvironmentSensorsHelper.attach(activity);
    }

    @Override
    protected void onHostResumed(ComponentActivity activity) {
        EnvironmentSensorsHelper.resumed(activity);
    }

    @Override
    protected void onHostPaused(ComponentActivity activity) {
        EnvironmentSensorsHelper.paused(activity);
    }

    @Override
    protected void onHostDestroyed(ComponentActivity activity) {
        EnvironmentSensorsHelper.detach(activity);
    }
}

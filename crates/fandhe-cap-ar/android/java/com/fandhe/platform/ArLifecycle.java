package com.fandhe.platform;

import android.os.Bundle;

import androidx.activity.ComponentActivity;

// ar が Activity のライフサイクルへ参加するための非公開 ContentProvider（Issue #1702）。
// 宣言は `fandhe-cap-ar` の Cargo.toml（`android.components`）にあり、OS がプロセス開始時に生成する。
// 実処理は `ArHelper` に任せる（仕組みは `FeatureLifecycleProvider` 参照）。許可の launcher は `attach`
// （`Activity.onCreate` の中、STARTED より前）で登録する。ホストの破棄ではプロセスごと終わるため
// （docs/architecture/android-process-lifecycle.md 2.3 節）、破棄では表から外すだけにする。
public final class ArLifecycle extends FeatureLifecycleProvider {
    @Override
    protected void onHostCreated(ComponentActivity activity, Bundle savedInstanceState) {
        ArHelper.attach(activity);
    }

    @Override
    protected void onHostResumed(ComponentActivity activity) {
        ArHelper.resumed(activity);
    }

    @Override
    protected void onHostPaused(ComponentActivity activity) {
        ArHelper.paused(activity);
    }

    @Override
    protected void onHostDestroyed(ComponentActivity activity) {
        ArHelper.detach(activity);
    }
}

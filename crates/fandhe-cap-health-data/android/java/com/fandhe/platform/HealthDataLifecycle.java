package com.fandhe.platform;

import android.os.Bundle;

import androidx.activity.ComponentActivity;

// health-data が Activity のライフサイクルへ参加するための非公開 ContentProvider。
// 宣言は `fandhe-cap-health-data` の Cargo.toml（`android.components`）にあり、OS がプロセス開始時に生成する。
// 実処理は `HealthDataHelper` に任せる（仕組みは `FeatureLifecycleProvider` 参照）。
// 許可ダイアログのランチャーは `attach`（`Activity.onCreate` の中、STARTED より前）で登録する。
//
// Destroyed は `Activity.onDestroy()` の中、つまり `super.onDestroy()` の中で届く。
// 保留中の要求を 1 度だけ FAILED で確定する処理で、`super` との前後で結果は変わらない。
public final class HealthDataLifecycle extends FeatureLifecycleProvider {
    @Override
    protected void onHostCreated(ComponentActivity activity, Bundle savedInstanceState) {
        HealthDataHelper.attach(activity);
    }

    @Override
    protected void onHostDestroyed(ComponentActivity activity) {
        HealthDataHelper.detach(activity);
    }
}

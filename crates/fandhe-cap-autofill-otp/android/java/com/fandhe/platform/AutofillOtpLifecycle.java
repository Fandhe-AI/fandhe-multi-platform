package com.fandhe.platform;

import android.os.Bundle;

import androidx.activity.ComponentActivity;

// autofill-otp が Activity のライフサイクルへ参加するための非公開 ContentProvider。
// 宣言は `fandhe-cap-autofill-otp` の Cargo.toml（`android.components`）にあり、OS がプロセス開始時に生成する。
// 受け皿 View を生成時に足し、破棄時に外す（`AutofillOtpView`、仕組みは `FeatureLifecycleProvider` 参照）。
public final class AutofillOtpLifecycle extends FeatureLifecycleProvider {
    @Override
    protected void onHostCreated(ComponentActivity activity, Bundle savedInstanceState) {
        AutofillOtpView.attach(activity);
    }

    @Override
    protected void onHostDestroyed(ComponentActivity activity) {
        AutofillOtpView.detach(activity);
    }
}

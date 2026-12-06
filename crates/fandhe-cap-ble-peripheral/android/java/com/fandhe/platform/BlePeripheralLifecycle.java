package com.fandhe.platform;

import android.os.Bundle;

import androidx.activity.ComponentActivity;

// ble-peripheral が Activity のライフサイクルへ参加するための非公開 ContentProvider。
// 宣言は `fandhe-cap-ble-peripheral` の Cargo.toml（`android.components`）にあり、OS がプロセス開始時に生成する。
// 実処理は `BlePeripheralHelper` に任せる（仕組みは `FeatureLifecycleProvider` 参照）。許可ダイアログのランチャーは `attach`（`Activity.onCreate` の中、STARTED より前）で登録する。
//
// Stopped は `Activity.onStop()` の中（`super.onStop()` の中）で届くので、`isChangingConfigurations()` などの判定はそのまま読める。破棄では直後にプロセスが終わり、残った公開と GATT サーバーは OS が解放する。
public final class BlePeripheralLifecycle extends FeatureLifecycleProvider {
    @Override
    protected void onHostCreated(ComponentActivity activity, Bundle savedInstanceState) {
        BlePeripheralHelper.attach(activity);
    }

    @Override
    protected void onHostStopped(ComponentActivity activity) {
        BlePeripheralHelper.stopped(activity);
    }

    @Override
    protected void onHostDestroyed(ComponentActivity activity) {
        BlePeripheralHelper.detach(activity);
    }
}

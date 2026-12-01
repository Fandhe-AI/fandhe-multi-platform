package com.fandhe.platform;

import android.os.Bundle;

import androidx.activity.ComponentActivity;

// file-association が Activity のライフサイクルへ参加するための非公開 ContentProvider（Issue #451、共通層の口は #1325）。
// 宣言は `fandhe-cap-file-association` の Cargo.toml（`android.components`）にあり、OS が本体プロセスの開始時に生成する
// （読み手の `:fileread` プロセスには生成されない）。利用者の `MainActivity` には何も書かせない。
//
// Intent の配送は共通層の `deliverIntents`（起動時は再生成・履歴起動で配らない、起動中は `onNewIntent`）に任せる。
// 守らない範囲: プロセスの死後の再表示と、待ち行列にあった要求（設計 docs §8）。
public final class FileAssociationLifecycle extends FeatureLifecycleProvider {
    @Override
    protected void onHostCreated(ComponentActivity activity, Bundle savedInstanceState) {
        deliverIntents(activity, savedInstanceState, intent -> FileAssociationHelper.deliver(activity, intent));
    }
}

// パッケージ名は `com.fandhe.coldstart.nativeapp`（`native` ではなく `nativeapp`）とする。
// `native` は Java の予約キーワードであり、AGP が namespace 検証で
// 「有効な Java パッケージ名ではない」として拒否するため
// （本環境で実際に `gradle assembleRelease` 実行時にエラーを確認した）。
package com.fandhe.coldstart.nativeapp

import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import java.io.File

/**
 * TASK-5.1（REQ-5 / M4）: Android コールドスタート計測用ネイティブ SDK
 * 比較アプリのエントリ Activity。
 *
 * `fandhe_core::sample_screen()`（`crates/fandhe-core/src/ui/sample.rs`）と同じ
 * 画面の題・見出し・テキスト入力・ボタン 2 種・リスト・カウント表示を Jetpack Compose で
 * 再現する。`scripts/android/measure-cold-start.sh` は本 Activity のコールドスタートを
 * `adb shell am start -W -S` の `TotalTime`（OS 側メトリクス）で計測する。
 * Flutter・fandhe との比較（`benchmarks/README.md`）向けには、最初のフレームの後に
 * 時刻を cache の `first_frame_epoch_ms` へ 1 度だけ書く（[SampleScreen]）。
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            MaterialTheme {
                Surface(modifier = Modifier.fillMaxSize()) {
                    SampleScreen()
                }
            }
        }
    }
}

/**
 * `sample_screen()` の状態（`memo` / `count` / `items`）と対応する UI 構成。
 * fandhe 実装（egui 経由の描画）と要素数・状態遷移の複雑さを揃え、計測の公平性を保つ。
 */
@Composable
private fun SampleScreen() {
    var memo by remember { mutableStateOf("") }
    var count by remember { mutableStateOf(0) }
    var items by remember { mutableStateOf(listOf<String>()) }
    val context = LocalContext.current

    // 最初の構成の後のフレームで 1 度だけ、時刻（UNIX 時刻の ms）を cache に書く
    // （3 種のアプリで同じ契約。benchmarks/README.md）。書けなくてもアプリは止めない。
    LaunchedEffect(Unit) {
        runCatching {
            val ms = System.currentTimeMillis().toString()
            // 実機では release のアプリの cache を adb から読めないため、同じ値を logcat にも出す。
            Log.i("first_frame_mark", ms)
            File(context.cacheDir, "first_frame_epoch_ms").writeText(ms)
        }.onFailure { Log.w("first_frame_mark", "印を書けない", it) }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(text = "サンプル画面", style = MaterialTheme.typography.headlineSmall)
        Text(text = "代表 1 画面サンプル")
        OutlinedTextField(
            value = memo,
            onValueChange = { memo = it },
            label = { Text("メモ") },
        )
        Button(onClick = { count += 1 }) {
            Text("カウントを増やす")
        }
        Button(onClick = { items = items + "item-${items.size + 1}" }) {
            Text("項目を追加")
        }
        LazyColumn {
            items(items) { item ->
                Text(text = item)
            }
        }
        Text(text = "カウント: $count")
    }
}

package com.fandhe.platform;

import java.util.HashSet;
import java.util.Set;

// audio-session の Android で、解除に失敗した購読の id の記録（Issue #1336）。`AudioSessionHelper` だけが使う。
// その id の stop は解除の失敗（1）を返す。失敗が重なっても前の記録を消さないよう、失敗ごとに 1 件ずつ持つ。
// helper が HELPERS から消えた後も stop が読めるよう static に持つ（id は Rust 側で単調増加するので
// Activity 間で衝突しない）。android.* に依存しないので JVM の試験（tests/lost_ids.rs）から直接呼べる。
// 項目は stop が読んだときに消える。stop が来ない id は残るが、解除の失敗ごとに long 1 つで、プロセスの寿命で消える。
final class AudioSessionLostIds {
    private static final Set<Long> IDS = new HashSet<>();

    private AudioSessionLostIds() {}

    static synchronized void mark(long id) {
        IDS.add(id);
    }

    // id が解除に失敗した購読なら記録を消して true。
    static synchronized boolean take(long id) {
        return IDS.remove(id);
    }
}

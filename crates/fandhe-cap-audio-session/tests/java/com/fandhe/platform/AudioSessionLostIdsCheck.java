package com.fandhe.platform;

// `AudioSessionLostIds` の JVM 上の確認（tests/lost_ids.rs が javac・java で回す）。失敗は非 0 で終える。
public final class AudioSessionLostIdsCheck {
    public static void main(String[] args) {
        // 2 つの購読の解除が続けて失敗しても、どちらの stop も失敗を返す（#1336）。
        AudioSessionLostIds.mark(11L);
        AudioSessionLostIds.mark(12L);
        check(AudioSessionLostIds.take(11L), "前の失敗の記録が後の失敗で消えた");
        check(AudioSessionLostIds.take(12L), "後の失敗の記録が無い");
        // 読んだ記録は消える（同じ id の 2 回目の stop は成功）。
        check(!AudioSessionLostIds.take(11L), "読んだ記録が残っている");
        // 記録の無い id は成功。
        check(!AudioSessionLostIds.take(13L), "記録の無い id を失敗にした");
    }

    private static void check(boolean ok, String message) {
        if (!ok) {
            System.err.println("FAILED: " + message);
            System.exit(1);
        }
    }
}

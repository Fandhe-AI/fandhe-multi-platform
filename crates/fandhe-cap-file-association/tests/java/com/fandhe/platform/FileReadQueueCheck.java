package com.fandhe.platform;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

// `FileReadQueue` の状態遷移の JVM 上の確認（tests/read_queue.rs が回す）。Host を記録係に置き換え、
// タイマーは時間を待たずに手で発火する。失敗は非 0 で終える。
public final class FileReadQueueCheck {
    /** 呼び出しを文字列で記録する Host。接続は連番の文字列で表す。 */
    static final class Fake implements FileReadQueue.Host {
        final List<String> log = new ArrayList<>();
        final Map<Integer, Long> timers = new HashMap<>();
        boolean bindFails;
        int binds;

        @Override
        public Object bind() {
            if (bindFails) {
                log.add("bindFailed");
                return null;
            }
            // 試験から文字列の literal で接続を指せるよう intern する（キューは接続を参照の一致で比べる）。
            String c = ("c" + (++binds)).intern();
            log.add("bind " + c);
            return c;
        }

        @Override
        public void unbind(Object conn) {
            log.add("unbind " + conn);
        }

        @Override
        public void sendRead(Object conn, long id, Object uri, long watchdogMs) {
            log.add("read " + conn + " " + id + " " + uri + " " + watchdogMs);
        }

        @Override
        public void sendDecision(Object conn, long id, boolean proceed) {
            log.add("decision " + conn + " " + id + " " + proceed);
        }

        @Override
        public void sendAbort(Object conn, long id) {
            log.add("abort " + conn + " " + id);
        }

        @Override
        public void setTimer(int kind, long id, long delayMs) {
            timers.put(kind, id);
        }

        @Override
        public void clearTimer(int kind) {
            timers.remove(kind);
        }

        @Override
        public boolean accepts(String name, String mime) {
            return name != null && name.endsWith(".txt");
        }

        @Override
        public void deliver(int code, String name, long size, byte[] head) {
            log.add("deliver " + code + (code == FileReadQueue.RESULT_OK ? " " + name + " " + size : ""));
        }

        /** 予約中のタイマーを発火する。予約が無ければ失敗。 */
        void fire(FileReadQueue q, int kind) {
            Long id = timers.remove(kind);
            check(id != null, "タイマー " + kind + " が予約されていない");
            q.onTimer(kind, id);
        }

        List<String> take() {
            List<String> out = new ArrayList<>(log);
            log.clear();
            return out;
        }
    }

    private static void check(boolean ok, String what) {
        if (!ok) {
            System.err.println("FAILED: " + what);
            System.exit(1);
        }
    }

    private static void expect(Fake h, String what, String... want) {
        List<String> got = h.take();
        check(got.equals(List.of(want)), what + ": " + got + " != " + List.of(want));
    }

    public static void main(String[] args) {
        success();
        rejectAndFolder();
        rejectWaitEndsAsRejected();
        deadlineAfterConnectWaitsForDeath();
        unreclaimedFailsWithoutWaiting();
        deadlineWhileBinding();
        bindFailure();
        overflowKeepsOrder();
        deathWhileBusy();
        okBeforeDecisionIsNotSuccess();
    }

    private static final long W = FileReadQueue.WATCHDOG_MS;
    private static final int OK = FileReadQueue.RESULT_OK;
    private static final int REJECTED = FileReadQueue.RESULT_REJECTED;
    private static final int UNREADABLE = FileReadQueue.RESULT_UNREADABLE;
    private static final int D = FileReadQueue.TIMER_DEADLINE;
    private static final int R = FileReadQueue.TIMER_RECLAIM;

    private static void success() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        expect(h, "bind", "bind c1");
        check(q.state() == FileReadQueue.State.BUSY && h.timers.containsKey(D), "BUSY で期限を予約");
        q.onConnected("c1");
        expect(h, "接続で要求を送る", "read c1 1 u1 " + W);
        // 2 件目は順番待ちで、同じ読み手を使う。
        q.enqueue("u2");
        q.onMeta(1, "a.txt", "text/plain");
        expect(h, "判定", "decision c1 1 true");
        q.onResult(1, OK, 3, new byte[] {1, 2, 3});
        expect(h, "結果と次の要求", "deliver 0 a.txt 3", "read c1 2 u2 " + W);
        q.onMeta(2, "b.txt", null);
        q.onResult(2, OK, 0, new byte[0]);
        expect(h, "空になったら unbind", "decision c1 2 true", "deliver 0 b.txt 0", "unbind c1");
        check(q.state() == FileReadQueue.State.IDLE && h.timers.isEmpty(), "IDLE でタイマーなし");
    }

    private static void rejectAndFolder() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.onConnected("c1");
        q.enqueueRejected();
        h.take();
        q.onMeta(1, "a.md", "text/markdown");
        // 取りやめを送っただけでは確定も unbind もしない（読み手の onDestroy が取りやめより先に走らないように）。
        expect(h, "拒否は判定で取りやめ、読み手の応答を待つ", "decision c1 1 false");
        check(q.state() == FileReadQueue.State.BUSY && h.timers.containsKey(D), "応答待ちは BUSY のまま期限を保つ");
        q.onResult(1, REJECTED, 0, null);
        expect(h, "応答で拒否を確定し、後ろの拒否も順に確定してから unbind",
                "deliver 1", "deliver 1", "unbind c1");
        // unbind の直後に次を積むと新しい読み手へ bind する。
        q.enqueue("u2");
        q.onConnected("c2");
        q.onMeta(2, "d.txt", null);
        q.onResult(2, FileReadQueue.RESULT_FOLDER, 0, null);
        expect(h, "フォルダ", "bind c2", "read c2 2 u2 " + W, "decision c2 2 true", "deliver 4", "unbind c2");
    }

    private static void rejectWaitEndsAsRejected() {
        // 取りやめの応答を待つ間の期限切れは拒否として確定する（#1738。`latest` を失敗で上書きしない）。
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.onConnected("c1");
        q.onMeta(1, "a.md", "text/markdown");
        h.take();
        h.fire(q, D);
        expect(h, "応答待ちの期限切れは拒否", "deliver " + REJECTED, "abort c1 1");
        q.onDied("c1");
        // 応答待ちの間の死も拒否として確定する。
        q.enqueue("u2");
        q.onConnected("c2");
        q.onMeta(2, "b.md", null);
        h.take();
        q.onDied("c2");
        expect(h, "応答待ちの死は拒否", "unbind c2", "deliver " + REJECTED);
        // 次の要求には持ち越さない。
        q.enqueue("u3");
        q.onConnected("c3");
        q.onDied("c3");
        expect(h, "次の要求は通常の失敗", "bind c3", "read c3 3 u3 " + W, "unbind c3", "deliver " + UNREADABLE);
    }

    private static void deadlineAfterConnectWaitsForDeath() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.onConnected("c1");
        q.onMeta(1, "a.txt", null);
        q.enqueue("u2");
        h.take();
        h.fire(q, D);
        check(q.state() == FileReadQueue.State.ABORTING, "期限で ABORTING");
        expect(h, "失敗を確定して abort", "deliver " + UNREADABLE, "abort c1 1");
        // 期限の後に届いた結果は捨てる（成功にしない）。
        q.onResult(1, OK, 1, new byte[] {1});
        q.onMeta(1, "a.txt", null);
        expect(h, "期限後の結果は無視");
        // 古い接続の死は無視し、現在の接続の死で次へ進む。
        q.onDied("c0");
        expect(h, "古い接続の死は無視");
        q.onDied("c1");
        check(!h.timers.containsKey(R), "回収の期限を消す");
        expect(h, "死を観測してから新しい読み手で次へ", "unbind c1", "bind c2");
        q.onConnected("c2");
        expect(h, "次の要求", "read c2 2 u2 " + W);
    }

    private static void unreclaimedFailsWithoutWaiting() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.onConnected("c1");
        h.fire(q, D);
        q.enqueue("u2");
        q.enqueueRejected();
        h.take();
        h.fire(q, R);
        check(q.state() == FileReadQueue.State.UNRECLAIMED, "3 秒で UNRECLAIMED");
        expect(h, "待機中を順に失敗にする", "deliver " + UNREADABLE, "deliver " + REJECTED);
        q.enqueue("u3");
        expect(h, "新しい要求は待たせず失敗", "deliver " + UNREADABLE);
        q.onDied("c1");
        check(q.state() == FileReadQueue.State.IDLE, "死で IDLE へ戻る");
        q.enqueue("u4");
        expect(h, "復帰後は読む", "unbind c1", "bind c2");
    }

    private static void deadlineWhileBinding() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.enqueue("u2");
        h.take();
        h.fire(q, D);
        expect(h, "bind 中の期限は解放して失敗、次は新しく bind", "unbind c1", "deliver " + UNREADABLE, "bind c2");
        q.onConnected("c1");
        expect(h, "遅れて届いた古い接続は無視");
        q.onConnected("c2");
        expect(h, "現在の接続で送る", "read c2 2 u2 " + W);
    }

    private static void bindFailure() {
        Fake h = new Fake();
        h.bindFails = true;
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        expect(h, "bind の失敗", "bindFailed", "deliver " + UNREADABLE);
        check(q.state() == FileReadQueue.State.IDLE && h.timers.isEmpty(), "IDLE でタイマーなし");
    }

    private static void overflowKeepsOrder() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("first");
        q.onConnected("c1");
        for (int i = 0; i < FileReadQueue.MAX_PENDING + 1; i++) {
            q.enqueue("p" + i);
        }
        h.take();
        // 溢れた 1 件は先行の 32 件より先に結果を出さない。
        q.onDied("c1");
        List<String> got = h.take();
        check(got.equals(List.of("unbind c1", "deliver " + UNREADABLE, "bind c2")), "先頭の失敗だけ: " + got);
        for (int i = 0; i < FileReadQueue.MAX_PENDING; i++) {
            String c = ("c" + (i + 2)).intern();
            q.onConnected(c);
            q.onDied(c);
        }
        got = h.take();
        long failures = got.stream().filter(s -> s.startsWith("deliver")).count();
        check(failures == FileReadQueue.MAX_PENDING + 1, "32 件の読み取り失敗と溢れ 1 件: " + got);
        check(q.state() == FileReadQueue.State.IDLE, "すべて確定して IDLE");
    }

    private static void deathWhileBusy() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.onConnected("c1");
        h.take();
        q.onDied("c1");
        expect(h, "処理中の死は失敗", "unbind c1", "deliver " + UNREADABLE);
        check(h.timers.isEmpty(), "期限を消す");
    }

    private static void okBeforeDecisionIsNotSuccess() {
        Fake h = new Fake();
        FileReadQueue q = new FileReadQueue(h);
        q.enqueue("u1");
        q.onConnected("c1");
        h.take();
        q.onResult(2, OK, 1, null);
        expect(h, "他の id の結果は無視");
        q.onResult(1, OK, 1, null);
        expect(h, "判定前の成功は失敗にする", "deliver " + UNREADABLE, "unbind c1");
    }
}

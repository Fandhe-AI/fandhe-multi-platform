package com.fandhe.platform;

import java.util.ArrayDeque;

// ファイルの関連付け（Issue #451）の本体側の直列キュー。届いた `content:` URI を 1 件ずつ別プロセスの読み手
// （`FileReadService`）へ回し、期限・読み手の終了待ち・回収できない状態を 1 つの状態機械で扱う。
// 設計の正は docs/architecture/android-file-association-read.md（§4・§5）。
//
// 呼び出し元: `FileAssociationHelper`（main looper の上だけで呼ぶ。binder スレッドの通知も main へ post してから渡す）。
// 呼び出し先: `Host`（bind・送信・タイマー・判定・結果の確定）。Android の型に触れないので JVM で状態遷移を試験できる
// （tests/read_queue.rs）。
//
// 守ること:
//   - 結果は受信順に確定する（溢れ・拒否・失敗の通知を含む）
//   - 本体は読み手の pid を持たず kill もしない。期限切れは abort を送り、完了は `onDied`（binderDied）だけで判定する
//   - 現在の要求 id・現在の接続でない通知は捨てる。期限より後の結果を成功にしない
final class FileReadQueue {
    // 結果の符号。`FileReadService` と Rust 側（`crates/fandhe-cap-file-association/src/android.rs` の RESULT_*）と一致させる。
    static final int RESULT_OK = 0;
    static final int RESULT_REJECTED = 1;
    static final int RESULT_TOO_LARGE = 2;
    static final int RESULT_UNREADABLE = 3;
    static final int RESULT_FOLDER = 4;

    /** 1 件の期限。順番が来て処理を始めた時点から数える（§5.3）。 */
    static final long DEADLINE_MS = 10_000;
    /** abort を送ってから後続を待たせるのをやめるまで（§5.3）。終了の完了は意味しない。 */
    static final long RECLAIM_MS = 3_000;
    /** 読み手自身の監視（§5.5）。本体の期限より長くし、要求に載せて渡す。 */
    static final long WATCHDOG_MS = 12_000;
    /** 待ち行列に置ける読み取りの件数。 */
    static final int MAX_PENDING = 32;

    static final int TIMER_DEADLINE = 0;
    static final int TIMER_RECLAIM = 1;

    enum State { IDLE, BUSY, ABORTING, UNRECLAIMED }

    /** キューが使う外界。すべて main looper の上で呼ばれる。 */
    interface Host {
        /** 読み手へ bind する。失敗は null（bindService が false でも解放は Host が済ませる）。戻り値が接続を表す。 */
        Object bind();

        void unbind(Object conn);

        void sendRead(Object conn, long id, Object uri, long watchdogMs);

        void sendDecision(Object conn, long id, boolean proceed);

        void sendAbort(Object conn, long id);

        /** {@code delayMs} 後に {@link FileReadQueue#onTimer} を呼ぶ。同じ種類の予約は置き換える。 */
        void setTimer(int kind, long id, long delayMs);

        void clearTimer(int kind);

        /** 共通層の判定（Rust の `accepts`）。 */
        boolean accepts(String name, String mime);

        /** 1 件の結果を確定する。名前・サイズ・先頭は {@link #RESULT_OK} のときだけ意味を持つ。 */
        void deliver(int code, String name, long size, byte[] head);
    }

    private final Host host;
    // 要素は読む URI か、読まずに確定する結果の符号（Integer）。
    // ponytail: 符号の要素は件数の上限を持たない。1 件ごとに Activity の起動が要るので、増え方が問題になれば連続分をまとめる。
    private final ArrayDeque<Object> pending = new ArrayDeque<>();
    private int pendingReads;
    private State state = State.IDLE;
    private Object conn;
    private boolean connected;
    private long seq;
    private long currentId;
    private Object currentUri;
    private String currentName;
    // 判定で取りやめた要求。読み手の応答を待つ間に期限切れ・死が来ても拒否として確定し、`latest` を変えない（#1738）。
    private boolean currentRejected;

    FileReadQueue(Host host) {
        this.host = host;
    }

    State state() {
        return state;
    }

    /** `content:` の URI を積む。 */
    void enqueue(Object uri) {
        push(uri);
    }

    /** 読まずに拒否する 1 件を積む（`file:` など）。 */
    void enqueueRejected() {
        push(RESULT_REJECTED);
    }

    void onConnected(Object c) {
        if (c != conn || connected) {
            return;
        }
        connected = true;
        if (state == State.BUSY) {
            host.sendRead(conn, currentId, currentUri, WATCHDOG_MS);
        }
    }

    /** 読み手の binderDied（または linkToDeath の失敗）。完了の唯一の観測点（§5.1）。 */
    void onDied(Object c) {
        if (c != conn) {
            return;
        }
        host.unbind(conn);
        conn = null;
        connected = false;
        if (state == State.BUSY) {
            finish(failure(), null, 0, null);
        } else if (state == State.ABORTING || state == State.UNRECLAIMED) {
            host.clearTimer(TIMER_RECLAIM);
            state = State.IDLE;
        }
        pump();
    }

    /** 読み手が名前と MIME を返した（§4 の手順 3〜4）。 */
    void onMeta(long id, String name, String mime) {
        if (state != State.BUSY || id != currentId) {
            return;
        }
        boolean ok = host.accepts(name, mime);
        if (ok) {
            currentName = name;
        } else {
            currentRejected = true;
        }
        // 取りやめも読み手の応答（`RESULT_REJECTED`）を待ってから確定する。先に確定して unbind すると、
        // 取りやめが届く前に読み手の onDestroy が走り、処理中とみなして自己終了したプロセスに次の bind が巻き込まれる。
        host.sendDecision(conn, id, ok);
    }

    void onResult(long id, int code, long size, byte[] head) {
        if (state != State.BUSY || id != currentId) {
            return;
        }
        // 取りやめた要求は応答の符号によらず拒否。判定を通る前の成功は受理にしない。
        if (currentRejected) {
            code = RESULT_REJECTED;
        } else if (code == RESULT_OK && currentName == null) {
            code = RESULT_UNREADABLE;
        }
        finish(code, currentName, size, head);
        pump();
    }

    void onTimer(int kind, long id) {
        if (kind == TIMER_DEADLINE) {
            if (state != State.BUSY || id != currentId) {
                return;
            }
            if (!connected) {
                // bind 中: 読み手は要求を受けていない。解放して失敗にする（§5.3）。
                host.unbind(conn);
                conn = null;
                finish(RESULT_UNREADABLE, null, 0, null);
                pump();
                return;
            }
            // 状態を先に変えてから失敗を確定し、abort を送る。
            state = State.ABORTING;
            currentUri = null;
            host.deliver(failure(), null, 0, null);
            host.sendAbort(conn, id);
            host.setTimer(TIMER_RECLAIM, id, RECLAIM_MS);
        } else if (kind == TIMER_RECLAIM && state == State.ABORTING) {
            state = State.UNRECLAIMED;
            while (!pending.isEmpty()) {
                resolveWithoutReading(pending.poll());
            }
            pendingReads = 0;
        }
    }

    private void push(Object entry) {
        if (state == State.UNRECLAIMED) {
            resolveWithoutReading(entry);
            return;
        }
        if (!(entry instanceof Integer)) {
            if (pendingReads >= MAX_PENDING) {
                entry = RESULT_UNREADABLE;
            } else {
                pendingReads++;
            }
        }
        pending.add(entry);
        pump();
    }

    private void resolveWithoutReading(Object entry) {
        host.deliver(entry instanceof Integer ? (Integer) entry : RESULT_UNREADABLE, null, 0, null);
    }

    private void pump() {
        while (state == State.IDLE && !pending.isEmpty()) {
            Object entry = pending.poll();
            if (entry instanceof Integer) {
                host.deliver((Integer) entry, null, 0, null);
            } else {
                pendingReads--;
                start(entry);
            }
        }
        // 待機中は読み手を持たない（§4 の bind）。
        if (state == State.IDLE && conn != null) {
            host.unbind(conn);
            conn = null;
            connected = false;
        }
    }

    private void start(Object uri) {
        state = State.BUSY;
        currentId = ++seq;
        currentUri = uri;
        currentName = null;
        currentRejected = false;
        host.setTimer(TIMER_DEADLINE, currentId, DEADLINE_MS);
        if (connected) {
            host.sendRead(conn, currentId, uri, WATCHDOG_MS);
            return;
        }
        conn = host.bind();
        if (conn == null) {
            finish(RESULT_UNREADABLE, null, 0, null);
        }
    }

    /** 処理中の要求を読めずに終えるときの符号。取りやめ済みなら拒否のまま（#1738）。 */
    private int failure() {
        return currentRejected ? RESULT_REJECTED : RESULT_UNREADABLE;
    }

    private void finish(int code, String name, long size, byte[] head) {
        host.clearTimer(TIMER_DEADLINE);
        state = State.IDLE;
        currentUri = null;
        currentName = null;
        currentRejected = false;
        host.deliver(code, name, size, head);
    }
}

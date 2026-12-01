package com.fandhe.platform;

import android.app.Service;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Message;
import android.os.Messenger;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;

import java.io.FileDescriptor;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

// ファイルの関連付け（Issue #451）の読み手。`android:process=":fileread"` の非公開 bound Service で、
// 送り手の ContentProvider を呼ぶのはこのプロセスだけにする。止まった読み取りはプロセスの自己終了で回収する。
// 設計の正は docs/architecture/android-file-association-read.md（§4〜§6）。
//
// native ライブラリを読み込まない。上限・先頭のバイト数・名前の上限・監視の時間は本体が要求に載せて渡す（定数を複製しない）。
// スレッド: 送り手を呼ぶのは作業スレッド（`worker`）だけ。要求・abort・監視・応答は制御スレッド（`control`）1 本で扱い、
// 作業スレッドの完了も制御スレッドへ post して要求 id を照合してから監視を解除し、応答する。
// ログ: URI・名前・例外メッセージ・中身を出さない。
public final class FileReadService extends Service {
    // 本体（`FileAssociationHelper`）との約束。Messenger は oneway なので、同じ binder への送信の順序は保たれる。
    static final int MSG_READ = 1;
    static final int MSG_DECISION = 2;
    static final int MSG_ABORT = 3;
    static final int MSG_META = 11;
    static final int MSG_RESULT = 12;
    static final String KEY_ID = "id";
    static final String KEY_URI = "uri";
    static final String KEY_MAX_BYTES = "maxBytes";
    static final String KEY_HEAD_BYTES = "headBytes";
    static final String KEY_MAX_NAME_BYTES = "maxNameBytes";
    static final String KEY_WATCHDOG_MS = "watchdogMs";
    static final String KEY_PROCEED = "proceed";
    static final String KEY_NAME = "name";
    static final String KEY_MIME = "mime";
    static final String KEY_CODE = "code";
    static final String KEY_SIZE = "size";
    static final String KEY_HEAD = "head";

    // proxy fd（appfuse）の読み先。読むと止まり、kill でも回収できないので読まない（§5.4、V1・V2・V12）。公開 API ではない。
    private static final String APPFUSE = "/mnt/appfuse/";
    private static final Object WATCHDOG = new Object();

    private HandlerThread control;
    private Handler handler;
    private ExecutorService worker;
    private Messenger messenger;
    // 以下は制御スレッドだけが触る。
    private long lastId = -1;
    private Request current;

    /** 1 件の要求。作業スレッドへ渡す値は受信時に固める。 */
    private static final class Request {
        final long id;
        final Uri uri;
        final long maxBytes;
        final int headBytes;
        final int maxNameBytes;
        final Messenger replyTo;
        volatile String mime;

        Request(long id, Bundle d, Messenger replyTo) {
            this.id = id;
            this.uri = d.getParcelable(KEY_URI);
            this.maxBytes = d.getLong(KEY_MAX_BYTES);
            this.headBytes = d.getInt(KEY_HEAD_BYTES);
            this.maxNameBytes = d.getInt(KEY_MAX_NAME_BYTES);
            this.replyTo = replyTo;
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        control = new HandlerThread("fandhe-fileread");
        control.start();
        handler = new Handler(control.getLooper(), this::onMessage);
        worker = Executors.newSingleThreadExecutor();
        messenger = new Messenger(handler);
    }

    @Override
    public IBinder onBind(Intent intent) {
        return messenger.getBinder();
    }

    @Override
    public void onDestroy() {
        // 本体は要求を処理していないときだけ unbind する。処理中に破棄されるのは本体が死んだときで、
        // 止まっているかもしれない作業スレッドごと自分を終了する（§5.5）。
        handler.post(() -> {
            if (current != null) {
                selfKill();
            }
            worker.shutdown();
            control.quitSafely();
        });
        super.onDestroy();
    }

    private boolean onMessage(Message m) {
        if (m.sendingUid != Process.myUid()) {
            return true;
        }
        Bundle d = m.getData();
        long id = d.getLong(KEY_ID, -1);
        switch (m.what) {
            case MSG_READ: {
                lastId = id;
                Request req = new Request(id, d, m.replyTo);
                current = req;
                handler.removeCallbacksAndMessages(WATCHDOG);
                handler.postAtTime(FileReadService::selfKill, WATCHDOG,
                        SystemClock.uptimeMillis() + d.getLong(KEY_WATCHDOG_MS));
                worker.execute(() -> inspect(req));
                break;
            }
            case MSG_DECISION: {
                Request req = current;
                if (req == null || req.id != id) {
                    break;
                }
                if (d.getBoolean(KEY_PROCEED)) {
                    worker.execute(() -> read(req));
                } else {
                    // 監視を解除してから応答する。本体はこれを受けて初めて unbind する（onDestroy で current が残らない）。
                    finish(req, FileReadQueue.RESULT_REJECTED, 0, null);
                }
                break;
            }
            case MSG_ABORT:
                // 最後に受け取った要求（完了済みを含む）の abort だけで終了する（§5.1、V10）。
                if (id == lastId) {
                    selfKill();
                }
                break;
            default:
                break;
        }
        return true;
    }

    private static void selfKill() {
        Process.killProcess(Process.myPid());
    }

    private void endWatch() {
        handler.removeCallbacksAndMessages(WATCHDOG);
        current = null;
    }

    /** 作業スレッド: 名前と MIME を取り、本体の判定へ回す。 */
    private void inspect(Request req) {
        String name;
        try {
            ContentResolver resolver = getContentResolver();
            req.mime = resolver.getType(req.uri);
            name = queryName(resolver, req.uri);
        } catch (RuntimeException e) {
            handler.post(() -> finish(req, FileReadQueue.RESULT_UNREADABLE, 0, null));
            return;
        }
        // 上限を超える名前は binder に載せず、名前なし（拒否）として返す（§6）。
        String sent = name != null && name.getBytes(StandardCharsets.UTF_8).length <= req.maxNameBytes ? name : null;
        String mime = req.mime;
        handler.post(() -> {
            if (current != req) {
                return;
            }
            Bundle b = new Bundle();
            b.putString(KEY_NAME, sent);
            b.putString(KEY_MIME, mime);
            reply(req, MSG_META, b);
        });
    }

    private static String queryName(ContentResolver resolver, Uri uri) {
        try (Cursor c = resolver.query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c == null || !c.moveToFirst()) {
                return null;
            }
            int i = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
            return i < 0 || c.isNull(i) ? null : c.getString(i);
        }
    }

    /** 作業スレッド: 開いて読み、閉じてから結果を制御スレッドへ渡す。 */
    private void read(Request req) {
        if (DocumentsContract.Document.MIME_TYPE_DIR.equals(req.mime)) {
            handler.post(() -> finish(req, FileReadQueue.RESULT_FOLDER, 0, null));
            return;
        }
        ParcelFileDescriptor pfd;
        try {
            // CancellationSignal は渡さない（効くかが送り手次第。止まれば自己終了で回収する、§6）。
            pfd = getContentResolver().openFileDescriptor(req.uri, "r");
        } catch (IOException | RuntimeException e) {
            pfd = null;
        }
        if (pfd == null) {
            handler.post(() -> finish(req, FileReadQueue.RESULT_UNREADABLE, 0, null));
            return;
        }
        int code = FileReadQueue.RESULT_UNREADABLE;
        long size = 0;
        byte[] head = null;
        try {
            // fd に対する他の操作（fstat を含む）より先に読み先を見る。
            if (!Os.readlink("/proc/self/fd/" + pfd.getFd()).startsWith(APPFUSE)) {
                FileDescriptor fd = pfd.getFileDescriptor();
                if (OsConstants.S_ISDIR(Os.fstat(fd).st_mode)) {
                    code = FileReadQueue.RESULT_FOLDER;
                } else {
                    byte[] buf = new byte[64 * 1024];
                    byte[] headBuf = new byte[req.headBytes];
                    int headLen = 0;
                    long total = 0;
                    code = FileReadQueue.RESULT_OK;
                    for (int n; (n = Os.read(fd, buf, 0, buf.length)) > 0; ) {
                        int k = Math.min(n, headBuf.length - headLen);
                        System.arraycopy(buf, 0, headBuf, headLen, k);
                        headLen += k;
                        total += n;
                        // st_size を信じず、実際に読んだ量で上限を判定する。
                        if (total > req.maxBytes) {
                            code = FileReadQueue.RESULT_TOO_LARGE;
                            break;
                        }
                    }
                    if (code == FileReadQueue.RESULT_OK) {
                        // closeWithError の途中切れを成功にしない。
                        pfd.checkError();
                        size = total;
                        head = Arrays.copyOf(headBuf, headLen);
                    }
                }
            }
        } catch (ErrnoException | IOException | RuntimeException e) {
            code = FileReadQueue.RESULT_UNREADABLE;
            size = 0;
            head = null;
        }
        try {
            pfd.close();
        } catch (IOException e) {
            // 閉じられない fd はプロセスの終了で回収する。本体には binderDied で失敗が届く（§5.5）。
            selfKill();
            return;
        }
        int c = code;
        long s = size;
        byte[] h = head;
        handler.post(() -> finish(req, c, s, h));
    }

    /** 制御スレッド: 現在の要求なら監視を解除してから結果を返す。 */
    private void finish(Request req, int code, long size, byte[] head) {
        if (current != req) {
            return;
        }
        endWatch();
        Bundle b = new Bundle();
        b.putInt(KEY_CODE, code);
        b.putLong(KEY_SIZE, size);
        b.putByteArray(KEY_HEAD, head);
        reply(req, MSG_RESULT, b);
    }

    private static void reply(Request req, int what, Bundle b) {
        b.putLong(KEY_ID, req.id);
        Message m = Message.obtain(null, what);
        m.setData(b);
        try {
            req.replyTo.send(m);
        } catch (RemoteException | RuntimeException e) {
            // 本体が死んでいる。返す相手がいないので捨てる。
        }
    }
}

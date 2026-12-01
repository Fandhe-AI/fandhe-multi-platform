package com.fandhe.platform;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Message;
import android.os.Messenger;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;

// ファイルの関連付け（Issue #451）の本体側。`ACTION_VIEW` の `content:` を `FileReadQueue` に積み、
// 読み手（`FileReadService`、`:fileread`）との bind・送受信・タイマーを main looper の上で担う。
//
// 呼び出し元: `FileAssociationLifecycle`（起動時と `onNewIntent` を共通層の `deliverIntents` で配る）。
// 呼び出し先: `crates/fandhe-cap-file-association/src/android.rs` の JNI 実体。署名はここの native 宣言と Rust の 2 か所で一致させる
// （本 crate を選んだアプリにだけ入るので no-op スタブは要らない、#1194）。
//
// 拾うのは `content:` と `file:` の VIEW だけ（`file:` は読まずに拒否）。他の scheme は url-scheme・deep-link が拾う
// （拾う条件は機能どうしで互いに素にする。`UrlSchemeHelper.deliver` と一致させる）。
// bind は Activity の再生成で切れないよう ApplicationContext から行う。URI 許可は UID に付くので読み手にも届く（V5）。
// 状態はプロセスに 1 つ（`instance`）。触るのは main looper だけ。
final class FileAssociationHelper implements FileReadQueue.Host {
    private static native boolean nativeAccepts(String name, String mime);

    private static native long nativeMaxFileBytes();

    private static native long nativeHeadBytes();

    private static native long nativeMaxNameBytes();

    private static native void nativeOnResult(int code, String name, long size, byte[] head);

    private static FileAssociationHelper instance;

    private final Context app;
    private final Handler main = new Handler(Looper.getMainLooper(), this::onReply);
    private final Messenger replies = new Messenger(main);
    private final FileReadQueue queue = new FileReadQueue(this);
    private final Object[] timerTokens = {new Object(), new Object()};

    private FileAssociationHelper(Context app) {
        this.app = app;
    }

    /** main looper で呼ぶ。Intent は他アプリが送れるので、検査は読み手の結果と Rust 側で行う。 */
    static void deliver(Context context, Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return;
        }
        Uri data = intent.getData();
        String scheme = data == null ? null : data.getScheme();
        boolean content = "content".equalsIgnoreCase(scheme);
        if (!content && !"file".equalsIgnoreCase(scheme)) {
            return;
        }
        if (instance == null) {
            instance = new FileAssociationHelper(context.getApplicationContext());
        }
        if (content) {
            instance.queue.enqueue(data);
        } else {
            instance.queue.enqueueRejected();
        }
    }

    /** 読み手 1 回分の接続。binderDied は binder スレッドで届くので main へ post する（§5.1）。 */
    private final class Conn implements ServiceConnection, IBinder.DeathRecipient {
        IBinder binder;
        Messenger remote;

        @Override
        public void onServiceConnected(ComponentName name, IBinder service) {
            binder = service;
            remote = new Messenger(service);
            try {
                service.linkToDeath(this, 0);
            } catch (RemoteException e) {
                queue.onDied(this);
                return;
            }
            queue.onConnected(this);
        }

        // 完了の判定には使わない。観測点は binderDied の 1 つ（§5.1）。
        @Override
        public void onServiceDisconnected(ComponentName name) {}

        @Override
        public void binderDied() {
            main.post(() -> queue.onDied(this));
        }
    }

    @Override
    public Object bind() {
        Conn c = new Conn();
        boolean ok;
        try {
            ok = app.bindService(new Intent(app, FileReadService.class), c, Context.BIND_AUTO_CREATE);
        } catch (SecurityException e) {
            ok = false;
        }
        if (!ok) {
            unbind(c);
            return null;
        }
        return c;
    }

    @Override
    public void unbind(Object conn) {
        Conn c = (Conn) conn;
        try {
            if (c.binder != null) {
                c.binder.unlinkToDeath(c, 0);
            }
        } catch (RuntimeException e) {
            // linkToDeath が失敗した（既に死んでいた）接続。
        }
        try {
            app.unbindService(c);
        } catch (IllegalArgumentException e) {
            // bindService が false のときなど、登録されていない接続。
        }
    }

    @Override
    public void sendRead(Object conn, long id, Object uri, long watchdogMs) {
        Bundle b = new Bundle();
        b.putParcelable(FileReadService.KEY_URI, (Uri) uri);
        b.putLong(FileReadService.KEY_MAX_BYTES, nativeMaxFileBytes());
        b.putInt(FileReadService.KEY_HEAD_BYTES, (int) nativeHeadBytes());
        b.putInt(FileReadService.KEY_MAX_NAME_BYTES, (int) nativeMaxNameBytes());
        b.putLong(FileReadService.KEY_WATCHDOG_MS, watchdogMs);
        send(conn, FileReadService.MSG_READ, id, b);
    }

    @Override
    public void sendDecision(Object conn, long id, boolean proceed) {
        Bundle b = new Bundle();
        b.putBoolean(FileReadService.KEY_PROCEED, proceed);
        send(conn, FileReadService.MSG_DECISION, id, b);
    }

    @Override
    public void sendAbort(Object conn, long id) {
        send(conn, FileReadService.MSG_ABORT, id, new Bundle());
    }

    private void send(Object conn, int what, long id, Bundle b) {
        b.putLong(FileReadService.KEY_ID, id);
        Message m = Message.obtain(null, what);
        m.setData(b);
        m.replyTo = replies;
        try {
            ((Conn) conn).remote.send(m);
        } catch (RemoteException e) {
            // 送れなくても完了とはみなさない。読み手の死は binderDied で届く（§5.1）。
        }
    }

    @Override
    public void setTimer(int kind, long id, long delayMs) {
        clearTimer(kind);
        main.postAtTime(() -> queue.onTimer(kind, id), timerTokens[kind], SystemClock.uptimeMillis() + delayMs);
    }

    @Override
    public void clearTimer(int kind) {
        main.removeCallbacksAndMessages(timerTokens[kind]);
    }

    @Override
    public boolean accepts(String name, String mime) {
        return nativeAccepts(name, mime);
    }

    @Override
    public void deliver(int code, String name, long size, byte[] head) {
        nativeOnResult(code, name, size, head);
    }

    private boolean onReply(Message m) {
        if (m.sendingUid != Process.myUid()) {
            return true;
        }
        Bundle d = m.getData();
        long id = d.getLong(FileReadService.KEY_ID, -1);
        if (m.what == FileReadService.MSG_META) {
            queue.onMeta(id, d.getString(FileReadService.KEY_NAME), d.getString(FileReadService.KEY_MIME));
        } else if (m.what == FileReadService.MSG_RESULT) {
            queue.onResult(id, d.getInt(FileReadService.KEY_CODE, FileReadQueue.RESULT_UNREADABLE),
                    d.getLong(FileReadService.KEY_SIZE), d.getByteArray(FileReadService.KEY_HEAD));
        }
        return true;
    }
}

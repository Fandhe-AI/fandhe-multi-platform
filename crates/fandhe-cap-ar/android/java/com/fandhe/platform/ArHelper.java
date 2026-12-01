package com.fandhe.platform;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.media.Image;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Log;

import java.nio.ByteBuffer;
import java.util.ArrayList;

import androidx.activity.ComponentActivity;
import androidx.activity.result.ActivityResultLauncher;
import androidx.activity.result.contract.ActivityResultContracts;

import com.google.ar.core.ArCoreApk;
import com.google.ar.core.Camera;
import com.google.ar.core.Config;
import com.google.ar.core.Frame;
import com.google.ar.core.Plane;
import com.google.ar.core.Pose;
import com.google.ar.core.Session;
import com.google.ar.core.TrackingFailureReason;
import com.google.ar.core.TrackingState;
import com.google.ar.core.exceptions.CameraNotAvailableException;
import com.google.ar.core.exceptions.NotYetAvailableException;
import com.google.ar.core.exceptions.UnavailableException;
import com.google.ar.core.exceptions.UnsupportedConfigurationException;

// AR 表示（ar）の Android 実装ヘルパー（Issue #1702、親 #1569）。設計は docs/architecture/android-ar.md 3〜7 節。
// ARCore（`com.google.ar:core`）の `Session` で追跡状態・カメラの位置・水平面の数を保持値へ書き、Rust の
// `fandhe-cap-ar/src/android.rs` が static の `start(Activity)` / `read(Activity, long, double[])` / `stop(Activity)` を
// JNI で呼んで読む（pull 型）。状態の変化は `nativeOnArChanged`、背景と前景の切り替えは `nativeOnArBackground` で知らせる。
// Activity への参加は `ArLifecycle`（非公開 ContentProvider、`FeatureLifecycleProvider` 継承）が行う。
//
// 結果コード: `read` の戻り値・`out` の並び・追跡状態の値は iOS（`ios/fandhe_ios_ar.m`）と同じ表で、写像の正は Rust の
// `codes.rs`（`read_result`・`tracking_from_code`）。値の寿命（maxAgeMs）は Rust の定数を引数で受ける（ここに書かない）。
//
// スレッド: ARCore の呼び出し（可否の判定の結果・`Session` の生成から `close` まで・33 ms ごとの `update`・背景と前景の
// 切り替え）はすべてプロセスで 1 本のワーカー（`WORKER`）に積む。`Session.update()` は GL コンテキストとカメラのテクスチャが
// 要るため、ワーカーにオフスクリーンの EGL（1×1 の pbuffer）と `GL_TEXTURE_EXTERNAL_OES` を 1 組だけ作り、プロセスの間使う。
// 許可の要求とライフサイクルは UI スレッド。JNI の入口はロックの中で保持値を読み書きするか、ワーカーへ積むだけで戻る。
// 保持値・失敗・状態は `lock` で守り、native の通知はロックの外で呼ぶ。
//
// 世代: `start` と `stop` が `generation` を進める。ワーカーに積んだ処理・可否の判定の結果・許可の結果は、積んだときの世代と
// 今の世代を比べ、違えば捨てる（作った後の `Session` は閉じる）。`update` の結果も書く前に照合する。
// 失敗は `Session` を閉じてから確定し、次の `start` か `stop` まで `read` が返し続ける。
//
// ライフサイクル: ホストの `onPause`（許可ダイアログによるものを除く）で `Session.pause()`・保持値を捨てて背景を知らせ、
// `onResume` で `resume`・`epoch` を進めて前景を知らせる。ホストの破棄ではプロセスごと終わる（android-process-lifecycle.md）。
// 導入・更新の画面（`requestInstall`）は出さない。位置・姿勢・例外のメッセージはログに出さない（例外は型名だけ）。
//
// 映像（ar-camera-view、docs/architecture/android-ar-camera-view.md）: 保持値を書いた `update` の直後に同じワーカーで
// `Frame.acquireCameraImage()` を取り、`nativeOnArFrame` で Rust へ渡してから閉じる。縮める・持つ・変換の頻度を決めるのは
// Rust（`src/android.rs`）で、ここは画像を `update` の外へ持ち出さない。映像の失敗は追跡の失敗にしない。
final class ArHelper {
    private static final String TAG = "FandheAr";

    // `start` の戻り値。
    static final int START_OK = 0;
    // `read` の戻り値（Rust の `codes::read_result` の表）。
    static final int READ_WAITING = 0;
    static final int READ_VALUE = 1;
    static final int READ_DENIED = 2;
    static final int READ_FAILED = 3;
    static final int READ_AWAITING_PERMISSION = 4;
    static final int READ_UNSUPPORTED = 5;
    // `out` の長さ: [tracking, planes, epoch, tx, ty, tz, fx, fz]。
    static final int OUT_LEN = 8;
    // 追跡状態（Rust の `codes::tracking_from_code` の表。Relocalizing の 13 は ARCore に無い）。
    static final int T_NOT_AVAILABLE = 0;
    static final int T_NORMAL = 1;
    static final int T_INITIALIZING = 10;
    static final int T_EXCESSIVE_MOTION = 11;
    static final int T_INSUFFICIENT_FEATURES = 12;
    static final int T_OTHER = 19;

    private static final long UPDATE_INTERVAL_MS = 33;

    private static final int S_STOPPED = 0;
    private static final int S_CHECKING = 1;
    private static final int S_AWAITING_PERMISSION = 2;
    private static final int S_RUNNING = 3;

    private static native void nativeOnArChanged();

    private static native void nativeOnArBackground(boolean background);

    private static native void nativeOnArFrame(long epoch, int width, int height, ByteBuffer y, int yRowStride,
            ByteBuffer u, ByteBuffer v, int uvRowStride, int uvPixelStride);

    private static final Handler WORKER;

    static {
        HandlerThread t = new HandlerThread("fandhe-ar");
        t.start();
        WORKER = new Handler(t.getLooper());
    }

    // ホストは 1 プロセスに 1 つ（破棄でプロセスごと終わる）。`attach` / `detach` は UI スレッド、入口は JNI スレッド。
    private static volatile ArHelper current;

    // 以下はワーカー専用。EGL はプロセスの間 1 組だけ作る（0 = 未作成）。
    private static int textureId;

    private final ComponentActivity activity;
    private final ActivityResultLauncher<String> permissionLauncher;
    private final Runnable tick = this::update;

    private final Object lock = new Object();
    // 以下は lock の内側。
    private int generation;
    private int state = S_STOPPED;
    private int failure; // 0 = なし。他は READ_DENIED / READ_FAILED / READ_UNSUPPORTED。
    private boolean background;
    private boolean hasValue;
    private int tracking;
    private int planes;
    private final double[] pose = new double[5]; // tx, ty, tz, fx, fz
    private long receivedNanos;
    private long epoch;

    // 以下はワーカー専用。
    private Session session;
    // `session` を作った `start` の世代。閉じる対象を世代で選ぶ（`closeSessionUpTo`）。
    private int sessionGeneration;
    private boolean sessionResumed;
    // `close` が例外で終わった `Session`（pause は済み・試し済み）。閉じられるまで次の `start` を失敗にし、`stop`・失敗の
    // `closeSessionUpTo` のたびに `close` だけを試し直す（契約表 9。helper はプロセスの間 1 つなので要求より長く生きる）。
    private final ArrayList<Session> unreleased = new ArrayList<>();
    private int tickGeneration;

    // 以下は UI スレッド専用。
    // ホストの onResume を受けてから onPause までか。許可を出せるかはこれで決める。通知は Activity の onResume の中から
    // 届き、AndroidX の Lifecycle はまだ STARTED のため、Lifecycle の状態では判定しない（CameraPreviewHelper と同じ）。
    private boolean resumed;
    private boolean permissionInFlight;
    // 出している許可の要求の世代。結果はこの世代と照合し、違えば捨てる（stop→start で要求をまたがせない）。
    private int permissionGeneration;
    private boolean permissionPending;

    // `registerForActivityResult` は STARTED より前に呼ぶ契約のため、`ArLifecycle.onHostCreated` から生成する。
    private ArHelper(ComponentActivity activity) {
        this.activity = activity;
        this.permissionLauncher = activity.getActivityResultRegistry().register("fandhe:ArHelper:1", activity,
                new ActivityResultContracts.RequestPermission(), this::onPermissionResult);
    }

    static void attach(ComponentActivity activity) {
        current = new ArHelper(activity);
    }

    static void detach(Activity activity) {
        ArHelper h = forActivity(activity);
        if (h != null) {
            current = null;
            h.stop();
        }
    }

    private static ArHelper forActivity(Activity activity) {
        ArHelper h = current;
        return h != null && h.activity == activity ? h : null;
    }

    // ---- Rust（JNI）から呼ばれる入口 ----

    static int start(Activity activity) {
        ArHelper h = forActivity(activity);
        return h == null ? READ_FAILED : h.start();
    }

    static int read(Activity activity, long maxAgeMs, double[] out) {
        ArHelper h = forActivity(activity);
        return h == null ? READ_FAILED : h.read(maxAgeMs, out);
    }

    static void stop(Activity activity) {
        ArHelper h = forActivity(activity);
        if (h != null) {
            h.stop();
        }
    }

    // ---- ライフサイクル（`ArLifecycle` から UI スレッド） ----

    static void resumed(Activity activity) {
        ArHelper h = forActivity(activity);
        if (h != null) {
            h.onResume();
        }
    }

    static void paused(Activity activity) {
        ArHelper h = forActivity(activity);
        if (h != null) {
            h.onPause();
        }
    }

    // ---- 入口の実体 ----

    // 冪等。動作中・開始中なら何もしない。失敗の後は失敗を捨てて始め直す。
    private int start() {
        final int gen;
        synchronized (lock) {
            if (state != S_STOPPED) {
                return START_OK;
            }
            gen = ++generation;
            state = S_CHECKING;
            failure = 0;
            hasValue = false;
        }
        WORKER.post(() -> checkAvailability(gen));
        return START_OK;
    }

    private int read(long maxAgeMs, double[] out) {
        if (out == null || out.length != OUT_LEN) {
            return READ_FAILED;
        }
        synchronized (lock) {
            if (failure != 0) {
                return failure;
            }
            if (state == S_AWAITING_PERMISSION) {
                return READ_AWAITING_PERMISSION;
            }
            if (state != S_RUNNING || background || !hasValue
                    || SystemClock.elapsedRealtimeNanos() - receivedNanos > maxAgeMs * 1_000_000L) {
                return READ_WAITING;
            }
            out[0] = tracking;
            out[1] = planes;
            out[2] = epoch;
            System.arraycopy(pose, 0, out, 3, pose.length);
            return READ_VALUE;
        }
    }

    // 冪等で失敗しない。保持値と失敗を捨て、この世代より前の `Session` をワーカーで閉じる。停止の確定と投入を同じ
    // ロックの中で行い、間に入った `start` の判定より先に積む（後から作られる新しい世代の `Session` は閉じない）。
    private void stop() {
        synchronized (lock) {
            final int gen = ++generation;
            state = S_STOPPED;
            failure = 0;
            hasValue = false;
            WORKER.post(() -> closeSessionUpTo(gen));
        }
    }

    private boolean isCurrent(int gen) {
        synchronized (lock) {
            return generation == gen && state != S_STOPPED;
        }
    }

    // ---- ワーカー ----

    private void checkAvailability(int gen) {
        if (!isCurrent(gen)) {
            return;
        }
        try {
            ArCoreApk.getInstance().checkAvailabilityAsync(activity,
                    a -> WORKER.post(() -> onAvailability(gen, a)));
        } catch (RuntimeException e) {
            fail(gen, READ_FAILED);
        }
    }

    private void onAvailability(int gen, ArCoreApk.Availability a) {
        if (!isCurrent(gen)) {
            return;
        }
        if (a != ArCoreApk.Availability.SUPPORTED_INSTALLED) {
            Log.w(TAG, "ARCore を使えない: " + a);
            // 判定できなかった（UNKNOWN_*。Play ストアの導入サービスに繋がらない端末など）ときも、ARCore が入って
            // いなければ非対応。導入の案内は出さないため、入っていない端末で動くことは無い。
            boolean unsupported = a == ArCoreApk.Availability.UNSUPPORTED_DEVICE_NOT_CAPABLE
                    || a == ArCoreApk.Availability.SUPPORTED_NOT_INSTALLED
                    || a == ArCoreApk.Availability.SUPPORTED_APK_TOO_OLD
                    || !arCoreInstalled();
            fail(gen, unsupported ? READ_UNSUPPORTED : READ_FAILED);
            return;
        }
        if (activity.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            openSession(gen);
            return;
        }
        synchronized (lock) {
            if (generation != gen || state != S_CHECKING) {
                return;
            }
            state = S_AWAITING_PERMISSION;
        }
        nativeOnArChanged();
        activity.runOnUiThread(this::requestPermission);
    }

    // `com.google.ar.core` が入っているか（AAR の manifest の queries で見える）。
    private boolean arCoreInstalled() {
        try {
            activity.getPackageManager().getPackageInfo("com.google.ar.core", 0);
            return true;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private void openSession(int gen) {
        if (!isCurrent(gen)) {
            return;
        }
        if (!retryUnreleased()) {
            fail(gen, READ_FAILED); // 前のセッションを閉じられていない。カメラを二重に持たない。
            return;
        }
        if (!ensureEgl()) {
            fail(gen, READ_FAILED);
            return;
        }
        try {
            session = new Session(activity);
            sessionGeneration = gen;
        } catch (UnavailableException e) {
            fail(gen, READ_UNSUPPORTED);
            return;
        } catch (RuntimeException e) {
            fail(gen, READ_FAILED);
            return;
        }
        try {
            Config c = new Config(session);
            c.setUpdateMode(Config.UpdateMode.LATEST_CAMERA_IMAGE);
            c.setPlaneFindingMode(Config.PlaneFindingMode.HORIZONTAL);
            session.configure(c);
            session.setCameraTextureName(textureId);
        } catch (UnsupportedConfigurationException e) {
            fail(gen, READ_UNSUPPORTED);
            return;
        } catch (RuntimeException e) {
            fail(gen, READ_FAILED);
            return;
        }
        final boolean stale;
        final boolean inBackground;
        synchronized (lock) {
            stale = generation != gen || state == S_STOPPED;
            if (!stale) {
                state = S_RUNNING;
            }
            inBackground = background;
        }
        if (stale) {
            closeSessionUpTo(gen); // 作っている間に止められた。後から届いた `Session` を残さない。
        } else if (!inBackground) {
            resumeSession(gen); // 背景なら前景へ戻ったとき `onResume` から再開する。
        }
    }

    private void resumeSession(int gen) {
        try {
            session.resume();
        } catch (SecurityException e) {
            fail(gen, READ_DENIED);
            return;
        } catch (CameraNotAvailableException | RuntimeException e) {
            fail(gen, READ_FAILED);
            return;
        }
        sessionResumed = true;
        synchronized (lock) {
            epoch++;
        }
        tickGeneration = gen;
        WORKER.removeCallbacks(tick);
        WORKER.post(tick);
    }

    private void update() {
        int gen = tickGeneration;
        Session s = session;
        if (s == null || !sessionResumed || !isCurrent(gen)) {
            return;
        }
        int t;
        int n = 0;
        float[] tr = null;
        float[] z = null;
        Frame f;
        try {
            f = s.update();
            Camera cam = f.getCamera();
            t = trackingCode(cam.getTrackingState(), cam.getTrackingFailureReason());
            if (t == T_NORMAL) {
                Pose p = cam.getPose();
                tr = p.getTranslation();
                z = p.getZAxis();
            }
            for (Plane pl : s.getAllTrackables(Plane.class)) {
                Plane.Type type = pl.getType();
                if ((type == Plane.Type.HORIZONTAL_UPWARD_FACING || type == Plane.Type.HORIZONTAL_DOWNWARD_FACING)
                        && pl.getTrackingState() == TrackingState.TRACKING && pl.getSubsumedBy() == null) {
                    n++;
                }
            }
        } catch (CameraNotAvailableException | RuntimeException e) {
            fail(gen, READ_FAILED);
            return;
        }
        boolean changed;
        long ep;
        synchronized (lock) {
            if (generation != gen || state != S_RUNNING || background) {
                return;
            }
            changed = !hasValue || tracking != t || planes != n;
            hasValue = true;
            tracking = t;
            planes = n;
            if (tr != null) {
                // 前方はカメラの -Z 軸。水平成分だけを渡す（原点の向きの換算は Rust の `origin.rs`）。
                pose[0] = tr[0];
                pose[1] = tr[1];
                pose[2] = tr[2];
                pose[3] = -z[0];
                pose[4] = -z[2];
            }
            receivedNanos = SystemClock.elapsedRealtimeNanos();
            ep = epoch;
        }
        if (changed) {
            nativeOnArChanged();
        }
        sendFrame(f, ep);
        WORKER.postDelayed(tick, UPDATE_INTERVAL_MS);
    }

    // `update` の CPU 画像を Rust へ渡す（ワーカー、ロックの外）。形式・面の検査は camera-preview-stream と同じで、
    // 通らない・取れないときは映像なし。各面は position から remaining 分を `slice()` で渡し（U と V が 1 つの割り当てを
    // 共有する端末で先頭から読まない）、必要長の検査は Rust の `downscale_yuv420`。毎フレーム起きうるのでログに出さない。
    private static void sendFrame(Frame f, long ep) {
        Image image = null;
        try {
            image = f.acquireCameraImage();
            Image.Plane[] planes = image.getPlanes();
            if (image.getFormat() != ImageFormat.YUV_420_888 || planes.length != 3) {
                return;
            }
            Image.Plane py = planes[0];
            Image.Plane pu = planes[1];
            Image.Plane pv = planes[2];
            if (py.getPixelStride() != 1
                    || pu.getPixelStride() != pv.getPixelStride()
                    || pu.getRowStride() != pv.getRowStride()) {
                return;
            }
            nativeOnArFrame(ep, image.getWidth(), image.getHeight(),
                    py.getBuffer().slice(), py.getRowStride(),
                    pu.getBuffer().slice(), pv.getBuffer().slice(), pu.getRowStride(), pu.getPixelStride());
        } catch (NotYetAvailableException | RuntimeException e) {
            // 映像なし（NotYetAvailable・DeadlineExceeded・ResourceExhausted など）。追跡は続ける。
        } finally {
            if (image != null) {
                image.close();
            }
        }
    }

    static int trackingCode(TrackingState state, TrackingFailureReason reason) {
        if (state == TrackingState.TRACKING) {
            return T_NORMAL;
        }
        if (state != TrackingState.PAUSED) {
            return T_NOT_AVAILABLE;
        }
        if (reason == TrackingFailureReason.NONE) {
            return T_INITIALIZING;
        }
        if (reason == TrackingFailureReason.EXCESSIVE_MOTION) {
            return T_EXCESSIVE_MOTION;
        }
        if (reason == TrackingFailureReason.INSUFFICIENT_FEATURES) {
            return T_INSUFFICIENT_FEATURES;
        }
        return T_OTHER;
    }

    // 失敗を確定する。先にその世代までのセッションを閉じる（契約表 9）。古い世代なら閉じるだけで確定しない。
    private void fail(int gen, int code) {
        closeSessionUpTo(gen);
        synchronized (lock) {
            if (generation != gen || state == S_STOPPED) {
                return;
            }
            state = S_STOPPED;
            failure = code;
            hasValue = false;
        }
        nativeOnArChanged();
    }

    // `Session` を閉じる経路はここだけ。`gen` より新しい世代の `Session` は閉じない（停止の後の `start` が作ったもの）。
    // 閉じ損ねた `Session` の閉じ直しは、新しい世代があっても呼ばれるたびに試す（設計 7 節）。
    private void closeSessionUpTo(int gen) {
        retryUnreleased();
        if (session != null && sessionGeneration > gen) {
            return;
        }
        WORKER.removeCallbacks(tick);
        Session s = session;
        boolean paused = !sessionResumed; // 未 resume・背景で pause 済み・背景の pause が失敗した後
        session = null;
        sessionResumed = false;
        if (s != null) {
            release(s, paused);
        }
    }

    // `unreleased` を `close` だけで閉じ直す。残っていなければ true。
    private boolean retryUnreleased() {
        unreleased.removeIf(ArHelper::close);
        return unreleased.isEmpty();
    }

    // pause の成否によらず close を試す。閉じられなければ `unreleased` に足す（前のものを捨てない）。
    private void release(Session s, boolean paused) {
        if (!paused) {
            try {
                s.pause();
            } catch (RuntimeException e) {
                Log.w(TAG, "Session の pause に失敗: " + e.getClass().getName());
            }
        }
        if (!close(s)) {
            unreleased.add(s);
        }
    }

    private static boolean close(Session s) {
        try {
            s.close();
            return true;
        } catch (RuntimeException e) {
            Log.w(TAG, "Session の close に失敗: " + e.getClass().getName());
            return false;
        }
    }

    private void pauseForBackground() {
        WORKER.removeCallbacks(tick);
        if (session == null || !sessionResumed) {
            return;
        }
        sessionResumed = false;
        try {
            session.pause();
        } catch (RuntimeException e) {
            fail(sessionGeneration, READ_FAILED);
        }
    }

    private void resumeFromBackground(int gen) {
        if (isCurrent(gen) && session != null && !sessionResumed) {
            resumeSession(gen);
        }
    }

    // EGL のコンテキスト・1×1 の pbuffer・外部テクスチャをワーカーに 1 組だけ作り、current にしておく。
    private static boolean ensureEgl() {
        if (textureId != 0) {
            return true;
        }
        EGLDisplay display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] version = new int[2];
        if (display == EGL14.EGL_NO_DISPLAY || !EGL14.eglInitialize(display, version, 0, version, 1)) {
            return false;
        }
        int[] attrs = {
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT,
            EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_NONE,
        };
        EGLConfig[] configs = new EGLConfig[1];
        int[] count = new int[1];
        if (!EGL14.eglChooseConfig(display, attrs, 0, configs, 0, 1, count, 0) || count[0] < 1) {
            return false;
        }
        EGLContext context = EGL14.eglCreateContext(display, configs[0], EGL14.EGL_NO_CONTEXT,
                new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
        if (context == EGL14.EGL_NO_CONTEXT) {
            return false;
        }
        EGLSurface surface = EGL14.eglCreatePbufferSurface(display, configs[0],
                new int[] {EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE}, 0);
        if (surface == EGL14.EGL_NO_SURFACE || !EGL14.eglMakeCurrent(display, surface, surface, context)) {
            if (surface != EGL14.EGL_NO_SURFACE) {
                EGL14.eglDestroySurface(display, surface);
            }
            EGL14.eglDestroyContext(display, context);
            return false;
        }
        int[] tex = new int[1];
        GLES20.glGenTextures(1, tex, 0);
        if (tex[0] == 0) {
            // current なコンテキストでは起きない想定。起きたら作った資源を壊して開始の失敗として返す（次の `start` で作り直す）。
            EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
            EGL14.eglDestroySurface(display, surface);
            EGL14.eglDestroyContext(display, context);
            return false;
        }
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, tex[0]);
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR);
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR);
        textureId = tex[0];
        return true;
    }

    // ---- 許可・ライフサイクル（UI スレッド） ----

    private void requestPermission() {
        final int gen;
        synchronized (lock) {
            if (state != S_AWAITING_PERMISSION) {
                return;
            }
            gen = generation;
        }
        if (permissionInFlight) {
            return; // ダイアログは同時に 1 つ。結果で今の要求を判定する。
        }
        if (!resumed || activity.isFinishing() || activity.isDestroyed()) {
            permissionPending = true; // 前景へ戻ったときにもう一度評価する（契約表 2）。
            return;
        }
        permissionPending = false;
        permissionInFlight = true;
        permissionGeneration = gen;
        permissionLauncher.launch(Manifest.permission.CAMERA);
    }

    private void onPermissionResult(boolean granted) {
        permissionInFlight = false;
        final int gen;
        synchronized (lock) {
            if (state != S_AWAITING_PERMISSION) {
                return; // 止められた・別の世代へ進んだ後の結果。
            }
            gen = generation;
        }
        if (gen != permissionGeneration) {
            // 前の世代の要求の結果。捨てて今の要求を許可の状態から評価し直す（未許可なら要求を出すか前景で出す）。
            if (activity.checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
                requestPermission();
                return;
            }
            granted = true;
        }
        if (granted) {
            WORKER.post(() -> openSession(gen));
        } else {
            WORKER.post(() -> fail(gen, READ_DENIED));
        }
    }

    private void onResume() {
        resumed = true;
        if (permissionPending) {
            permissionPending = false;
            requestPermission();
        }
        final boolean wasBackground;
        final int gen;
        synchronized (lock) {
            wasBackground = background;
            background = false;
            gen = generation;
        }
        if (wasBackground) {
            WORKER.post(() -> resumeFromBackground(gen));
            nativeOnArBackground(false);
        }
    }

    // 許可ダイアログによる onPause は背景にしない（camera-preview-stream と同じ）。背景は AR の状態に関係なく記録し、
    // 停止中に背景へ移った後の `start` も前景に戻るまで `resume` しない（`openSession` が `background` を見る）。
    private void onPause() {
        resumed = false;
        if (permissionInFlight) {
            return;
        }
        synchronized (lock) {
            if (background) {
                return;
            }
            background = true;
            hasValue = false;
        }
        WORKER.post(this::pauseForBackground);
        nativeOnArBackground(true);
    }
}

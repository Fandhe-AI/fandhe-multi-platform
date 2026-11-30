package android.os;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。
public final class Looper {
    private static final Looper MAIN = new Looper();

    public static Looper getMainLooper() {
        return MAIN;
    }
}

package android.os;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。投げた処理は捨てる。
public class Handler {
    public Handler(Looper looper) {}

    public final boolean post(Runnable r) {
        return true;
    }
}

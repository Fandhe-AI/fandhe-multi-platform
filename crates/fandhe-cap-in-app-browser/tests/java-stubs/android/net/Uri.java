package android.net;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。試験では呼ばない。
public abstract class Uri {
    public static Uri parse(String s) {
        throw new UnsupportedOperationException();
    }

    public abstract String getScheme();

    public abstract String getHost();

    public abstract String getUserInfo();
}

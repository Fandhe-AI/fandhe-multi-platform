package android.app;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。InAppBrowserHelper が使う分だけ持つ。
public class Activity {
    public boolean isFinishing() {
        return false;
    }

    public boolean isDestroyed() {
        return false;
    }
}

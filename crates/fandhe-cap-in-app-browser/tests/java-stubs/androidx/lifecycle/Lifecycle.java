package androidx.lifecycle;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。
public abstract class Lifecycle {
    public enum State {
        RESUMED;

        public boolean isAtLeast(State state) {
            return compareTo(state) >= 0;
        }
    }

    public abstract State getCurrentState();
}

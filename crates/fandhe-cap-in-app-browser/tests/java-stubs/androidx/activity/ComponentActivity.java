package androidx.activity;

import android.app.Activity;
import androidx.lifecycle.Lifecycle;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。
public class ComponentActivity extends Activity {
    public Lifecycle getLifecycle() {
        throw new UnsupportedOperationException();
    }
}

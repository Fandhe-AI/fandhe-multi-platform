package androidx.browser.customtabs;

import android.app.Activity;
import android.net.Uri;

// JVM 試験用の最小の代役（tests/activity_ref.rs）。試験では呼ばない。
public final class CustomTabsIntent {
    public void launchUrl(Activity context, Uri url) {
        throw new UnsupportedOperationException();
    }

    public static final class Builder {
        public CustomTabsIntent build() {
            return new CustomTabsIntent();
        }
    }
}

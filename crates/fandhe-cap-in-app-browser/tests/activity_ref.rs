//! in-app-browser の Android ヘルパー（`InAppBrowserHelper.java`）が Activity を強く握らないことを
//! JVM で確かめる（Issue #755）。
//!
//! android.* と androidx.* は `tests/java-stubs/` の最小の代役で置き換え、端末なしに javac・java で回す。
//! JDK が無い環境では何もせず通す（CI の ubuntu-latest には JDK がある）。`JAVA_HOME` があればその `bin` を使う。

use std::path::{Path, PathBuf};
use std::process::Command;

fn java_tool(name: &str) -> Option<PathBuf> {
    let tool = match std::env::var_os("JAVA_HOME") {
        Some(home) => Path::new(&home).join("bin").join(name),
        None => PathBuf::from(name),
    };
    // macOS の /usr/bin/javac は JDK が無いと失敗する stub なので、実際に起動して確かめる。
    let ok = Command::new(&tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    ok.then_some(tool)
}

fn java_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("試験の Java を読める") {
        let path = entry.expect("項目を読める").path();
        if path.is_dir() {
            java_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "java") {
            out.push(path);
        }
    }
}

#[test]
fn helper_does_not_retain_activity() {
    let (Some(javac), Some(java)) = (java_tool("javac"), java_tool("java")) else {
        eprintln!("JDK が見つからないため skip");
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("in-app-browser-activity-ref");
    let mut sources = vec![
        root.join("android/java/com/fandhe/platform/InAppBrowserHelper.java"),
        root.join(
            "../fandhe-platform-android/android/java/com/fandhe/platform/RequestTracker.java",
        ),
    ];
    java_files(&root.join("tests/java"), &mut sources);
    java_files(&root.join("tests/java-stubs"), &mut sources);
    let status = Command::new(javac)
        .arg("-d")
        .arg(&out)
        .args(&sources)
        .status()
        .expect("javac を起動できる");
    assert!(status.success(), "javac が失敗した");
    let status = Command::new(java)
        .arg("-cp")
        .arg(&out)
        .arg("com.fandhe.platform.InAppBrowserActivityRefCheck")
        .status()
        .expect("java を起動できる");
    assert!(status.success(), "InAppBrowserActivityRefCheck が失敗した");
}

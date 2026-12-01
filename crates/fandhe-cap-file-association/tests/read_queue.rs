//! Android の本体側の直列キュー（`FileReadQueue.java`）の状態遷移を JVM で確かめる（Issue #451）。
//!
//! キューは Android の型に触れないので、代役なしに javac・java で回す。タイマーは手で発火し、時間を待たない。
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

#[test]
fn read_queue_state_transitions() {
    let (Some(javac), Some(java)) = (java_tool("javac"), java_tool("java")) else {
        eprintln!("JDK が見つからないため skip");
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("file-association-read-queue");
    let status = Command::new(javac)
        .arg("-d")
        .arg(&out)
        .arg(root.join("android/java/com/fandhe/platform/FileReadQueue.java"))
        .arg(root.join("tests/java/com/fandhe/platform/FileReadQueueCheck.java"))
        .status()
        .expect("javac を起動できる");
    assert!(status.success(), "javac が失敗した");
    let status = Command::new(java)
        .arg("-cp")
        .arg(&out)
        .arg("com.fandhe.platform.FileReadQueueCheck")
        .status()
        .expect("java を起動できる");
    assert!(status.success(), "FileReadQueueCheck が失敗した");
}

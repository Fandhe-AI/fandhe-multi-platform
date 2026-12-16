//! iOS の拡張 `FandheFileProvider`（`ios/provider/`）の変更列挙を macOS で確かめる（`tests/provider_changes.swift`）。
//! 消した書類を `didDeleteItems` で返し anchor を進めること、置いた・書き換えた書類を返すこと。実機は要らない。
#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
fn working_set_changes_report_deleted_and_updated_items() {
    let exe = concat!(env!("CARGO_TARGET_TMPDIR"), "/file_provider_changes");
    let dir = env!("CARGO_MANIFEST_DIR");
    let built = Command::new("xcrun")
        // `.cargo/config.toml` の値が残ると iOS 向けにビルドする。
        .env_remove("IPHONEOS_DEPLOYMENT_TARGET")
        .args(["--sdk", "macosx", "swiftc", "-parse-as-library", "-o", exe])
        .arg(format!("{dir}/ios/provider/FandheFileProvider.swift"))
        .arg(format!("{dir}/tests/provider_changes.swift"))
        .status()
        .expect("xcrun swiftc を起動できる");
    assert!(built.success());
    let out = Command::new(exe).output().expect("検査を起動できる");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}: {text}", out.status);
}

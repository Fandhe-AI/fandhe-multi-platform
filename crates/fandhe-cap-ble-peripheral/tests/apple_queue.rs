//! Apple 実装の専用キューの検査（`queue.m`、Issue #1741）。`start` が戻った後の停止が必ず効くこと、番号が違えば
//! 止めないこと、通知の中から止めても固まらないことを確かめる。実機と Bluetooth の許可は要らない。
#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
fn stop_after_start_always_stops_its_own_number() {
    let exe = concat!(env!("CARGO_TARGET_TMPDIR"), "/ble_peripheral_queue");
    let built = Command::new("xcrun")
        // `.cargo/config.toml` の値が残ると、clang が iOS 向けにビルドする。
        .env_remove("IPHONEOS_DEPLOYMENT_TARGET")
        .args(["clang", "-fobjc-arc", "-framework", "Foundation"])
        .args(["-framework", "CoreBluetooth", "-o", exe])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/queue.m"))
        .status()
        .expect("xcrun clang を起動できる");
    assert!(built.success());
    let out = Command::new(exe).output().expect("検査を起動できる");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}: {text}", out.status);
}

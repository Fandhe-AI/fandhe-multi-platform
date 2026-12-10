//! ObjC 実装のコンパイル。コンパイルとリンクの手順は `fandhe-platform-apple`（feature `build`）の helper に集約している。
//! framework の宣言は `Cargo.toml` の `[package.metadata.fandhe.ios]`（macOS は `.macos`）と一致させる。

use fandhe_platform_apple::build::{compile_objc, target_is_ios, target_is_macos};

fn main() {
    // macOS・iOS の .m が共有するヘッダ（compile_objc は .m だけを見張る）。
    println!("cargo:rerun-if-changed=apple/fandhe_wifi_net.h");
    if target_is_macos() {
        compile_objc(
            "macos/fandhe_macos_wifi_info.m",
            &["CoreLocation", "CoreWLAN", "Foundation"],
        );
    } else if target_is_ios() {
        compile_objc(
            "ios/fandhe_ios_wifi_info.m",
            &["CoreLocation", "Foundation", "NetworkExtension"],
        );
    }
}

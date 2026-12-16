//! iOS・macOS の ObjC 実装のコンパイル。
//!
//! コンパイルとリンクの手順は `fandhe-platform-apple`（feature `build`）の helper に集約している。
//! Apple 以外では何もしない。framework の宣言（`AVFoundation` 等）は `Cargo.toml` の
//! `[package.metadata.fandhe.ios]`・`.macos` と一致させる（cargo-fandhe の突き合わせテストが検証する）。

use fandhe_platform_apple::build::{compile_objc, target_is_ios, target_is_macos};

fn main() {
    if target_is_ios() {
        compile_objc(
            "ios/fandhe_ios_camera.m",
            &["AVFoundation", "CoreGraphics", "UIKit"],
        );
    }
    if target_is_macos() {
        compile_objc(
            "macos/fandhe_macos_camera.m",
            &["AVFoundation", "CoreMedia", "CoreVideo"],
        );
    }
}

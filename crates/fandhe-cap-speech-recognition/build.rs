//! ObjC 実装のコンパイル。コンパイルとリンクの手順は `fandhe-platform-apple`（feature `build`）の helper に集約している。
//! framework の宣言は `Cargo.toml` の `[package.metadata.fandhe.ios]`（macOS は `.macos`）と一致させる。
//! `UIKit`・`Foundation` は基盤のため宣言には書かない。

use fandhe_platform_apple::build::{compile_objc, target_is_ios, target_is_macos};

fn main() {
    if target_is_ios() {
        compile_objc(
            "apple/fandhe_apple_speech_recognition.m",
            &["AVFoundation", "Foundation", "Speech", "UIKit"],
        );
    } else if target_is_macos() {
        // Foundation は `.m` が直接使う（試験の実行体のリンクにも要る。#1741 で試験から停止の FFI へ届くようになった）。
        compile_objc(
            "apple/fandhe_apple_speech_recognition.m",
            &["AVFoundation", "Foundation", "Speech"],
        );
    }
}

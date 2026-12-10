//! iOS・macOS の ObjC 実装（`ios/fandhe_ios_share_receive.m`・`macos/fandhe_macos_share_receive.m`）をコンパイルする。
//!
//! 呼び出し元は `src/ios.rs`・`src/macos.rs`（C ABI 経由）。コンパイルとリンクの手順は
//! `fandhe-platform-apple`（feature `build`）の helper に任せる。iOS の Share Extension（`ios/extension/`）は
//! 別のターゲットで、ここではコンパイルしない（宣言は `Cargo.toml` の `ios.extensions`）。

use fandhe_platform_apple::build::{compile_objc, target_is_ios, target_is_macos};

fn main() {
    if target_is_ios() {
        compile_objc("ios/fandhe_ios_share_receive.m", &["Foundation"]);
    }
    if target_is_macos() {
        compile_objc(
            "macos/fandhe_macos_share_receive.m",
            &["AppKit", "Foundation"],
        );
    }
}

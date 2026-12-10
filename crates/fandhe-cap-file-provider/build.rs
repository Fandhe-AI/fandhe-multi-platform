//! iOS の ObjC 薄層（`ios/fandhe_ios_file_provider.m`）をコンパイルする。呼び出し元は `src/ios.rs`（C ABI）。
//! File Provider の拡張（`ios/provider/`）は別のターゲットで、ここではコンパイルしない（宣言は `Cargo.toml` の `ios.extensions`）。

use fandhe_platform_apple::build::{compile_objc, target_is_ios};

fn main() {
    if target_is_ios() {
        compile_objc(
            "ios/fandhe_ios_file_provider.m",
            &["Foundation", "FileProvider"],
        );
    }
}

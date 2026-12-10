//! iOS の Swift 薄層（`ios/fandhe_ios_home_widget.swift`）のコンパイル。手順は `fandhe-platform-apple`（feature `build`）の helper。
//! framework は `Cargo.toml` の `[package.metadata.fandhe.ios]` と一致させる。
//! swiftc が出すリンク指定は `export_link_args`（`Cargo.toml` の `links`）経由で最終成果物へ届ける。

use fandhe_platform_apple::build::{SwiftLib, compile_swift, export_link_args, target_is_ios};

fn main() {
    if target_is_ios() {
        compile_swift(&SwiftLib {
            srcs: &["ios/fandhe_ios_home_widget.swift"],
            lib: "fandhe_ios_home_widget",
            module: "FandheHomeWidgetBridge",
            framework: "WidgetKit",
            weak: false,
            require_env: "FANDHE_REQUIRE_HOME_WIDGET",
            tag: "home_widget",
        });
    }
    export_link_args();
}

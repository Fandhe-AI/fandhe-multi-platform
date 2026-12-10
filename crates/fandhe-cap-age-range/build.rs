//! iOS の Swift 薄層 `ios/fandhe_ios_age_range.swift` のコンパイル。手順は `fandhe-platform-apple`（feature `build`）の helper。
//!
//! DeclaredAgeRange（iOS 26 以降）は Swift 専用 API のため swiftc で組み、古い OS でも起動できるよう弱リンクにする。
//! `FANDHE_REQUIRE_AGE_RANGE=1`（本番・配布ビルド）では xcrun が無いときにスキップせず panic する。
//! 弱リンク・rpath の link 指定は `export_link_args`（`Cargo.toml` の `links`）で最終成果物へ届ける。

use fandhe_platform_apple::build::{SwiftLib, compile_swift, export_link_args, target_is_ios};

fn main() {
    if target_is_ios() {
        compile_swift(&SwiftLib {
            srcs: &["ios/fandhe_ios_age_range.swift"],
            lib: "fandhe_ios_age_range",
            module: "FandheIosAgeRangeBridge",
            framework: "DeclaredAgeRange",
            weak: true,
            require_env: "FANDHE_REQUIRE_AGE_RANGE",
            tag: "age-range",
        });
    }
    export_link_args();
}

//! iOS の ObjC 実装のコンパイル。framework は `Cargo.toml` の `[package.metadata.fandhe.ios]` と一致させる。

use fandhe_platform_apple::build::{compile_objc, target_is_ios};

fn main() {
    if target_is_ios() {
        compile_objc("ios/fandhe_ios_cloud_kv_sync.m", &["Foundation"]);
    }
}

//! デスクトップ・iOS の実行体。入口の中身は `lib.rs` の `#[fandhe::main]`。
#![forbid(unsafe_code)]

fn main() -> Result<(), fandhe::app::LaunchError> {
    fandhe_bench_app::main()
}

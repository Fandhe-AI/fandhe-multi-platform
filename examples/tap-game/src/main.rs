//! デスクトップ・iOS の実行体。入口の中身は `lib.rs` の `#[fandhe::main]`。
// Windows の release で、窓の後ろにコンソール窓を出さない。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

fn main() -> Result<(), fandhe::app::LaunchError> {
    fandhe_tap_game::main()
}

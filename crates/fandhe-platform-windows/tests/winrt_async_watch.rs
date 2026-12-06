//! `winrt_async` の監視役の OS に依らない部分を、どの host でも試験する入口（クレート本体は Windows 以外で空のため）。

#[path = "../src/winrt_async/watch.rs"]
mod watch;

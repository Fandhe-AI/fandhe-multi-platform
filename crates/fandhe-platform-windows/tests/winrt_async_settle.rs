//! `winrt_async` の OS に依らない手順を、どの host でも試験する入口（クレート本体は Windows 以外で空のため）。

#[path = "../src/winrt_async/settle.rs"]
mod settle;

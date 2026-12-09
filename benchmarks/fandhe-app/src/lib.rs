//! Flutter・ネイティブと比べる fandhe 側のアプリ（#1971、表と測り方は `benchmarks/README.md`）。
//!
//! 画面は `fandhe::sample_screen()`。Flutter（`benchmarks/memory/flutter/`）と
//! ネイティブ（`benchmarks/coldstart/`）も同じ 6 要素と見出しで作る。
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use std::path::PathBuf;
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};

use fandhe::app::{ProxyApp, ProxyAppDyn};
use fandhe::{egui, sample_screen, SampleState, Screen};

/// 最初のフレームの画面を組んだ時刻を書くファイル名。3 種のアプリで同じ名前・同じ中身（UNIX 時刻の ms）。
pub const MARK_FILE: &str = "first_frame_epoch_ms";

/// Android の印の置き場（アプリの cache）。Rust からはアプリのディレクトリを引けないため固定で書く。
#[cfg(target_os = "android")]
const MARK_DIR: &str = "/data/data/com.fandhe.bench.app/cache";

fn mark_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    return PathBuf::from(MARK_DIR);
    #[cfg(not(target_os = "android"))]
    std::env::temp_dir()
}

/// 印の中身。UNIX 時刻の ms を 10 進で書く。
pub fn mark_contents(now: SystemTime) -> String {
    now.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
        .to_string()
}

/// 画面を組む。最初の 1 回だけ印を書く（計測側が起動を指示した時刻と引き算する）。
fn screen(_: &SampleState) -> Screen<SampleState> {
    static MARK: Once = Once::new();
    MARK.call_once(|| {
        // 書けなくてもアプリは止めない。印が無ければ計測側がその回を失敗にする。
        let _ = std::fs::write(mark_dir().join(MARK_FILE), mark_contents(SystemTime::now()));
    });
    sample_screen()
}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    Box::new(ProxyApp::with_screen_fn(
        ctx,
        screen,
        SampleState::default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn mark_contents_is_epoch_millis() {
        let t = UNIX_EPOCH + Duration::from_millis(1_765_000_000_123);
        assert_eq!(mark_contents(t), "1765000000123");
    }
}

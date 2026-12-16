//! Flutter・ネイティブと比べる fandhe 側のアプリ（#1971、表と測り方は `benchmarks/README.md`）。
//!
//! 画面は `fandhe::sample_screen()`。Flutter（`benchmarks/memory/flutter/`）と
//! ネイティブ（`benchmarks/coldstart/`）も同じ 6 要素と見出しで作る。
// Android は生成される `android_main` が `no_mangle` を伴うため deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use fandhe::app::{ProxyApp, ProxyAppDyn};
use fandhe::{egui, sample_screen, SampleState};

/// 最初のフレームを描いた時刻を書くファイル名。3 種のアプリで同じ名前・同じ中身（UNIX 時刻の ms）。
pub const MARK_FILE: &str = "first_frame_epoch_ms";

/// Android のアプリの cache を、プロセスの `cmdline`（`/proc/self/cmdline` の中身）から導く。
///
/// Android のプロセス名は既定で application-id（`Cargo.toml` の
/// `[package.metadata.fandhe-app.android]`）なので、ID を 2 か所で持たずに済む。
/// `:` 以降は別プロセスの接尾辞として落とす。名前が取れないとき、`/data/data` の外を指しうる名前
/// （`/` を含む・ちょうど `.` か `..`）のときは `None`。
pub fn android_cache_dir(cmdline: &[u8]) -> Option<PathBuf> {
    let name = cmdline.split(|&b| b == 0).next()?;
    let name = std::str::from_utf8(name).ok()?.split(':').next()?;
    if matches!(name, "" | "." | "..") || name.contains('/') {
        return None;
    }
    Some(PathBuf::from(format!("/data/data/{name}/cache")))
}

fn mark_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    if let Some(dir) = std::fs::read("/proc/self/cmdline")
        .ok()
        .and_then(|c| android_cache_dir(&c))
    {
        return dir;
    }
    std::env::temp_dir()
}

/// 印の中身。UNIX 時刻の ms を 10 進で書く。
pub fn mark_contents(now: SystemTime) -> String {
    now.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
        .to_string()
}

/// 最初のフレームを描き終えた後に 1 度だけ `path` へ印を書くよう `ctx` に仕込む。
///
/// fandhe には描画の後に呼ばれる口が無い。egui は `run` が返った後に描画（テッセレーションと提出）するため、
/// 2 つ目のフレームの頭（`cumulative_frame_nr() >= 1`）を「最初のフレームを描いた後」とみなす。
/// 1 つ目のフレームで再描画を求め、2 つ目がすぐ来るようにする。ずれは最大 1 フレームで、fandhe に不利な向き。
pub fn install_first_frame_mark(ctx: &egui::Context, path: &Path) {
    let path = path.to_path_buf();
    let once = Once::new();
    ctx.on_begin_pass(
        "first_frame_mark",
        Arc::new(move |ctx| {
            if ctx.cumulative_frame_nr() == 0 {
                ctx.request_repaint();
                return;
            }
            once.call_once(|| {
                // 書けなくてもアプリは止めない。印が無ければ計測側がその回を失敗にするので、原因だけ残す。
                // Android では stderr が logcat に出ない（logger を持たないため）。端末では印の有無で見る。
                let contents = mark_contents(SystemTime::now());
                if let Err(e) = std::fs::write(&path, &contents) {
                    eprintln!("first_frame_mark: {} に書けない: {e}", path.display());
                }
                log_mark_to_logcat(contents);
            });
        }),
    );
}

/// Android の実機では release のアプリの cache を adb から読めない（`run-as` は debuggable のみ）ため、
/// 同じ中身を logcat（タグ `first_frame_mark`）にも出す。logger を持たないので `/system/bin/log` に頼む。
/// 時刻は呼ぶ前に決めてあり、子プロセスの起動は別スレッドで待つので、印の値と描画を遅らせない。
#[cfg(target_os = "android")]
fn log_mark_to_logcat(contents: String) {
    std::thread::spawn(move || {
        let _ = std::process::Command::new("/system/bin/log")
            .args(["-t", "first_frame_mark", &contents])
            .status();
    });
}

#[cfg(not(target_os = "android"))]
fn log_mark_to_logcat(_contents: String) {}

#[fandhe::main]
fn app(ctx: &egui::Context) -> Box<dyn ProxyAppDyn> {
    install_first_frame_mark(ctx, &mark_dir().join(MARK_FILE));
    Box::new(ProxyApp::with_screen_fn(
        ctx,
        |_: &SampleState| sample_screen(),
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

    #[test]
    fn android_cache_dir_follows_process_name() {
        assert_eq!(
            android_cache_dir(b"com.fandhe.bench.app\0"),
            Some(PathBuf::from("/data/data/com.fandhe.bench.app/cache"))
        );
        assert_eq!(
            android_cache_dir(b"com.example.x:remote\0"),
            Some(PathBuf::from("/data/data/com.example.x/cache"))
        );
        assert_eq!(android_cache_dir(b""), None);
        assert_eq!(android_cache_dir(b"../x\0"), None);
        assert_eq!(android_cache_dir(b"..\0"), None);
        assert_eq!(android_cache_dir(b".:svc\0"), None);
    }

    /// 印は最初のフレームの中では書かず、それを描き終えた後（2 つ目のフレームの頭）に書く。
    #[test]
    fn mark_is_written_after_the_first_frame() {
        let dir = std::env::temp_dir().join(format!("fandhe-bench-mark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("一時ディレクトリを作れる");
        let path = dir.join(MARK_FILE);
        let _ = std::fs::remove_file(&path);

        let ctx = egui::Context::default();
        install_first_frame_mark(&ctx, &path);

        let _ = ctx.run(egui::RawInput::default(), |_| {});
        assert!(!path.exists(), "最初のフレームの中では書かない");

        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let written = std::fs::read_to_string(&path).expect("2 つ目のフレームの頭で書く");
        assert!(written.parse::<u128>().is_ok());

        std::fs::remove_dir_all(&dir).expect("後片付け");
    }
}

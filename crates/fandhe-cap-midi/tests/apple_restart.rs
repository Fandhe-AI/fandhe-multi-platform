//! 停止を挟まずに `start` し直しても、新しい受け手にノートが届くことの検査（Issue #1750）。
//! 送り元は `virtual_source.c`（CoreMIDI の仮想ソース）で、実機は要らない。
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use fandhe_cap_midi::{MidiEvent, MidiSink, platform_midi};

/// ノートが届くたびに `name` を送る受け手。
fn sink(name: &'static str, tx: &Sender<&'static str>) -> MidiSink {
    let tx = tx.clone();
    Arc::new(move |event| {
        if matches!(event, MidiEvent::Notes(_)) {
            let _ = tx.send(name);
        }
        true
    })
}

/// 仮想の送り元を起動する。用意ができなければ `None`。
fn start_source(exe: &str) -> Option<Child> {
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("仮想の送り元を起動できる");
    let mut ready = String::new();
    BufReader::new(child.stdout.take().expect("stdout"))
        .read_line(&mut ready)
        .expect("stdout を読める");
    if ready == "ready\n" {
        return Some(child);
    }
    let _ = child.wait();
    None
}

#[test]
fn restart_without_stop_delivers_notes_to_new_sink() {
    let exe = concat!(env!("CARGO_TARGET_TMPDIR"), "/midi_virtual_source");
    let built = Command::new("xcrun")
        // `.cargo/config.toml` の値が残ると、clang が iOS 向けにビルドする。
        .env_remove("IPHONEOS_DEPLOYMENT_TARGET")
        .args(["clang", "-framework", "CoreMIDI", "-framework"])
        .args(["CoreFoundation", "-o", exe])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/virtual_source.c"
        ))
        .status()
        .expect("xcrun clang を起動できる");
    assert!(built.success());
    // 直前の MIDI クライアントが終わった直後は、OS 側の都合で作成に失敗することがある。
    // そのプロセスの中では直らないため、起動し直す。
    let mut source = (0..5)
        .find_map(|_| start_source(exe))
        .expect("仮想の送り元を用意できる");
    let mut keys = source.stdin.take().expect("stdin");

    let (tx, rx) = channel();
    let mut play = || {
        writeln!(keys).expect("送り元が動いている");
        rx.recv_timeout(Duration::from_secs(10))
    };

    platform_midi().start(sink("1", &tx)).expect("開始できる");
    assert_eq!(play(), Ok("1"));
    platform_midi().start(sink("2", &tx)).expect("開始できる");
    assert_eq!(play(), Ok("2"), "停止を挟まない 2 回目の start");

    // 通知の中からの start も固まらず、次の受け手に届く。
    let restart = sink("restarted", &tx);
    let next = sink("3", &tx);
    platform_midi()
        .start(Arc::new(move |event| {
            if matches!(event, MidiEvent::Notes(_)) {
                platform_midi().start(next.clone()).expect("開始できる");
                return restart(event);
            }
            true
        }))
        .expect("開始できる");
    assert_eq!(play(), Ok("restarted"));
    assert_eq!(play(), Ok("3"), "通知の中からの start");

    platform_midi().stop();
    drop(keys);
    assert!(source.wait().expect("送り元が終わる").success());
}

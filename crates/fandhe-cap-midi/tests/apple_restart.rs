//! 通知の中も含めて `start` / `stop` / `stop_if` を呼んだ後に、今の受け手へノートが届くことの検査（Issue #1750）。
//! 送り元は `virtual_source.c`（CoreMIDI の仮想ソース）で、実機は要らない。
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use fandhe_cap_midi::{MidiEvent, MidiSink, platform_midi};

/// 開始が確定すると `started`、ノートが届くたびに `name` を送る受け手。
fn sink(name: &'static str, tx: &Sender<&'static str>) -> MidiSink {
    let tx = tx.clone();
    Arc::new(move |event| {
        let _ = match event {
            MidiEvent::Started { .. } => tx.send("started"),
            MidiEvent::Notes(_) => tx.send(name),
            _ => Ok(()),
        };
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
fn notes_reach_the_current_sink_after_restart_and_stop() {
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

    let midi = platform_midi();
    let (tx, rx) = channel();
    let next = || rx.recv_timeout(Duration::from_secs(10));
    let mut play = || {
        writeln!(keys).expect("送り元が動いている");
        next()
    };

    let first = midi.start(sink("1", &tx)).expect("開始できる");
    assert_eq!(next(), Ok("started"));
    assert_eq!(play(), Ok("1"));
    midi.start(sink("2", &tx)).expect("開始できる");
    assert_eq!(next(), Ok("started"));
    assert_eq!(play(), Ok("2"), "停止を挟まない 2 回目の start");
    midi.stop_if(first);
    assert_eq!(play(), Ok("2"), "置き換えられた番号の stop_if");

    // 通知の中から呼んでも固まらず、始め直した受け手に届く。
    for by in ["start", "stop", "stop_if"] {
        let (inside, after) = (sink("inside", &tx), sink("after", &tx));
        let number = Arc::new(OnceLock::new());
        let own = number.clone();
        let started = midi.start(Arc::new(move |event| {
            let notes = matches!(event, MidiEvent::Notes(_));
            let alive = inside(event);
            if notes {
                match by {
                    "stop" => midi.stop(),
                    "stop_if" => midi.stop_if(*own.get().expect("番号")),
                    _ => {}
                }
                midi.start(after.clone()).expect("開始できる");
            }
            alive
        }));
        number.set(started.expect("開始できる")).expect("1 回だけ");
        assert_eq!(next(), Ok("started"));
        assert_eq!(play(), Ok("inside"), "通知の中からの {by}");
        assert_eq!(next(), Ok("started"), "通知の中からの {by}");
        assert_eq!(play(), Ok("after"), "通知の中からの {by}");
    }

    midi.stop();
    drop(keys);
    assert!(source.wait().expect("送り元が終わる").success());
}

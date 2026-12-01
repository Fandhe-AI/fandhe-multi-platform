//! 試験用のローカルの HTTP サーバー（実ネットワークに出ない。http-get の試験と同じ手法）。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// 接続ごとに要求（頭と本文）を読み、`respond(要求のバイト列)` を書いて閉じる。`http://127.0.0.1:<port>` を返す。
pub(crate) fn serve(respond: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static) -> String {
    listen(move |mut stream| {
        let request = read_request(&mut stream);
        let _ = stream.write_all(&respond(request));
    })
}

/// 頭と本文の一部を返し、返した送り口を落とすまで残りを返さないサーバー。
pub(crate) fn stalled_body() -> (String, Sender<()>) {
    let (release, gate): (Sender<()>, Receiver<()>) = channel();
    let gate = Mutex::new(gate);
    let url = listen(move |mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab");
        let _ = stream.flush();
        let _ = gate.lock().map(|g| g.recv());
    });
    (url, release)
}

/// 要求を読んだら何も返さずに閉じるサーバー（通信の失敗）。
pub(crate) fn closing() -> String {
    listen(|mut stream| {
        read_request(&mut stream);
    })
}

/// 接続ごとに別のスレッドで `handle` を呼ぶ。`http://127.0.0.1:<port>` を返す。
fn listen(handle: impl Fn(TcpStream) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind は成功する");
    let base = format!("http://{}", listener.local_addr().expect("local_addr"));
    let handle = Arc::new(handle);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handle = handle.clone();
            std::thread::spawn(move || handle(stream));
        }
    });
    base
}

/// 返した送り口を落とすまで応答を返さないサーバー（その後は 200 を返す）。
pub(crate) fn held() -> (String, Sender<()>) {
    let (release, gate): (Sender<()>, Receiver<()>) = channel();
    let gate = Mutex::new(gate);
    let url = serve(move |_| {
        // 送り口が落ちると `recv` が `Err` で戻る。
        let _ = gate.lock().map(|g| g.recv());
        reply("200 OK", "", b"")
    });
    (url, release)
}

/// HTTP/1.1 の応答のバイト列。`headers` は `Name: value\r\n` を並べたもの。
pub(crate) fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

/// 要求の頭と、`Content-Length` ぶんの本文を読む。
fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            if buf.len() >= end + 4 + len {
                return buf;
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return buf,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

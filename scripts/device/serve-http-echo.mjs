#!/usr/bin/env node
// HTTP の送信（http-request、Issue #1483）のカタログの画面の確認用の送信先。本文をそのまま返す。
// 開発・実機確認専用の道具で、配布物ではない。Node 標準のみを使い、npm 依存を足さない。
//
// 使い方:
//   node scripts/device/serve-http-echo.mjs [--host <addr>] [--port <n>]
//
// - 既定は 127.0.0.1:8788。--host はループバックと RFC 1918 の私設 IPv4 だけ（serve-upload-sink.mjs と同じ規則。
//   実機から Mac の LAN IP で届かせるとき。アプリは FANDHE_HTTP_REQUEST_URL=http://<LAN IP>:8788 でビルドする）。
// - /echo: 受けた本文と Content-Type をそのまま 200 で返す。?delay=<秒>（0〜60）だけ待ってから返す（期限切れの確認用）。
// - /echo 以外は 404 と本文 "not found"。解けない要求先（`//[` など）は 400。本文が上限（8 MiB）を超えたら 413。
// - Web（別 origin のページ）から送れるよう、どの応答にも Access-Control-Allow-Origin: * を付け、OPTIONS に 204 を返す。
// - ログは method・path・bytes・status だけ。ヘッダと本文は出さない。

import http from "node:http";
import { pathToFileURL } from "node:url";

import { MAX_BYTES, isAllowedHost } from "./serve-upload-sink.mjs";

export function handle(req, res) {
  let url;
  try {
    url = new URL(req.url ?? "/", "http://localhost");
  } catch {
    // `GET //[` のような解けない要求先で投げた例外がサーバーごと落とさないよう、400 で返す。
  }
  const done = (status, headers, body, bytes = 0) => {
    res.writeHead(status, { "Access-Control-Allow-Origin": "*", ...headers });
    res.end(body);
    console.log(`${req.method} ${url?.pathname ?? "(invalid)"} bytes=${bytes} status=${status}`);
  };
  res.on("error", () => {});
  if (!url) {
    req.resume();
    return done(400, { "Content-Type": "text/plain" }, "bad request");
  }
  if (req.method === "OPTIONS") {
    req.resume();
    return done(204, {
      "Access-Control-Allow-Methods": "GET, POST, PUT, PATCH, DELETE",
      "Access-Control-Allow-Headers": "Content-Type, Authorization",
      "Access-Control-Max-Age": "600",
    });
  }
  if (url.pathname !== "/echo") {
    req.resume();
    return done(404, { "Content-Type": "text/plain" }, "not found");
  }
  const chunks = [];
  let bytes = 0;
  req.on("data", (chunk) => {
    bytes += chunk.length;
    if (bytes <= MAX_BYTES) chunks.push(chunk);
  });
  req.on("end", () => {
    if (bytes > MAX_BYTES) return done(413, {}, undefined, bytes);
    const delay = Math.min(Math.max(Number(url.searchParams.get("delay")) || 0, 0), 60);
    const type = req.headers["content-type"] ?? "text/plain; charset=utf-8";
    setTimeout(() => done(200, { "Content-Type": type }, Buffer.concat(chunks), bytes), delay * 1000);
  });
  req.on("error", () => {});
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const args = { host: "127.0.0.1", port: 8788 };
  const argv = process.argv.slice(2);
  for (let i = 0; i < argv.length; i += 2) {
    const [key, value] = [argv[i], argv[i + 1]];
    if (key === "--host" && isAllowedHost(value)) args.host = value;
    else if (key === "--port" && Number.isInteger(Number(value)) && value > 0 && value < 65536) args.port = Number(value);
    else {
      console.error("使い方: serve-http-echo.mjs [--host <ループバックか私設 IPv4>] [--port <1〜65535>]");
      process.exit(2);
    }
  }
  http.createServer(handle).listen(args.port, args.host, () => {
    console.log(`http echo: http://${args.host}:${args.port}/echo`);
  });
}

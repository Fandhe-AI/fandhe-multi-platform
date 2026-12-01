// serve-http-echo.mjs の単体テスト（`node --test scripts/device/serve-http-echo.test.mjs`）。
import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { after, before, describe, it } from "node:test";

import { handle } from "./serve-http-echo.mjs";

describe("serve-http-echo", () => {
  let server;
  let port;
  const quiet = console.log;

  before(async () => {
    console.log = () => {};
    server = http.createServer(handle);
    await new Promise((r) => server.listen(0, "127.0.0.1", r));
    port = server.address().port;
  });
  after(() => {
    console.log = quiet;
    server.close();
  });

  const send = (method, path, body, headers = {}) =>
    new Promise((resolve, reject) => {
      const req = http.request({ host: "127.0.0.1", port, method, path, headers }, (res) => {
        let text = "";
        res.on("data", (c) => (text += c));
        res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, text }));
      });
      req.on("error", reject);
      req.end(body);
    });

  it("本文と Content-Type をそのまま返す", async () => {
    const body = '{"title":"牛乳を買う"}';
    const r = await send("POST", "/echo", body, { "Content-Type": "application/json" });
    assert.equal(r.status, 200);
    assert.equal(r.headers["content-type"], "application/json");
    assert.equal(r.headers["access-control-allow-origin"], "*");
    assert.equal(r.text, body);
  });

  it("/echo 以外は 404 と本文", async () => {
    const r = await send("GET", "/missing");
    assert.deepEqual([r.status, r.text], [404, "not found"]);
  });

  it("OPTIONS は CORS の許可を返す", async () => {
    const r = await send("OPTIONS", "/echo");
    assert.equal(r.status, 204);
    assert.match(r.headers["access-control-allow-headers"], /Content-Type/);
  });

  it("解けない要求先は 400 で、サーバーは次の要求にも答える", async () => {
    const raw = await new Promise((resolve, reject) => {
      const socket = net.connect(port, "127.0.0.1", () => {
        socket.end("GET //[ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
      });
      let text = "";
      socket.on("data", (c) => (text += c));
      socket.on("end", () => resolve(text));
      socket.on("error", reject);
    });
    assert.match(raw, /^HTTP\/1\.1 400 /);
    const r = await send("GET", "/missing");
    assert.equal(r.status, 404);
  });
});

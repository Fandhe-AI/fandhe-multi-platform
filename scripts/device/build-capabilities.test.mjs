/**
 * 自己検査。checkImplPaths が「実在しない impl パス」と、
 * joinDeclarations / permText が対応表と crate 宣言の結合を検出して非ゼロ終了相当
 * （エラー配列が空でない）になることを確認する。fixture は一時ディレクトリに作り、
 * リポジトリには置かない。
 */
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import assert from "node:assert/strict";
import { checkImplPaths, extractImplPaths, badUrls, joinDeclarations, permText, tierOf, fillTiers, ciScope, depClosure } from "./build-capabilities.mjs";

test("extractImplPaths: 対象拡張子のパスのみ抽出し、関数名・拡張子の取りこぼしをしない", () => {
  const text =
    "`crates/fandhe-egui-proxy/src/ios.rs`（`eframe::wgpu::Backends::METAL` に固定）、" +
    "`docs/architecture/web-accessibility-constraints.md` 参照、Issue #1";
  assert.deepEqual(extractImplPaths(text), [
    "crates/fandhe-egui-proxy/src/ios.rs",
    "docs/architecture/web-accessibility-constraints.md",
  ]);
});

test("checkImplPaths: 実在しないパスを機能 id / OS / パスの形式で検出する", () => {
  const root = mkdtempSync(join(tmpdir(), "cap-impl-"));
  try {
    mkdirSync(join(root, "crates"), { recursive: true });
    writeFileSync(join(root, "crates", "exists.rs"), "");
    const features = [
      {
        id: "example",
        platforms: {
          ios: { impl: "`crates/exists.rs`" },
          android: { impl: "`crates/missing.rs`、Issue #1" },
        },
      },
    ];
    const errors = checkImplPaths(features, root);
    assert.deepEqual(errors, ["example / android / crates/missing.rs"]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

const cell = (status) => ({ status });
const feat = (id, status, extra = {}) => ({ id, platforms: { android: cell(status) }, ...extra });

test("joinDeclarations: 正常系（同名・別名・基盤）は違反なし", () => {
  const decls = new Map([["a", {}], ["file-picker", {}]]);
  const fs = [feat("a", "done"), feat("file-picker", "done"), feat("tsv", "done", { crate: "file-picker" }), feat("base", "done", { crate: null }), feat("plan", "possible")];
  assert.deepEqual(joinDeclarations(fs, decls), []);
});

test("joinDeclarations: crate に対応表が無い・存在しない crate・基盤の null 欠落・perm 再流入・自己参照を拒否する", () => {
  const decls = new Map([["a", {}], ["orphan", {}]]);
  const fs = [
    feat("a", "done", { platforms: { android: { status: "done", perm: "x" } } }),
    feat("b", "done", { crate: "nope" }),
    feat("c", "done"),
    feat("d", "done", { crate: 1 }),
    feat("a2", "possible", { crate: "a2" }),
  ];
  const errs = joinDeclarations(fs, decls).join("\n");
  assert.match(errs, /crate orphan に対応する/);
  assert.match(errs, /a\.json: platforms\.android\.perm/);
  assert.match(errs, /b\.json: crate nope が存在しない/);
  assert.match(errs, /c\.json: done のセルがあるのに/);
  assert.match(errs, /d\.json: crate は/);
  assert.match(errs, /a2\.json: crate が自身の id と同じ/);
});

test("permText: 非 done は —、OS ごとに宣言から並べ、空は なし", () => {
  const d = {
    ios: { "usage-descriptions": ["NSCameraUsageDescription"], entitlements: { "com.apple.developer.healthkit": true }, "icloud-containers": ["notes"], extensions: [{ "app-groups": ["widget"], "usage-descriptions": ["NSCameraUsageDescription"] }] },
    android: { permissions: [{ name: "android.permission.CAMERA" }, { name: "android.permission.READ", "max-sdk": 32 }, { name: "android.permission.SCAN", flags: ["neverForLocation"] }] },
  };
  assert.equal(permText("android", "possible", d), "—");
  assert.equal(permText("android", "done", d), "android.permission.CAMERA、android.permission.READ（maxSdkVersion 32）、android.permission.SCAN（neverForLocation）");
  assert.equal(permText("ios", "done", d), "NSCameraUsageDescription、com.apple.developer.healthkit、iCloud コンテナ: notes、App Group: widget");
  assert.equal(permText("web", "done", d), "なし");
  assert.equal(permText("macos", "done", undefined), "なし");
});

test("badUrls: https 以外の url（大文字 scheme・非文字列を含む）だけを返す", () => {
  assert.deepEqual(badUrls({ url: "https://example.com" }), []);
  assert.deepEqual(badUrls({ url: "" }), []);
  assert.deepEqual(badUrls({}), []);
  assert.deepEqual(badUrls(undefined), []); // platforms.<os> 欠落でも例外にしない
  assert.deepEqual(badUrls({ url: ["https://a.example", "javascript:alert(1)", "http://b.example"] }), [
    "javascript:alert(1)",
    "http://b.example",
  ]);
  assert.deepEqual(badUrls({ url: "JAVASCRIPT:alert(1)" }), ["JAVASCRIPT:alert(1)"]);
  assert.deepEqual(badUrls({ url: [1] }), [1]);
});

// --- 段階（docs/architecture/capability-support-tiers.md §4・§6） ---

test("tierOf: verified=true 以外は Tier 1 にならず、CI 検査なしは Tier 1・2 にならず、done 以外は段階なし", () => {
  for (const status of ["done", "possible", "no", "n-a", "unrated"]) {
    for (const verified of [true, false, undefined, "true", 1]) {
      for (const experimental of [undefined, "", "不具合が未修正"]) {
        for (const ci of [true, false]) {
          const t = tierOf({ status, verified, experimental }, ci);
          const at = JSON.stringify({ status, verified, experimental, ci });
          if (status !== "done") assert.equal(t, null, at);
          if (verified !== true) assert.notEqual(t, 1, at);
          if (!ci) assert.ok(t !== 1 && t !== 2, at);
          if (status === "done" && experimental) assert.equal(t, 3, at);
        }
      }
    }
  }
  assert.equal(tierOf({ status: "done", verified: true }, true), 1);
  assert.equal(tierOf({ status: "done" }, true), 2);
});

const CI = `jobs:
  clippy:
    steps:
      - run: cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
      # cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown --all-features -- -D warnings
  clippy-apple:
    runs-on: macos-latest
    steps:
      - run: cargo clippy --workspace --all-targets --all-features -- -D warnings
  other:
    steps:
      - run: cargo clippy --workspace --all-targets --target aarch64-apple-ios -- -D warnings
`;
const pkgs = [
  { name: "fandhe-web-dom", dependencies: [
    { name: "fandhe-cap-a", kind: null },
    { name: "fandhe-cap-opt", kind: null, optional: true },
    { name: "fandhe-cap-native", kind: null, target: 'cfg(not(target_arch = "wasm32"))' },
    { name: "fandhe-cap-dev", kind: "dev" },
  ] },
  { name: "fandhe-cap-a", dependencies: [{ name: "fandhe-cap-b", kind: null, target: 'cfg(target_arch = "wasm32")' }, { name: "fandhe-cap-c", kind: null, optional: true }] },
  ...["fandhe-cap-b", "fandhe-cap-c", "fandhe-cap-opt", "fandhe-cap-native", "fandhe-cap-dev", "fandhe-cap-x"].map((name) => ({ name, dependencies: [] })),
];

test("ciScope: 該当ジョブにコマンドが無い OS（別ジョブ・コメントのみ・ci.yml なし）は CI 検査なし", () => {
  const s = ciScope(CI, pkgs);
  assert.ok(s.windows.has("fandhe-cap-x"));
  assert.ok(s.macos.has("fandhe-cap-x"));
  assert.equal(s.ios, null); // 別ジョブにだけある
  assert.equal(s.web, null); // コメントにだけある
  assert.equal(s.android, null);
  for (const v of Object.values(ciScope("", pkgs))) assert.equal(v, null);
});

test("depClosure: Web は fandhe-web-dom の依存に入る crate だけ（推移の optional・非 wasm・dev は入れない）", () => {
  assert.deepEqual([...depClosure("fandhe-web-dom", pkgs)].sort(), ["fandhe-cap-a", "fandhe-cap-b", "fandhe-cap-opt", "fandhe-web-dom"]);
  assert.deepEqual([...depClosure("missing", pkgs)], []);
});

test("fillTiers: crate: null の機能は impl の crate がすべて CI の範囲にあるセルだけ Tier 1・2 にする", () => {
  const tier = (impl, crates, verified) => {
    const p = { status: "done", impl, verified };
    fillTiers([{ id: "base", crate: null, platforms: { ios: p } }], [], { ios: crates });
    assert.equal(p.ciMissing, p.tier === 3 ? true : undefined);
    return p.tier;
  };
  const scope = new Set(["fandhe-core", "fandhe-winit-ime"]);
  assert.equal(tier("`crates/fandhe-core/src/a.rs`（`f`）、`crates/fandhe-winit-ime`、Issue #1", scope), 2);
  assert.equal(tier("crates/fandhe-core/src/a.rs、docs/architecture/a.md", scope, true), 1);
  assert.equal(tier("crates/fandhe-core/src/a.rs + crates/fandhe-other/src/b.rs", scope, true), 3); // 範囲外の crate が混ざる
  assert.equal(tier("crates/fandhe-core/src/a.rs + platforms/android/A.java", scope, true), 3); // crate の外のコード
  for (const impl of [undefined, "旧#1", "docs/architecture/a.md"]) assert.equal(tier(impl, scope, true), 3); // 読み取れない
  assert.equal(tier("crates/fandhe-core/src/a.rs", null, true), 3); // ci.yml にコマンドが無い OS
});

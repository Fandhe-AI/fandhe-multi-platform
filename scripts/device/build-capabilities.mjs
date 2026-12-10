/**
 * 端末機能 対応表のジェネレータ。
 *
 * SSOT は docs/device/capabilities/ 配下のみで、本スクリプトが
 * capabilities.md（ピボット表）と capabilities.html（棚に置くビューア）を生成する。
 * 生成物は git に入れない（.gitignore）。各機能の PR が生成物まで書き換えると、並列の PR どうしが
 * 必ず競合するため。見るときは手元で生成する。CI（.github/workflows/ci.yml の capabilities ジョブ）は
 * --check で SSOT の検査と生成が通ることだけを確かめる。
 *
 * 1 機能 = 1 ファイル（docs/device/capabilities/<id>.json）で、共通定義は _meta.json に置く。
 * 1 機能を足すときに触るのがその 1 ファイルだけで済むようにするのが本構成の目的。
 * 並列の拡張ループが同じファイルへ書いて毎回コンフリクトするため、単一ファイルにはまとめない。
 *
 * 使い方: node scripts/device/build-capabilities.mjs [--check]
 *   --check を付けると書き込まず、スキーマ・url の scheme（https のみ）・実装パスを検査し、生成が例外なく通るかを
 *   確かめる（終了コードで通知）。
 *
 * 権限欄は対応表には書かない。正本は各機能 crate の `[package.metadata.fandhe]` で、
 * `cargo metadata` で読んだ宣言を JSON の id（別名・基盤は `crate` キー）と結合して生成時に出す。
 * 結合が欠けた・食い違った場合は拒否する（宣言を見ずに「権限なし」と出す嘘の成功を避ける）。
 *
 * 段階（Tier 1〜3）も対応表に書かず、セルの status・verified・experimental と ci.yml の
 * 検査範囲（CI_SCOPE）から生成時に出す。定義は docs/architecture/capability-support-tiers.md。
 */
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const dir = join(repoRoot, "docs", "device");
const srcDir = join(dir, "capabilities");

/**
 * SSOT の読み込み。`_meta.json`（共通定義）+ 1 機能 1 ファイルを束ねて 1 つの data に戻す。
 *
 * 1 機能 1 ファイルにしているのは、拡張ループを並列（implement-issue-tree の parallel）で
 * 回したときに複数の実装が同じファイルを書いてコンフリクトするのを構造的に避けるため。
 */
function load() {
  const meta = JSON.parse(readFileSync(join(srcDir, "_meta.json"), "utf8"));
  // `_` 始まりは共通定義。機能ファイルはファイル名ソートで読み、環境による揺れを出さない
  // （生成物が揺れると鮮度ゲートが誤検出する）。
  const names = readdirSync(srcDir).filter((n) => n.endsWith(".json") && !n.startsWith("_")).sort();
  const features = names.map((name) => ({ name, body: JSON.parse(readFileSync(join(srcDir, name), "utf8")) }));
  validate(features, meta);
  const { decls, packages } = loadWorkspace();
  fillPermFromDeclarations(features.map((f) => f.body), decls);
  const ciPath = join(repoRoot, ".github", "workflows", "ci.yml");
  const ci = existsSync(ciPath) ? readFileSync(ciPath, "utf8") : "";
  fillTiers(features.map((f) => f.body), packages, ciScope(ci, packages));
  // order / priority / bundle は計画用メタデータなので、本体へ混ぜずに落とす
  // （HTML へ埋め込む JSON にも出さない）。order の同値は上のファイル名ソートで決まる。
  const sorted = features.map((f) => f.body).sort((a, b) => a.order - b.order || (a.id < b.id ? -1 : 1));
  for (const f of sorted) for (const k of ["order", "priority", "bundle", "crate"]) delete f[k];
  return { ...meta, features: sorted };
}

/**
 * スキーマ検証。1 機能 1 ファイルではズレが入りやすいため、ここを品質ゲートにする。
 * id の重複はファイル名 == id の検査が含意する（同名ファイルは存在し得ない）。
 */
function validate(features, meta) {
  const errors = [];
  const allowed = new Set(Object.keys(meta.statusLabels));
  const bundles = new Set(Object.keys(meta.bundleLabels));
  for (const { name, body } of features) {
    const at = `docs/device/capabilities/${name}`;
    for (const key of ["id", "name", "group"]) {
      if (typeof body[key] !== "string" || !body[key]) errors.push(`${at}: ${key} が無い`);
    }
    if (!Number.isInteger(body.order)) errors.push(`${at}: order が整数でない`);
    // priority = 着手順（expand-capability が昇順に消化する）。任意だが、あるなら正の整数。
    // 無い機能は「後回し判断済み」を意味するため、型を緩めると候補外の機能が拾われる。
    if (body.priority !== undefined && (!Number.isInteger(body.priority) || body.priority < 1)) {
      errors.push(`${at}: priority が正の整数でない (${body.priority})`);
    }
    // bundle = 橋渡し経路の束。並列度の判定に使うため、綴り違いを弾く。
    if (body.bundle !== undefined && !bundles.has(body.bundle)) {
      errors.push(`${at}: bundle が不正 (${body.bundle})`);
    }
    if (body.id !== name.slice(0, -5)) errors.push(`${at}: id (${body.id}) がファイル名と一致しない`);
    // capture は任意フィールド。無い機能があっても通すが、書くなら実在する png を指させる
    // （リンク切れのサムネイルを棚用 HTML へ出さないため）。
    if (body.capture !== undefined) {
      if (body.capture !== `captures/${body.id}.png`) {
        errors.push(`${at}: capture は "captures/${body.id}.png" である必要がある (${body.capture})`);
      } else if (!existsSync(join(dir, body.capture))) {
        errors.push(`${at}: capture の指す ${body.capture} が存在しない`);
      }
    }
    for (const os of meta.platforms) {
      const p = body.platforms?.[os];
      if (!p) {
        errors.push(`${at}: platforms.${os} が無い`);
      } else if (!allowed.has(p.status)) {
        errors.push(`${at}: platforms.${os}.status が不正 (${p.status})`);
      } else if (p.approval !== undefined && (typeof p.approval !== "string" || !p.approval || p.status !== "possible")) {
        // approval = OS ベンダーへの申請・承認が要るセル。expand-capability はこれを候補から外すため、
        // 「できそう」以外に付いていると意味が通らない。
        errors.push(`${at}: platforms.${os}.approval は status=possible のセルにのみ文字列で書く`);
      } else if (p.deferred !== undefined && (typeof p.deferred !== "string" || !p.deferred || p.status !== "possible" || p.approval !== undefined)) {
        // deferred = 依存・提供状況などの都合で実装を止めているセル。approval とは同時に付けない。
        errors.push(`${at}: platforms.${os}.deferred は status=possible のセルにのみ文字列で書き、approval と併用しない`);
      } else if (p.parked !== undefined && (typeof p.parked !== "string" || !p.parked || p.status !== "possible" || p.approval !== undefined || p.deferred !== undefined)) {
        // parked = 機材・相手が手元に無く、確かめられないため別枠にしたセル。進捗の分母から外す。approval・deferred とは併用しない。
        errors.push(`${at}: platforms.${os}.parked は status=possible のセルにのみ文字列で書き、approval・deferred と併用しない`);
      }
      // verified・experimental は段階の判定に使う（docs/architecture/capability-support-tiers.md §3）。
      // true 以外の verified や done 以外への記入を通すと、確かめていないセルを確かめたように読める。
      if (p && p.verified !== undefined && (p.verified !== true || p.status !== "done")) {
        errors.push(`${at}: platforms.${os}.verified は status=done のセルにのみ true で書く`);
      }
      if (p && p.experimental !== undefined && (typeof p.experimental !== "string" || !p.experimental || p.status !== "done")) {
        errors.push(`${at}: platforms.${os}.experimental は status=done のセルにのみ理由の文字列で書く`);
      }
      for (const u of badUrls(p)) {
        errors.push(`${at}: platforms.${os}.url は https:// で始まる必要がある (${JSON.stringify(u)})`);
      }
    }
  }
  // excluded = 一覧に載せない機能の区分。無ければ空扱い、あれば各フィールドが文字列。
  const isStr = (v) => typeof v === "string" && v !== "";
  (meta.excluded ?? []).forEach((c, i) => {
    const at = `_meta.json: excluded[${i}]`;
    if (!isStr(c.reason) || !isStr(c.detail) || !Array.isArray(c.items)) errors.push(`${at}: reason / detail / items が不正`);
    (Array.isArray(c.items) ? c.items : []).forEach((it, j) => {
      for (const k of ["name", "api", "why"]) if (!isStr(it?.[k])) errors.push(`${at}.items[${j}]: ${k} が文字列でない`);
    });
  });
  if (errors.length) {
    for (const e of errors) console.error(`[schema] ${e}`);
    process.exit(1);
  }
}

/**
 * workspace の package 一覧と、機能 crate（`fandhe-cap-*`）の宣言（id → `[package.metadata.fandhe]`）を返す。
 * TOML は自前で解釈せず cargo に任せる（cargo-fandhe と同じ方針）。build script を走らせない
 * `--no-deps` と `--offline` で、シェルを介さず固定引数で呼ぶ。失敗時は宣言なしで生成すると
 * 権限欄・段階が嘘になるため、理由を出して終了する。
 */
function loadWorkspace() {
  try {
    const out = execFileSync(
      "cargo",
      ["metadata", "--no-deps", "--format-version", "1", "--offline", "--manifest-path", join(repoRoot, "Cargo.toml")],
      { encoding: "utf8", maxBuffer: 256 * 1024 * 1024, stdio: ["ignore", "pipe", "pipe"] },
    );
    const { packages } = JSON.parse(out);
    const decls = new Map();
    for (const p of packages) {
      const f = p.metadata?.fandhe;
      if (p.name.startsWith("fandhe-cap-") && f?.id) decls.set(f.id, f);
    }
    return { decls, packages };
  } catch (e) {
    console.error(`[crate-join] crate の宣言を cargo metadata で読めない: ${e.message}`);
    process.exit(1);
  }
}

/**
 * 対応表と crate の宣言の結合規則を検査する。違反の文字列配列を返す（空なら正常）。
 * `crate` キー = 結合先 crate の id。省略なら自身の id、`null` なら crate を持たない基盤の機能。
 */
function joinDeclarations(features, decls) {
  const errors = [];
  const ids = new Set(features.map((f) => f.id));
  for (const id of decls.keys()) if (!ids.has(id)) errors.push(`crate ${id} に対応する docs/device/capabilities/${id}.json が無い`);
  for (const f of features) {
    const at = `docs/device/capabilities/${f.id}.json`;
    for (const [os, p] of Object.entries(f.platforms ?? {})) {
      if (p && "perm" in p) errors.push(`${at}: platforms.${os}.perm は書かない（権限は crate の宣言から生成する）`);
    }
    const hasKey = "crate" in f;
    if (hasKey && f.crate !== null && typeof f.crate !== "string") {
      errors.push(`${at}: crate は crate の id（文字列）か null`);
    } else if (typeof f.crate === "string") {
      if (f.crate === f.id) errors.push(`${at}: crate が自身の id と同じ（省略する）`);
      else if (!decls.has(f.crate)) errors.push(`${at}: crate ${f.crate} が存在しない`);
    } else if (!hasKey && !decls.has(f.id) && Object.values(f.platforms ?? {}).some((p) => p?.status === "done")) {
      errors.push(`${at}: done のセルがあるのに結合先の crate が無い（別名なら crate に id、基盤なら null を書く）`);
    }
  }
  return errors;
}

/** 結合先 crate の宣言（無ければ undefined）。 */
function declOf(f, decls) {
  const id = "crate" in f ? f.crate : f.id;
  return id == null ? undefined : decls.get(id);
}

/**
 * 1 セルの権限欄の文字列。done 以外は「—」（未実装で宣言が無い。「なし」と誤読させない）。
 * usage-descriptions・entitlements・app-groups（拡張を含む）・icloud-containers・Android permissions を宣言から並べる。
 * Web の宣言には権限の欄が無く、Windows は宣言する機能がまだ無いため、どちらも「なし」。
 */
function permText(os, status, fandhe) {
  if (status !== "done") return "—";
  const o = fandhe?.[os];
  const out = [];
  if (os === "android") {
    for (const p of o?.permissions ?? []) out.push(
        p.name +
          (p["max-sdk"] ? `（maxSdkVersion ${p["max-sdk"]}）` : "") +
          (p.flags?.length ? `（${p.flags.join("、")}）` : ""),
      );
  } else if (os === "ios" || os === "macos") {
    for (const part of [o, ...(o?.extensions ?? [])]) {
      out.push(...(part?.["usage-descriptions"] ?? []), ...Object.keys(part?.entitlements ?? {}));
      out.push(...(part?.["app-groups"] ?? []).map((g) => `App Group: ${g}`));
      out.push(...(part?.["icloud-containers"] ?? []).map((c) => `iCloud コンテナ: ${c}`));
    }
  }
  return out.length ? [...new Set(out)].join("、") : "なし";
}

/** 結合を検査し（違反なら exit 1）、各セルの perm を宣言から埋める。 */
function fillPermFromDeclarations(features, decls) {
  const errors = joinDeclarations(features, decls);
  if (errors.length) {
    for (const e of errors) console.error(`[crate-join] ${e}`);
    process.exit(1);
  }
  for (const f of features) {
    const d = declOf(f, decls);
    for (const [os, p] of Object.entries(f.platforms)) p.perm = permText(os, p.status, d);
  }
}

// --- 段階（定義は docs/architecture/capability-support-tiers.md） ------
// 段階は JSON に書かず、生成のたびに対応表と ci.yml から出し直す。判定できないときは上げない。

/**
 * CI の検査範囲（文書の §5）。範囲を持つのはここだけ。`job` は ci.yml のジョブの id、
 * `needles` はそのジョブに全部そろっていなければならないコマンド（1 つでも欠けた OS は CI 検査なし）、
 * `root` があればその crate の依存に入る crate だけ、無ければ workspace 全体を範囲とする。
 */
const CI_SCOPE = {
  ios: { job: "clippy-apple", needles: ["cargo clippy --workspace --all-targets --target aarch64-apple-ios -- -D warnings"] },
  android: {
    job: "android-build",
    needles: [
      'cargo ndk -t arm64-v8a --platform "${ANDROID_MIN_API}" clippy --workspace --all-features -- -D warnings',
      "bash scripts/android/build-aab.sh",
    ],
  },
  macos: { job: "clippy-apple", needles: ["runs-on: macos-", "cargo clippy --workspace --all-targets --all-features -- -D warnings"] },
  windows: { job: "clippy", needles: ["cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings"] },
  web: {
    job: "clippy",
    needles: ["cargo clippy -p fandhe-web-dom --target wasm32-unknown-unknown --all-features -- -D warnings"],
    root: "fandhe-web-dom",
  },
};

/** wasm32 向けに確実に入る依存の target 表記。否定（not(...)）や他 OS との組み合わせは数えない。 */
const WASM_DEP_TARGETS = new Set(['cfg(target_arch = "wasm32")', 'cfg(target_family = "wasm")', "wasm32-unknown-unknown"]);

/** ci.yml から 1 ジョブの本文を抜き出す（コメント行は除く。コメントにだけ残ったコマンドを数えない）。 */
function jobBody(ciText, job) {
  const lines = String(ciText ?? "").split("\n");
  const start = lines.findIndex((l) => l.trimEnd() === `  ${job}:`);
  if (start < 0) return "";
  const body = [];
  for (const l of lines.slice(start + 1)) {
    if (/^ {0,2}\S/.test(l)) break;
    if (!l.trimStart().startsWith("#")) body.push(l);
  }
  return body.join("\n");
}

/**
 * `root` の通常の依存をたどった workspace の crate 名の集合。`--all-features` は root にだけ効くため、
 * optional の依存は root のものだけ数える。wasm32 で入るか読めない target 付きの依存はたどらない。
 */
function depClosure(root, packages) {
  const byName = new Map(packages.map((p) => [p.name, p]));
  const seen = new Set();
  const visit = (name, isRoot) => {
    const p = byName.get(name);
    if (!p || seen.has(name)) return;
    seen.add(name);
    for (const d of p.dependencies ?? []) {
      if (d.kind != null || (d.optional && !isRoot) || (d.target && !WASM_DEP_TARGETS.has(d.target))) continue;
      visit(d.name, false);
    }
  };
  visit(root, true);
  return seen;
}

/** OS → CI が `-D warnings` でコンパイルする crate 名の集合。ci.yml にコマンドが無い OS は null。 */
function ciScope(ciText, packages) {
  const out = {};
  for (const [os, s] of Object.entries(CI_SCOPE)) {
    const body = jobBody(ciText, s.job);
    if (!s.needles.every((n) => body.includes(n))) out[os] = null;
    else out[os] = s.root ? depClosure(s.root, packages) : new Set(packages.map((p) => p.name));
  }
  return out;
}

/** 1 セルの段階（1・2・3）。done でなければ null。判定の順は文書の §4。 */
function tierOf(p, ciChecked) {
  if (p?.status !== "done") return null;
  if (p.experimental) return 3;
  if (!ciChecked) return 3;
  return p.verified === true ? 1 : 2;
}

/**
 * セルの impl に書かれたコードがすべて CI の検査範囲の crate にあるか。`crate: null` の基盤の機能の判定に使う。
 * 空・パスなし・`crates/` の外のコードを含むときは false（判定できないので上げない）。`docs/` は実装ではないので数えない。
 */
function implInScope(impl, crates) {
  const dirs = String(impl ?? "").match(/\b(?:crates|platforms|scripts|benchmarks)\/[\w-]+/g) ?? [];
  return dirs.length > 0 && dirs.every((d) => d.startsWith("crates/") && Boolean(crates?.has(d.slice("crates/".length))));
}

/**
 * 各セルの tier と、Tier 3 の理由（ciMissing）を埋める。結合先 crate が無い機能（`crate: null` の基盤）は
 * impl のパスから実装の crate を読み取る。
 */
function fillTiers(features, packages, scope) {
  const pkgById = new Map();
  for (const p of packages) if (p.name.startsWith("fandhe-cap-") && p.metadata?.fandhe?.id) pkgById.set(p.metadata.fandhe.id, p.name);
  for (const f of features) {
    const id = "crate" in f ? f.crate : f.id;
    const pkg = id == null ? undefined : pkgById.get(id);
    for (const [os, p] of Object.entries(f.platforms)) {
      const ciChecked = f.crate === null ? implInScope(p.impl, scope[os]) : Boolean(pkg && scope[os]?.has(pkg));
      p.tier = tierOf(p, ciChecked);
      if (p.tier === 3 && !p.experimental) p.ciMissing = true;
    }
  }
}

// --- --check 専用の追加検査 ----------------------------------
// スキーマ検証（validate）は「型が正しいか」までで、impl の自由文が指す実体
// （ファイル）までは見ない。ここは通常生成時には走らせず、
// --check でのみ実行する。

// impl 自由文からリポジトリ相対パスのトークンを抜き出す正規表現。
// crates/ platforms/ scripts/ docs/ benchmarks/ で始まり対象拡張子で終わる並びのみを拾う。
// 文字クラスに `:`（関数名の `::`）や `（` `)` を含めないため、関数名や補足の丸括弧は
// 自然に対象外になる。
// 拡張子側に `\b` を付けるのは、例えば "voiceover.md" の "m" が単独の拡張子候補
// （Objective-C の .m）とも一致してしまい、貪欲マッチのバックトラックで "d" を
// 取りこぼす（`....md` → `....m` に化ける）誤マッチを防ぐため。
const IMPL_PATH_RE =
  /(?:crates|platforms|scripts|docs|benchmarks)\/[\w./-]+\.(?:rs|m|java|kt|swift|mjs|js|ts|html|md|toml|yml|yaml|sh|ps1)\b/g;

/** impl 自由文からパス候補を列挙する（1 つの impl に複数パスが並ぶ場合がある）。 */
function extractImplPaths(text) {
  return [...String(text ?? "").matchAll(IMPL_PATH_RE)].map((m) => m[0]);
}

/**
 * impl パスの実在検証。実装移動・削除に伴う対応表の更新漏れを検出する。
 * 戻り値は「機能 id / OS / パス」の文字列配列（空なら異常なし）。
 */
function checkImplPaths(features, root) {
  const errors = [];
  for (const f of features) {
    for (const os of Object.keys(f.platforms)) {
      for (const p of extractImplPaths(f.platforms[os].impl)) {
        if (!existsSync(join(root, p))) errors.push(`${f.id} / ${os} / ${p}`);
      }
    }
  }
  return errors;
}

const data = load();

const { platforms, platformLabels, statusLabels, statusDefinitions, verifiedDefinitions, features, notes } = data;
const excluded = data.excluded ?? [];
const excludedCount = excluded.reduce((n, c) => n + c.items.length, 0);

/** 状態 → バッジの CSS クラス。凡例（生成時）とセル描画（ブラウザ側）で同じ対応表を使う。 */
const APPROVAL_MARK = "🔒申請待ち";
const DEFERRED_MARK = "⏸保留";
const PARKED_MARK = "📦別枠";
/** 段階の定義（正本は docs/architecture/capability-support-tiers.md §2）。凡例に出す。 */
const TIER_DEFINITIONS = {
  1: "実機確認済みで、CI でも検査している",
  2: "実装済みだが、実機確認はまだ（CI では検査している）",
  3: "実験的。実験的の指定があるか、CI 検査がない",
};
/** 段階ごとの保証（正本は docs/architecture/capability-support-tiers.md §2、#1221）。凡例に出す。 */
const TIER_GUARANTEES = {
  1: "公式に保証する。不具合は直す",
  2: "不具合の報告は受け付ける。直す約束はしない",
  3: "保証しない（実験的）",
};
const STATUS_CLASS = { done: "s-done", possible: "s-possible", no: "s-no", "n-a": "s-na", unrated: "s-unrated" };
const GENERATED = "このファイルは生成物です。編集は `docs/device/capabilities/<id>.json`（共通定義は `_meta.json`）に対して行い、`node scripts/device/build-capabilities.mjs` で再生成してください。キャプチャは画像を埋め込まず相対参照するため、配布時は `captures/` ディレクトリを添えてください。";

/**
 * 生成 HTML の href と Markdown の自動リンクへそのまま出す url のうち、https:// で始まらないものを返す。
 * validate() から呼ばれ、javascript: 等の実行系 scheme を生成の入口で止める（許可リスト方式）。
 */
function badUrls(p) {
  return urls(p).filter((u) => typeof u !== "string" || !u.startsWith("https://"));
}

/** url は単一ソースなら文字列、複数ソース行が 1 機能へ統合された場合は配列になる。 */
function urls(p) {
  if (!p?.url) return [];
  return Array.isArray(p.url) ? p.url : [p.url];
}

/** 表示用の状態ラベル。detail（元セルの原文）があればそちらを優先して情報を落とさない。 */
function cellText(p) {
  const t = p.detail ?? statusLabels[p.status] ?? p.status;
  const mark = p.approval ? APPROVAL_MARK : p.deferred ? DEFERRED_MARK : p.parked ? PARKED_MARK : null;
  const withMark = mark ? `${t}（${mark}）` : t;
  return p.tier ? `${withMark}・Tier ${p.tier}` : withMark;
}

/** 申請待ちのセル（approval あり）の一覧。申請できる状態になったときの見直し対象。 */
const approvals = features.flatMap((f) =>
  platforms.filter((o) => f.platforms[o].approval).map((o) => ({ f, os: o, text: f.platforms[o].approval })));

/** 保留のセル（deferred あり）の一覧。依存・提供状況が変わったときの見直し対象。 */
const deferreds = features.flatMap((f) =>
  platforms.filter((o) => f.platforms[o].deferred).map((o) => ({ f, os: o, text: f.platforms[o].deferred })));

/** 別枠のセル（parked あり）の一覧。機材・相手が揃ったときの見直し対象。 */
const parkeds = features.flatMap((f) =>
  platforms.filter((o) => f.platforms[o].parked).map((o) => ({ f, os: o, text: f.platforms[o].parked })));

/** 「できている」の集計。分母は対象外・未評価・別枠を除いた、その OS で評価済みの機能数。別枠は件数だけ併記する。 */
function tally(os) {
  let done = 0;
  let rated = 0;
  let parked = 0;
  const tiers = { 1: 0, 2: 0, 3: 0 };
  for (const f of features) {
    const s = f.platforms[os].status;
    if (f.platforms[os].tier) tiers[f.platforms[os].tier] += 1;
    if (s === "n-a" || s === "unrated") continue;
    if (f.platforms[os].parked) {
      parked += 1;
      continue;
    }
    rated += 1;
    if (s === "done") done += 1;
  }
  return { done, rated, parked, tiers };
}

/**
 * 対象の全 OS で動く機能の数。done が 1 つ以上あり、残りがすべて「できない」か「対象外」の機能を数える。
 */
const allOsDone = features.filter((f) => {
  const ss = platforms.map((os) => f.platforms[os].status);
  return ss.includes("done") && ss.every((s) => s === "done" || s === "no" || s === "n-a");
}).length;

// --- Markdown ---------------------------------------------------------------

/** セル内の `|` は表を壊すためエスケープする。改行は 1 行に畳む。 */
function md(s) {
  return String(s ?? "").replace(/\|/g, "\\|").replace(/\r?\n/g, " ");
}

function buildMarkdown() {
  const L = [];
  L.push("# 端末機能 対応表（OS × 機能）", "");
  L.push(`> ${GENERATED}`, "");
  L.push(notes.intro, "");

  L.push("## 1. 読み方", "");
  L.push("### 1.1 状態の定義", "");
  L.push("| 状態 | 識別子 | 意味 |", "| --- | --- | --- |");
  for (const [k, v] of Object.entries(statusLabels)) {
    L.push(`| ${md(v)} | \`${k}\` | ${md(statusDefinitions[k] ?? "")} |`);
  }
  L.push("");
  L.push("### 1.2 実機確認の表記（「できている」のみ）", "");
  L.push("| 表記 | 意味 |", "| --- | --- |");
  for (const [k, v] of Object.entries(verifiedDefinitions)) {
    L.push(`| \`verified: ${k}\` | ${md(v)} |`);
  }
  L.push("");
  L.push("### 1.3 段階（「できている」のみ）", "");
  L.push("詳しくは `docs/architecture/capability-support-tiers.md`。対応表と CI の検査範囲から生成のたびに出す。", "");
  L.push("| 段階 | 意味 | 保証 |", "| --- | --- | --- |");
  for (const [k, v] of Object.entries(TIER_DEFINITIONS)) L.push(`| Tier ${k} | ${md(v)} | ${md(TIER_GUARANTEES[k])} |`);
  L.push("");
  L.push("### 1.4 備考の読み方", "");
  L.push(notes.reading, "");

  L.push("## 2. 進捗", "");
  L.push("| OS | できている / 評価済み | Tier 1 | Tier 2 | Tier 3 | 別枠 |", "| --- | --- | --- | --- | --- | --- |");
  for (const os of platforms) {
    const { done, rated, parked, tiers } = tally(os);
    L.push(`| ${md(platformLabels[os])} | ${done} / ${rated} | ${tiers[1]} | ${tiers[2]} | ${tiers[3]} | ${parked} 件 |`);
  }
  L.push("", `全 ${features.length} 機能。「評価済み」は対象外・未評価・別枠（機材・相手待ち）を除いた数。対象の全 OS（できない・対象外を除く）で動く機能は ${allOsDone}。`, "");

  L.push("## 3. 対応表", "");
  const groups = [...new Set(features.map((f) => f.group))];
  for (const g of groups) {
    L.push(`### ${md(g)}`, "");
    L.push(`| 機能 | ${platforms.map((o) => md(platformLabels[o])).join(" | ")} |`);
    L.push(`| --- | ${platforms.map(() => "---").join(" | ")} |`);
    for (const f of features.filter((x) => x.group === g)) {
      const cells = platforms.map((o) => md(cellText(f.platforms[o])));
      L.push(`| ${md(f.name)} | ${cells.join(" | ")} |`);
    }
    L.push("");
  }

  L.push("## 4. 機能ごとの詳細", "");
  for (const f of features) {
    L.push(`### ${md(f.name)}`, "");
    // 横断の根拠は 1000 字を超える行があるため箇条書きではなく表に入れる
    // （markdownlint の MD013 は表を対象外にしており、原文を折り返さずに載せられる）。
    L.push("| 項目 | 内容 |", "| --- | --- |");
    L.push(`| id | \`${f.id}\` |`);
    L.push(`| 区分 | ${md(f.group)} |`);
    if (f.capture) L.push(`| キャプチャ | [${md(f.capture)}](${f.capture})（Mac の正常系） |`);
    if (f.note) L.push(`| 横断の根拠 | ${md(f.note)} |`);
    L.push("");
    L.push("| OS | 状態 | API・フレームワーク | 権限（crate の宣言） | 公式ドキュメント | 備考 |");
    L.push("| --- | --- | --- | --- | --- | --- |");
    for (const os of platforms) {
      const p = f.platforms[os];
      const notesCol = [p.experimental ? `実験的: ${p.experimental}` : null, p.ciMissing ? "CI 検査なし" : null, p.approval ? `申請: ${p.approval}` : null, p.deferred ? `保留: ${p.deferred}` : null, p.parked ? `別枠: ${p.parked}` : null, p.implStatus ? `実態: ${p.implStatus}` : null, p.note,
        p.safari ? `Safari: ${p.safari}` : null, p.impl ? `根拠: ${p.impl}` : null]
        .filter(Boolean).join(" / ");
      L.push(
        `| ${md(platformLabels[os])} | ${md(cellText(p))} | ${md(p.api ?? "—")} | ${md(p.perm ?? "—")} | ` +
          `${urls(p).map((u) => `<${u}>`).join(" / ") || "—"} | ${md(notesCol || "—")} |`,
      );
    }
    L.push("");
  }

  L.push("## 5. 1 機能の実装に要るもの（Phase 10 の実例）", "");
  L.push(notes.implementationSteps, "");
  L.push("## 6. 本表の限界", "");
  L.push(notes.limitations, "");
  if (excluded.length) {
    L.push(`## 7. 載せない機能（${excludedCount} 件）`, "");
    L.push("各 OS の端末機能を洗い出したうえで、一覧に入れなかったもの。理由の区分ごとにまとめる。", "");
    for (const c of excluded) {
      L.push(`### ${md(c.reason)}（${c.items.length} 件）`, "", md(c.detail), "");
      L.push("| 機能 | 主な API | 理由 |", "| --- | --- | --- |");
      for (const it of c.items) L.push(`| ${md(it.name)} | ${md(it.api)} | ${md(it.why)} |`);
      L.push("");
    }
  }
  if (approvals.length) {
    L.push(`## 8. 申請待ち（${approvals.length} 件）`, "");
    L.push(`OS ベンダーへの申請・承認が要るため、実装を見送っているセル（表では「${APPROVAL_MARK}」）。expand-capability の候補から外れる。申請できる状態になったら、この一覧から見直す。`, "");
    L.push("| 機能 | OS | 要る申請 |", "| --- | --- | --- |");
    for (const a of approvals) L.push(`| ${md(a.f.name)} | ${md(platformLabels[a.os])} | ${md(a.text)} |`);
    L.push("");
  }
  if (deferreds.length) {
    L.push(`## 9. 保留（${deferreds.length} 件）`, "");
    L.push(`OS に機能はあるが、依存（GMS 等）・提供状況（beta・機種限定）などの都合で実装を止めているセル（表では「${DEFERRED_MARK}」）。\`no\`（OS に機能が無い・使えない）とは区別する。expand-capability の候補から外れる。条件が変わったら、この一覧から見直す。`, "");
    L.push("| 機能 | OS | 保留の理由 |", "| --- | --- | --- |");
    for (const a of deferreds) L.push(`| ${md(a.f.name)} | ${md(platformLabels[a.os])} | ${md(a.text)} |`);
    L.push("");
  }
  if (parkeds.length) {
    L.push(`## 10. 別枠（機材・相手待ち）（${parkeds.length} 件）`, "");
    L.push(`確かめる機材や相手が手元に無く、一旦無視するセル（表では「${PARKED_MARK}」）。進捗の分母から外し、expand-capability の候補からも外れる。機材・相手が揃ったら、この一覧から見直す。`, "");
    L.push("| 機能 | OS | 待っているもの |", "| --- | --- | --- |");
    for (const a of parkeds) L.push(`| ${md(a.f.name)} | ${md(platformLabels[a.os])} | ${md(a.text)} |`);
    L.push("");
  }
  return `${L.join("\n").replace(/\n{3,}/g, "\n\n").trimEnd()}\n`;
}

// --- HTML -------------------------------------------------------------------

function esc(s) {
  return String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function buildHtml() {
  // JSON をそのまま埋め込んで単一ファイルで完結させる（file:// から開けるように fetch を使わない）。
  // `<` を < へ逃がし、本文中の </script> で早期終了しないようにする。
  const embedded = JSON.stringify(data).replace(/</g, "\\u003c");
  const summary = platforms
    .map((os) => {
      const { done, rated, parked, tiers } = tally(os);
      return `<div class="stat"><b>${esc(platformLabels[os])}</b><span>${done} / ${rated}</span>` +
        `<small>Tier 1: ${tiers[1]}・Tier 2: ${tiers[2]}・Tier 3: ${tiers[3]}</small>${parked ? `<small>別枠 ${parked} 件</small>` : ""}</div>`;
    })
    .join("");
  return `<!doctype html>
<html lang="ja">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>端末機能 対応表（OS × 機能）</title>
<!-- ${esc(GENERATED)} -->
<style>
:root { color-scheme: light dark; --bd:#d0d7de; --mut:#57606a; --bg:#fff; --fg:#1f2328; --head:#f6f8fa; }
@media (prefers-color-scheme: dark) {
  :root { --bd:#30363d; --mut:#9198a1; --bg:#0d1117; --fg:#e6edf3; --head:#161b22; }
}
* { box-sizing: border-box; }
body { margin:0; padding:24px; background:var(--bg); color:var(--fg);
  font:14px/1.6 system-ui,-apple-system,"Hiragino Sans","Noto Sans JP",sans-serif; }
h1 { font-size:20px; margin:0 0 4px; }
p.lead { color:var(--mut); margin:0 0 20px; white-space:pre-line; }
.stats { display:flex; flex-wrap:wrap; gap:8px; margin-bottom:20px; }
.stat { border:1px solid var(--bd); border-radius:8px; padding:8px 14px; }
.stat b { display:block; font-size:12px; color:var(--mut); font-weight:600; }
.stat small { display:block; font-size:11px; color:var(--mut); }
.stat span { font-size:18px; font-variant-numeric:tabular-nums; }
.bar { display:flex; flex-wrap:wrap; gap:10px; align-items:center; margin-bottom:16px;
  padding:12px; border:1px solid var(--bd); border-radius:8px; }
.bar label { font-size:12px; color:var(--mut); }
input,select { font:inherit; padding:5px 8px; border:1px solid var(--bd); border-radius:6px;
  background:var(--bg); color:var(--fg); }
input[type=search] { min-width:220px; }
table { border-collapse:collapse; width:100%; }
th,td { border:1px solid var(--bd); padding:6px 9px; text-align:left; vertical-align:top; font-size:13px; }
th { background:var(--head); position:sticky; top:0; }
td.name { font-weight:600; }
a.cap { display:block; margin:6px 0 2px; }
a.cap img { display:block; width:160px; max-width:100%; border:1px solid var(--bd); border-radius:4px; }
td.grp { color:var(--mut); font-size:12px; white-space:nowrap; }
.s { display:inline-block; padding:1px 7px; border-radius:10px; font-size:12px; white-space:nowrap; }
.s-done { background:#1a7f37; color:#fff; }
.s-possible { background:#9a6700; color:#fff; }
.s-no { background:#cf222e; color:#fff; }
.s-na { background:#6e7781; color:#fff; }
.s-unrated { background:transparent; color:var(--mut); border:1px dashed var(--bd); }
.d { display:block; color:var(--mut); font-size:11px; margin-top:2px; }
details { margin-top:4px; }
summary { cursor:pointer; color:var(--mut); font-size:12px; }
dl { margin:6px 0 0; font-size:12px; }
dt { font-weight:600; margin-top:6px; }
dd { margin:0 0 0 12px; color:var(--mut); overflow-wrap:anywhere; }
.legend { margin:10px 0 4px; }
.legend > summary { font-size:13px; }
.legend p { color:var(--mut); font-size:12px; white-space:pre-line; margin:8px 0 0; }
#empty { color:var(--mut); padding:20px 0; }
</style>
</head>
<body>
<h1>端末機能 対応表（OS × 機能）</h1>
<p class="lead">${esc(notes.intro)}</p>
<div class="stats">${summary}<div class="stat"><b>機能数</b><span>${features.length}</span></div><div class="stat"><b>全 OS で動く</b><span>${allOsDone}</span></div></div>
<details class="legend"><summary>読み方（状態・実機確認・段階の定義）</summary>
<dl>
${Object.entries(statusLabels).map(([k, v]) =>
  `<dt><span class="s ${STATUS_CLASS[k]}">${esc(v)}</span></dt><dd>${esc(statusDefinitions[k] ?? "")}</dd>`).join("\n")}
${Object.entries(verifiedDefinitions).map(([k, v]) =>
  `<dt><code>verified: ${esc(k)}</code></dt><dd>${esc(v)}</dd>`).join("\n")}
${Object.entries(TIER_DEFINITIONS).map(([k, v]) => `<dt>Tier ${esc(k)}</dt><dd>${esc(v)}。保証: ${esc(TIER_GUARANTEES[k])}</dd>`).join("\n")}
</dl>
<p>${esc(notes.reading)}</p>
</details>
<details class="legend"><summary>1 機能の実装に要るもの（Phase 10 の実例）</summary>
<p>${esc(notes.implementationSteps)}</p>
</details>
<details class="legend"><summary>本表の限界</summary>
<p>${esc(notes.limitations)}</p>
</details>
${excluded.length ? `<details class="legend" id="excluded"><summary>載せない機能（${excludedCount} 件）</summary>
<p>各 OS の端末機能を洗い出したうえで、一覧に入れなかったもの。理由の区分ごとにまとめる。</p>
${excluded.map((c) => `<details><summary>${esc(c.reason)}（${c.items.length} 件）</summary>
<p>${esc(c.detail)}</p>
<table><thead><tr><th>機能</th><th>主な API</th><th>理由</th></tr></thead><tbody>
${c.items.map((it) => `<tr><td>${esc(it.name)}</td><td>${esc(it.api)}</td><td>${esc(it.why)}</td></tr>`).join("\n")}
</tbody></table>
</details>`).join("\n")}
</details>` : ""}
${approvals.length ? `<details class="legend" id="approval"><summary>申請待ち（${approvals.length} 件）</summary>
<p>OS ベンダーへの申請・承認が要るため、実装を見送っているセル（表では「${APPROVAL_MARK}」）。expand-capability の候補から外れる。申請できる状態になったら、この一覧から見直す。</p>
<table><thead><tr><th>機能</th><th>OS</th><th>要る申請</th></tr></thead><tbody>
${approvals.map((x) => `<tr><td>${esc(x.f.name)}</td><td>${esc(platformLabels[x.os])}</td><td>${esc(x.text)}</td></tr>`).join("\n")}
</tbody></table>
</details>` : ""}
${deferreds.length ? `<details class="legend" id="deferred"><summary>保留（${deferreds.length} 件）</summary>
<p>OS に機能はあるが、依存（GMS 等）・提供状況（beta・機種限定）などの都合で実装を止めているセル（表では「${DEFERRED_MARK}」）。no（OS に機能が無い・使えない）とは区別する。expand-capability の候補から外れる。条件が変わったら、この一覧から見直す。</p>
<table><thead><tr><th>機能</th><th>OS</th><th>保留の理由</th></tr></thead><tbody>
${deferreds.map((x) => `<tr><td>${esc(x.f.name)}</td><td>${esc(platformLabels[x.os])}</td><td>${esc(x.text)}</td></tr>`).join("\n")}
</tbody></table>
</details>` : ""}
${parkeds.length ? `<details class="legend" id="parked"><summary>別枠（機材・相手待ち）（${parkeds.length} 件）</summary>
<p>確かめる機材や相手が手元に無く、一旦無視するセル（表では「${PARKED_MARK}」）。進捗の分母から外し、expand-capability の候補からも外れる。機材・相手が揃ったら、この一覧から見直す。</p>
<table><thead><tr><th>機能</th><th>OS</th><th>待っているもの</th></tr></thead><tbody>
${parkeds.map((x) => `<tr><td>${esc(x.f.name)}</td><td>${esc(platformLabels[x.os])}</td><td>${esc(x.text)}</td></tr>`).join("\n")}
</tbody></table>
</details>` : ""}
<div class="bar">
  <label>検索 <input type="search" id="q" placeholder="機能名・API・備考"></label>
  <label>区分 <select id="g"><option value="">すべて</option></select></label>
  <label>状態 <select id="s"><option value="">すべて</option></select></label>
  <label>OS <select id="o"><option value="">すべて</option></select></label>
  <span id="count"></span>
</div>
<table id="cap"><thead><tr><th>機能</th><th>区分</th>${platforms
    .map((o) => `<th>${esc(platformLabels[o])}</th>`)
    .join("")}</tr></thead><tbody id="tb"></tbody></table>
<p id="empty" hidden>条件に一致する機能はありません。</p>
<script type="application/json" id="data">${embedded}</script>
<script>
const D = JSON.parse(document.getElementById('data').textContent);
const { platforms: OS, platformLabels: PL, statusLabels: SL, features: F } = D;
const CLS = ${JSON.stringify(STATUS_CLASS)};
const AM = ${JSON.stringify(APPROVAL_MARK)};
const DM = ${JSON.stringify(DEFERRED_MARK)};
const PM = ${JSON.stringify(PARKED_MARK)};
const el = (id) => document.getElementById(id);
const esc = (s) => String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;' }[c]));

for (const g of [...new Set(F.map((f) => f.group))]) el('g').add(new Option(g, g));
for (const [k, v] of Object.entries(SL)) el('s').add(new Option(v, k));
for (const o of OS) el('o').add(new Option(PL[o], o));

// 検索対象は機能名だけでなく API・権限・備考まで含める（該当機能を名前で思い出せなくても辿れるように）。
// sourceName は移行前の OS 別文書での旧称を残したもので、旧名で探す人が辿り着けるよう haystack に含める。
const hay = (f) => [f.name, f.id, f.group, f.note,
  ...OS.flatMap((o) => { const p = f.platforms[o]; return [p.api, p.perm, p.note, p.safari, p.impl, p.implStatus, p.detail, p.url, p.sourceName].flat(); })
].filter(Boolean).join(' ').toLowerCase();

function cell(p) {
  const label = SL[p.status] ?? p.status;
  // detail は「できている（実機）」のように状態語を含むため、バッジと重複する先頭を削る
  const trimmed = p.detail && p.detail.startsWith(label) ? p.detail.slice(label.length) : p.detail;
  const detail = trimmed ? '<span class="d">' + esc(trimmed) + '</span>' : '';
  // url は単一なら文字列、複数ソースが統合された機能では配列
  const links = (p.url ? (Array.isArray(p.url) ? p.url : [p.url]) : [])
    .map((u) => '<a href="' + esc(u) + '" rel="noreferrer">' + esc(u) + '</a>').join('<br>');
  const ap = p.approval ? '<span class="d" title="' + esc(p.approval) + '">' + AM + '</span>' : p.deferred ? '<span class="d" title="' + esc(p.deferred) + '">' + DM + '</span>' : p.parked ? '<span class="d" title="' + esc(p.parked) + '">' + PM + '</span>' : '';
  const tier = p.tier ? '<span class="d">Tier ' + p.tier + (p.ciMissing ? '（CI 検査なし）' : '') + '</span>' : '';
  const rows = [['実験的', esc(p.experimental)], ['申請', esc(p.approval)], ['保留', esc(p.deferred)], ['別枠', esc(p.parked)], ['実態', esc(p.implStatus)], ['API', esc(p.api)], ['権限', esc(p.perm)],
    ['ドキュメント', links], ['備考', esc(p.note)], ['Safari', esc(p.safari)], ['根拠', esc(p.impl)]]
    .filter(([, v]) => v);
  const more = rows.length
    ? '<details><summary>詳細</summary><dl>' + rows.map(([k, v]) =>
        '<dt>' + k + '</dt><dd>' + v + '</dd>').join('') + '</dl></details>'
    : '';
  return '<span class="s ' + CLS[p.status] + '">' + esc(label) + '</span>' + ap + tier + detail + more;
}

function render() {
  const q = el('q').value.trim().toLowerCase();
  const g = el('g').value, s = el('s').value, o = el('o').value;
  const shown = F.filter((f) => {
    if (g && f.group !== g) return false;
    if (q && !hay(f).includes(q)) return false;
    // OS と状態は組で効かせる: OS 指定時はその OS の状態、未指定ならどれかの OS が一致すれば残す
    if (s) { if (o ? f.platforms[o].status !== s : !OS.some((x) => f.platforms[x].status === s)) return false; }
    return true;
  });
  const cols = o ? [o] : OS;
  document.querySelectorAll('#cap thead th').forEach((th, i) => {
    if (i >= 2) th.hidden = !cols.includes(OS[i - 2]);
  });
  el('tb').innerHTML = shown.map((f) =>
    '<tr><td class="name">' + esc(f.name) +
      // キャプチャは画像本体を同梱せず相対参照する（base64 埋め込みだと 100 機能で HTML が
      // 10MB を超えるため）。単一ファイルでは動かず captures/ とセットで配布する。
      (f.capture ? '<a class="cap" href="' + esc(f.capture) + '" target="_blank" rel="noopener">' +
        '<img src="' + esc(f.capture) + '" alt="' + esc(f.name) + ' の画面" loading="lazy"></a>' : '') +
      (f.note ? '<details><summary>横断の根拠</summary><dl><dd>' + esc(f.note) + '</dd></dl></details>' : '') +
      '</td><td class="grp">' + esc(f.group) + '</td>' +
    OS.map((x) => '<td' + (cols.includes(x) ? '' : ' hidden') + '>' + cell(f.platforms[x]) + '</td>').join('') + '</tr>'
  ).join('');
  el('count').textContent = shown.length + ' / ' + F.length + ' 件';
  el('empty').hidden = shown.length > 0;
}
for (const id of ['q', 'g', 's', 'o']) el(id).addEventListener('input', render);
render();
</script>
</body>
</html>
`;
}

// --- entry ------------------------------------------------------------------
// `node --test` からのテストは checkImplPaths 等を直接呼ぶだけで、
// このスクリプトを実行ファイルとしては起動しない。import 時に生成物を書き換えないよう、
// CLI として直接実行されたときだけ以下を走らせる。判定は realpath で正規化して比較する
// （symlink・相対パス経由の起動で文字列が食い違い、CI の検査が何もせず成功する
// fail-open を避けるため）。
const invokedAsCli = (() => {
  try {
    return realpathSync(process.argv[1] ?? "") === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
})();
if (invokedAsCli) {
  const outputs = [
    ["capabilities.md", buildMarkdown()],
    ["capabilities.html", buildHtml()],
  ];
  // 生成（outputs の組み立て）は --check でも走らせ、生成時の例外を CI で拾う。書き込みは通常時だけ
  const check = process.argv.includes("--check");
  if (!check) {
    for (const [name, body] of outputs) {
      writeFileSync(join(dir, name), body);
      console.log(`generated: docs/device/${name}`);
    }
  }
  if (check) {
    const pathErrors = checkImplPaths(features, repoRoot);
    for (const e of pathErrors) console.error(`[impl-path] 実装パスが存在しません: ${e}`);
    if (pathErrors.length > 0) process.exit(1);
    console.log(`docs/device/capabilities/ の検査を通過（${features.length} 機能）。`);
  }
}

// テスト（scripts/device/build-capabilities.test.mjs）専用のエクスポート。
export { checkImplPaths, extractImplPaths, badUrls, joinDeclarations, permText, tierOf, fillTiers, ciScope, depClosure, jobBody };

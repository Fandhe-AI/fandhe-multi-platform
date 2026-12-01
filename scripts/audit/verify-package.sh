#!/usr/bin/env bash
# 公開する crate が `cargo package` の同梱物だけでビルドできるかと、公開しない crate が `publish = false` のままかを確かめる。
#
# 対応: REQ-21 / TASK-21.6（Issue #1216）。公開の判定規則は docs/architecture/consumer-app-structure.md §3
# （入口 `fandhe`・CLI `cargo-fandhe`・`fandhe-web-dom` から通常依存でたどれる crate を公開する）。
# 呼び出し元: CI（ci.yml の test ジョブ）と開発者のローカル。crates.io へは何も送らない（`cargo publish` は使わない）。
#
# 処理:
#   1. `cargo metadata` で `publish = false` でない workspace の crate を集める
#   2. 機能 crate・OS 共通層に docs.rs の対象ターゲットがあり、書いた crate の間で一覧が同じかを確かめる（#1226）
#   3. 1 のうち公開の起点から通常依存（dev を除く）でたどれない crate があれば失敗する（公開しない crate の取り違え）
#   4. 各 crate の git 管理下のファイルが `cargo package --list` にすべて載るかを照合する。CI のホスト（Linux）では
#      コンパイルされない iOS の ObjC・Swift、`cargo fandhe gen` が拾う Java・res の同梱漏れ（include・exclude の誤り）はここで落ちる
#   5. 集めた crate を 1 回の `cargo package` で固め、展開した中身だけで各 crate をビルドする（cargo の verify。
#      crate 同士の依存は cargo が手元の一時レジストリで解決する）。crate の外を読む build.rs・include_str! はここで落ちる
#
# 使い方: verify-package.sh [cargo package へ渡す引数...]（例: 未コミットの変更を含めるときは --allow-dirty）
set -euo pipefail

cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."

command -v jq >/dev/null 2>&1 || { echo "エラー: jq が見つかりません" >&2; exit 1; }

# 公開の起点（consumer-app-structure.md §3 の表で「する」の crate のうち、ほかから依存されないもの）。
roots='["fandhe","cargo-fandhe","fandhe-web-dom"]'

metadata="$(cargo metadata --format-version 1 --locked)"

# 版は全 crate で揃える（consumer-app-structure.md §3）。公開しない crate も含めて 1 種類であること。
versions="$(jq -r '.workspace_members as $ws | [.packages[] | select(.id as $i | $ws | index($i))
  | "\(.version) \(.name)"] | group_by(split(" ")[0]) | .[] | .[0] + (if length > 1 then " ほか" else "" end)' <<<"${metadata}")"
if [[ "$(wc -l <<<"${versions}")" -ne 1 ]]; then
  printf 'エラー: workspace の crate の版が揃っていない（版ごとに 1 件の例）:\n%s\n' "${versions}" >&2
  exit 1
fi

# publish が false（metadata では []）でない crate と、起点からたどれない crate を 1 回の metadata で求める。
report="$(jq -r --argjson roots "${roots}" <<<"${metadata}" '
  .workspace_members as $ws
  | (.packages | map({key: .id, value: .}) | from_entries) as $pkg
  | (.resolve.nodes | map({key: .id, value: [.deps[] | select(any(.dep_kinds[]; .kind != "dev")) | .pkg]})
      | from_entries) as $g
  | def reach($s): ($s + [$s[] | $g[.][]?] | unique) as $n
      | if ($n | length) == ($s | length) then $s else reach($n) end;
  reach([$ws[] | select($pkg[.].name as $n | $roots | index($n))]) as $public
  | $ws[] as $id | $pkg[$id] | select(.publish != [])
  | (if ($public | index($id)) then "ok" else "private" end) + " " + .name + " " + (.manifest_path | rtrimstr("/Cargo.toml"))')"

# docs.rs の対象ターゲット（[package.metadata.docs.rs] の targets、#1226）。OS 別のコードを持つ機能 crate・OS 共通層には必須で、
# 書いた crate の間では同じ一覧にする（consumer-app-structure.md §3.4）。
docsrs="$(jq -r '.workspace_members as $ws
  | [.packages[] | select(.id as $i | $ws | index($i)) | select(.publish != []) | {name, t: .metadata.docs.rs.targets}] as $p
  | ([$p[] | select(.t == null and (.name | test("^fandhe-(cap|platform)-"))) | "未設定: \(.name)"]
     + ([$p[] | select(.t != null) | .t] | unique
        | if length > 1 then ["一覧が揃っていない: " + (map(join(",")) | join(" / "))] else [] end))[]' <<<"${metadata}")"
if [[ -n "${docsrs}" ]]; then
  printf 'エラー: [package.metadata.docs.rs] の targets:\n%s\n' "${docsrs}" >&2
  exit 1
fi

publishable=()
bad=()
missing=()
while read -r kind name dir; do
  [[ -n "${name:-}" ]] || continue
  if [[ "${kind}" != ok ]]; then bad+=("${name}"); continue; fi
  publishable+=("${name}")
  # git 管理下にあって同梱されないファイル。どちらも crate 直下からの相対パスで出る。
  # 取得の失敗で照合が空振りしないよう、プロセス置換ではなく変数へ受けて set -e を効かせる。
  tracked="$(git -C "${dir}" ls-files)"
  listed="$(cargo package --list --locked -p "${name}" "$@" </dev/null)"
  lost="$(comm -23 <(LC_ALL=C sort <<<"${tracked}") <(LC_ALL=C sort <<<"${listed}"))"
  if [[ -n "${lost}" ]]; then missing+=("${name}: ${lost//$'\n'/ }"); fi
done <<<"${report}"

if [[ ${#bad[@]} -gt 0 ]]; then
  echo "エラー: 公開の起点からたどれない crate が publish = false になっていない: ${bad[*]}" >&2
  exit 1
fi
if [[ ${#missing[@]} -gt 0 ]]; then
  printf 'エラー: git 管理下なのに同梱されないファイルがある（Cargo.toml の include・exclude を確かめる）:\n' >&2
  printf '  %s\n' "${missing[@]}" >&2
  exit 1
fi
if [[ ${#publishable[@]} -eq 0 ]]; then
  echo "エラー: publish が有効な crate が 0 件（cargo metadata の読み取りを確かめる）" >&2
  exit 1
fi

echo "[verify-package] 対象 ${#publishable[@]} 件: ${publishable[*]}"
args=()
for name in "${publishable[@]}"; do args+=(-p "${name}"); done
cargo package --locked "${args[@]}" "$@"

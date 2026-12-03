#!/usr/bin/env bash
# 対応する Rust の最低版（ルートの Cargo.toml の [workspace.package] rust-version）で workspace をビルドできるかを確かめる（#1225）。
# 呼び出し元は CI（ci.yml の clippy ジョブ）と開発者のローカル。見るのはホストの OS のコードだけで、ほかの OS のコードが
# 最低版に無い標準ライブラリの API を使うことは、各 OS 向けの clippy（incompatible_msrv）が止める。
#
# 使い方: check-msrv.sh（最低版の toolchain が無ければ rustup で入れる）
set -euo pipefail

cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."

# 全 crate が同じ rust-version を持つこと（書き忘れた crate は null になる）。
msrv="$(cargo metadata --no-deps --format-version 1 --locked | jq -r '[.packages[].rust_version] | unique
  | if length == 1 and .[0] != null then .[0] else error("rust-version が無い、または揃っていない crate がある: \(.)") end')"

rustup toolchain install "${msrv}" --profile minimal --no-self-update
# 依存の展開は新しい cargo で済ませる。古い cargo の展開には既知の欠陥（CVE-2026-33056、1.94.1 で修正）がある。
cargo fetch --locked
cargo "+${msrv}" check --workspace --all-features --locked --offline

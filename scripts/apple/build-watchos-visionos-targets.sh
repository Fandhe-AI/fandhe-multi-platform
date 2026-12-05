#!/usr/bin/env bash
# watchOS/visionOS 向けビルド成果物の生成確認（TASK-3.1 / REQ-3）。
#
# PoC-2（docs/spec/03-poc/watchos-visionos/README.md）で、4 ターゲット
# （aarch64-apple-watchos{,-sim} / aarch64-apple-visionos{,-sim}）が `rustup target add` のみ
# （`-Zbuild-std` 不要）でコンパイルできると確認済み。本スクリプトはこれを本実装
# （fandhe-core・fandhe-swiftui-bridge）で再現する手順で、scripts/ios/build-cross-targets.sh の
# 流儀（冪等・set -euo pipefail・成果物存在確認）に倣う。
#
# - ツールチェーン: 4 ターゲットは Rust 1.96.0 で rustup 配布されている。`cargo +<toolchain>` は
#   rust-toolchain.toml より優先されるため、本スクリプト内でだけ 1.96.0 を使い、
#   ワークスペースのツールチェーン指定は変えない。
# - 対象: fandhe-core（`#![forbid(unsafe_code)]` の共通コア）と fandhe-swiftui-bridge（FFI 層）。
#   fandhe-render-egui は wgpu 依存で watchOS/visionOS 未対応のため含めない。
#   Swift 側ラッパ（`platforms/apple/` 配下）は Rust クレート境界の外で対象外。
#
# 使い方: scripts/apple/build-watchos-visionos-targets.sh
#   FANDHE_APPLE_TARGETS: 対象ターゲットを空白区切りで上書き（既定: 上記 4 ターゲット全部）。
#   FANDHE_APPLE_TOOLCHAIN: 使用ツールチェーンを上書き（既定: 1.96.0）。
#   FANDHE_APPLE_PACKAGES: 対象パッケージを空白区切りで上書き（既定: fandhe-core fandhe-swiftui-bridge）。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"

# watchOS/visionOS 向けにビルドできるのは、プラットフォーム依存コードを持たない共通コア
# （fandhe-core）と、それだけに依存する FFI ブリッジ層（fandhe-swiftui-bridge）のみ。
packages="${FANDHE_APPLE_PACKAGES:-fandhe-core fandhe-swiftui-bridge}"
targets="${FANDHE_APPLE_TARGETS:-aarch64-apple-watchos aarch64-apple-watchos-sim aarch64-apple-visionos aarch64-apple-visionos-sim}"
toolchain="${FANDHE_APPLE_TOOLCHAIN:-1.96.0}"

echo "[build-watchos-visionos-targets] rustup toolchain install ${toolchain}（導入済みなら no-op）"
rustup toolchain install "${toolchain}" >/dev/null

for target in ${targets}; do
  echo "[build-watchos-visionos-targets] rustup target add --toolchain ${toolchain} ${target}"
  rustup target add --toolchain "${toolchain}" "${target}" >/dev/null

  for package in ${packages}; do
    echo "[build-watchos-visionos-targets] cargo +${toolchain} build -p ${package} --target ${target}"
    cargo "+${toolchain}" build --manifest-path "${repo_root}/Cargo.toml" -p "${package}" --target "${target}"

# fandhe-swiftui-bridge は crate-type = ["staticlib", "lib"] のため、Swift 側がリンクする
# `.a`（staticlib）側で成果物を確認する（他パッケージは `.rlib`）。
    if [[ "${package}" == "fandhe-swiftui-bridge" ]]; then
      artifact="${repo_root}/target/${target}/debug/lib${package//-/_}.a"
    else
      artifact="${repo_root}/target/${target}/debug/lib${package//-/_}.rlib"
    fi
    if [[ ! -f "${artifact}" ]]; then
      echo "[build-watchos-visionos-targets] エラー: 期待したビルド成果物が見つからない: ${artifact}" >&2
      exit 1
    fi
    echo "[build-watchos-visionos-targets] 成果物確認 OK: ${artifact}"
  done
done

echo "[build-watchos-visionos-targets] 完了: packages=${packages} targets=${targets}"

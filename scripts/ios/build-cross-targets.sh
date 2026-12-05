#!/usr/bin/env bash
# iOS 向けビルド成果物の生成確認（TASK-1.3-S3 / REQ-1）。
#
# 共通コア（fandhe-core、`#![forbid(unsafe_code)]`・プラットフォーム非依存）と FFI ブリッジ層
# （fandhe-swiftui-bridge）が、iOS 3 ターゲット（実機 arm64 / シミュレータ arm64 / シミュレータ x86_64）向けの
# ライブラリ成果物を生成できることを、Linux から cross-compile して確認するプロキシ検証。
# Metal バックエンド（fandhe-render-egui）はビルド対象外で、実機・Xcode 環境での最終確認は
# TASK-1.4（#229、人間担当）。
#
# scripts/android/setup-android-env.sh・scripts/web/build-wasm-proxy.sh と同様に冪等・set -euo pipefail。
# 対象パッケージの環境変数化は scripts/apple/build-watchos-visionos-targets.sh に倣う。
#
# 使い方: scripts/ios/build-cross-targets.sh
#   環境変数 FANDHE_IOS_TARGETS で対象ターゲットを空白区切りで上書きできる
#   （既定: aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios）。
#   環境変数 FANDHE_IOS_PACKAGES で対象パッケージを空白区切りで上書きできる
#   （既定: fandhe-core fandhe-swiftui-bridge）。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"

# iOS ターゲット向けにビルドできるのは、プラットフォーム依存コードを持たない共通コア（fandhe-core）と、
# それだけに依存する FFI ブリッジ層（fandhe-swiftui-bridge）のみ。fandhe-render-egui は wgpu 依存の
# egui バックエンドで、実描画は verify-simulator-render.sh 等で確認するため対象外。
packages="${FANDHE_IOS_PACKAGES:-fandhe-core fandhe-swiftui-bridge}"
targets="${FANDHE_IOS_TARGETS:-aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios}"

for target in ${targets}; do
  echo "[build-cross-targets] rustup target add ${target}"
  rustup target add "${target}" >/dev/null

  for package in ${packages}; do
    echo "[build-cross-targets] cargo build -p ${package} --target ${target}"
    cargo build --manifest-path "${repo_root}/Cargo.toml" -p "${package}" --target "${target}"

    # fandhe-swiftui-bridge は crate-type = ["staticlib", "lib"] のため、Swift 側がリンクする
    # `.a`（staticlib）側で成果物を確認する（他パッケージは `.rlib`）。
    if [[ "${package}" == "fandhe-swiftui-bridge" ]]; then
      artifact="${repo_root}/target/${target}/debug/lib${package//-/_}.a"
    else
      artifact="${repo_root}/target/${target}/debug/lib${package//-/_}.rlib"
    fi
    if [[ ! -f "${artifact}" ]]; then
      echo "[build-cross-targets] エラー: 期待したビルド成果物が見つからない: ${artifact}" >&2
      exit 1
    fi
    echo "[build-cross-targets] 成果物確認 OK: ${artifact}"
  done
done

echo "[build-cross-targets] 完了: packages=${packages} targets=${targets}"

#!/usr/bin/env bash
# Xcode のビルドフェーズから呼ばれる薄いラッパ（TASK-3.4-S3 / REQ-3）。
# `fandhe-swiftui-bridge` staticlib（XCFramework）を毎回のビルド前に最新化し、
# `FandheSwiftUIBridge/Package.swift` が binaryTarget として取り込む成果物の鮮度を保つ。
#
# - 呼び出し元: XcodeGen が project.yml から生成した `.xcodeproj` の、`aggregateTargets:` 配下の
#   専用ターゲット（FandheWatchBridgeBuild / FandheVisionBridgeBuild）の buildScripts フェーズ。
#   アプリターゲット（FandheWatchApp / FandheVisionApp）はそれへのターゲット依存を持つため、SwiftPM の
#   パッケージグラフ（FandheBridgeBinary を含む）を解決する前に本スクリプトが完了する
#   （project.yml の aggregateTargets: 直前のコメント参照）。
# - 呼び出し先: `scripts/apple/build-bridge-xcframework.sh` をそのまま呼ぶ。クロスビルド対象・ツールチェーン
#   選定・XCFramework の組み立てはそちらで一元管理し、本スクリプトは実行環境差分の吸収だけを担う。
# - 環境差分: Xcode のビルドフェーズの PATH は最小構成で `~/.cargo/bin` を含まないことが多いため、明示的に
#   前置し、`$HOME/.cargo/env` があれば source して RUSTUP_HOME 等も反映する。
# - 役割分担: 初回生成は `scripts/apple/generate-xcodeproj.sh` の案内に従い人間が事前に行い、
#   本スクリプトは 2 回目以降のビルドでの鮮度維持を担う（詳細は generate-xcodeproj.sh 冒頭コメント）。
#
# 実行環境: macOS 上の Xcode ビルドフェーズ。cargo 部分は Linux でも動くため、動作確認は
# `bash scripts/apple/xcode-prebuild-bridge.sh` として Linux 上でも行える。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Xcode のビルドフェーズは最小 PATH で起動するため、rustup 導入時の既定インストール先を
# 明示的に前置する。既に PATH に含まれる環境（通常のシェル実行・CI）では実害がない。
if [[ -f "${HOME}/.cargo/env" ]]; then
  # shellcheck source=/dev/null
  source "${HOME}/.cargo/env"
fi
export PATH="${HOME}/.cargo/bin:${PATH}"

echo "[xcode-prebuild-bridge] build-bridge-xcframework.sh を呼び出して staticlib / XCFramework を最新化する"
exec "${script_dir}/build-bridge-xcframework.sh"

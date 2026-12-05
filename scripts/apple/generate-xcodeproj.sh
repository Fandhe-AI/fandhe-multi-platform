#!/usr/bin/env bash
# `platforms/apple/project.yml`（SSOT）から `platforms/apple/Fandhe.xcodeproj` を生成する
# XcodeGen のラッパー（REQ-3 / TASK-3.4-S1）。`.xcodeproj` 本体はコミットしない。
# scripts/apple/build-watchos-visionos-targets.sh の流儀（冪等・set -euo pipefail・成果物存在確認）に倣う。
#
# - 実行環境: Xcode ツールチェーンが要るため macOS 限定。Linux（CI 含む）では手順を案内して失敗する。
#   xcodegen は自動インストールせず存在確認だけ行う（ci.md「グローバル状態を汚す処理・野良インストールを書かない」）。
# - 前提: `brew install xcodegen` 等で導入済みであること。
#
# 【重要】初回実行前に XCFramework を先行生成すること（TASK-3.4-S3）:
#   `FandheSwiftUIBridge/Package.swift` の binaryTarget は SwiftPM の依存解決時点で
#   `Artifacts/FandheBridge.xcframework` の存在を判定する。project.yml の `aggregateTargets:` 配下の
#   buildScripts（`xcode-prebuild-bridge.sh` 経由の cargo 再ビルド）は Xcode がビルドを開始した後にしか
#   走らないため、依存解決が先に走る初回だけ間に合わない。
#     1. 初回: `bash scripts/apple/build-bridge-xcframework.sh` を先に実行してから本スクリプト / Xcode を開く。
#     2. 2 回目以降: aggregate ターゲットの buildScripts が鮮度を保つ（アプリターゲットがパッケージグラフを
#        解決する前にターゲット依存として完了する）ので、先行生成は不要。
#   XCFramework 未生成（`Artifacts/FandheBridge.xcframework` 不在）なら、生成は止めず警告だけ出す
#   （XCFramework 不在でも依存解決自体は壊れない設計）。
#
# 生成後の確認（macOS・人間担当）:
#   xcodegen --version
#   xcodebuild -list -project platforms/apple/Fandhe.xcodeproj  # FandheWatchApp / FandheVisionApp が列挙される
#   xcodebuild build -project platforms/apple/Fandhe.xcodeproj -scheme FandheWatchApp \
#     -destination 'generic/platform=watchOS Simulator'  # ビルドが成功する（visionOS も同様）
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"
apple_dir="${repo_root}/platforms/apple"
spec_file="${apple_dir}/project.yml"
xcodeproj_path="${apple_dir}/Fandhe.xcodeproj"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "[generate-xcodeproj] エラー: 本スクリプトは macOS 上でのみ実行できます（Xcode ツールチェーン必須）。" >&2
  echo "[generate-xcodeproj] 手順: macOS 上で以下を実行してください。" >&2
  echo "[generate-xcodeproj]   1. brew install xcodegen" >&2
  echo "[generate-xcodeproj]   2. scripts/apple/generate-xcodeproj.sh" >&2
  echo "[generate-xcodeproj]   3. xcodebuild -list -project platforms/apple/Fandhe.xcodeproj" >&2
  exit 1
fi

if ! command -v xcodegen >/dev/null 2>&1; then
  echo "[generate-xcodeproj] エラー: xcodegen が見つかりません。" >&2
  echo "[generate-xcodeproj] 導入手順（自動インストールは行いません — ci.md 準拠）: brew install xcodegen" >&2
  exit 1
fi

echo "[generate-xcodeproj] xcodegen --version"
xcodegen --version

xcframework_info_plist="${apple_dir}/FandheSwiftUIBridge/Artifacts/FandheBridge.xcframework/Info.plist"
if [[ ! -f "${xcframework_info_plist}" ]]; then
  echo "[generate-xcodeproj] 警告: Artifacts/FandheBridge.xcframework が未生成です。" >&2
  echo "[generate-xcodeproj] 初回は 'bash scripts/apple/build-bridge-xcframework.sh' を先に実行してください（binaryTarget がパッケージグラフに現れません）。" >&2
fi

# project.yml の FandheIosApp の entitlements・FandheTextWidget と FandheLiveActivity の Info.plist / entitlements は
# cargo fandhe gen の出力を指す。生成してからプロジェクトを作る（無いとそれらのターゲットのビルドが失敗する）。
echo "[generate-xcodeproj] scripts/build/gen-gallery.sh"
"${repo_root}/scripts/build/gen-gallery.sh"
echo "[generate-xcodeproj] xcodegen generate --spec ${spec_file}"
xcodegen generate --spec "${spec_file}" --project "${apple_dir}"

if [[ ! -d "${xcodeproj_path}" ]]; then
  echo "[generate-xcodeproj] エラー: 期待した生成物が見つかりません: ${xcodeproj_path}" >&2
  exit 1
fi
echo "[generate-xcodeproj] 生成確認 OK: ${xcodeproj_path}"

echo "[generate-xcodeproj] 完了。次の手順で 2 ターゲットの列挙を確認してください:"
echo "[generate-xcodeproj]   xcodebuild -list -project ${xcodeproj_path}"

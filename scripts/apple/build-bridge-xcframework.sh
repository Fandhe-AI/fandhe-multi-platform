#!/usr/bin/env bash
# `fandhe-swiftui-bridge` staticlib を watchOS/visionOS 4 ターゲット向けにクロスビルドし、
# `platforms/apple/FandheSwiftUIBridge/Package.swift` が binaryTarget として取り込める
# XCFramework（`FandheBridge.xcframework`）を組み立てる（TASK-3.4-S2 / REQ-3）。
#
# - 出力: Artifacts/FandheBridge.xcframework。`Package.swift` が `FileManager.fileExists` で
#   存在確認して条件付きに配線する。`.gitignore` によりコミットしないため、SPM 依存解決の前に
#   本スクリプトを実行すること。
# - 組み立て: `xcodebuild -create-xcframework` は macOS 専用で Linux CI（Xcode 不在）では
#   使えないため、規約構造（ディレクトリ + Info.plist）を直接組み立てる。
# - ツールチェーン: 4 ターゲット（aarch64-apple-watchos{,-sim} / aarch64-apple-visionos{,-sim}。
#   arm64 スライスのみ）は Rust 1.96.0 のみ rustup 配布。`rust-toolchain.toml` は変えず、
#   本スクリプト内でだけ `cargo +1.96.0` を使う。
# - 範囲外: Xcode ビルドフェーズへの cargo 統合・実機/シミュレータでの実リンク確認は S3（#73）。
#
# 使い方: scripts/apple/build-bridge-xcframework.sh
#   FANDHE_APPLE_TARGETS: 対象ターゲットを空白区切りで上書き（既定: 上記 4 ターゲット全部）。
#   FANDHE_APPLE_TOOLCHAIN: 使用ツールチェーンを上書き（既定: 1.96.0）。
#   冪等: 再実行時は Artifacts/FandheBridge.xcframework を作り直す。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"

package="fandhe-swiftui-bridge"
lib_name="libfandhe_swiftui_bridge.a"
targets="${FANDHE_APPLE_TARGETS:-aarch64-apple-watchos aarch64-apple-watchos-sim aarch64-apple-visionos aarch64-apple-visionos-sim}"
toolchain="${FANDHE_APPLE_TOOLCHAIN:-1.96.0}"

bridge_dir="${repo_root}/platforms/apple/FandheSwiftUIBridge"
header_src="${bridge_dir}/Sources/CFandheBridge/include/fandhe_bridge.h"
artifacts_dir="${bridge_dir}/Artifacts"
xcframework_dir="${artifacts_dir}/FandheBridge.xcframework"
# `Package.swift` が不完全なディレクトリを「生成済み」と誤認しないよう、一時ディレクトリで
# 組み立て、全スライス・Info.plist が揃ってから最終パスへ原子的に mv する。
# xcframework_dir は常に完成状態のみを保つ（旧成果物は mv 成功後にだけ破棄し、失敗時は復元。
# 退避直後の kill -9 等で `.old` だけが残った場合は次回実行の冒頭で復元する）。
staging_dir="${artifacts_dir}/.FandheBridge.xcframework.building"

echo "[build-bridge-xcframework] rustup toolchain install ${toolchain}（導入済みなら no-op）"
rustup toolchain install "${toolchain}" >/dev/null

# 連想配列は使わない（macOS 標準の `/bin/bash` 3.2 で再利用するため `case` で bash 3.2 互換を保つ）。
slice_for_target() {
  case "$1" in
    aarch64-apple-watchos) echo "watchos-arm64" ;;
    aarch64-apple-watchos-sim) echo "watchos-arm64-simulator" ;;
    aarch64-apple-visionos) echo "xros-arm64" ;;
    aarch64-apple-visionos-sim) echo "xros-arm64-simulator" ;;
    *) echo "" ;;
  esac
}
platform_for_target() {
  case "$1" in
    aarch64-apple-watchos|aarch64-apple-watchos-sim) echo "watchos" ;;
    aarch64-apple-visionos|aarch64-apple-visionos-sim) echo "xros" ;;
    *) echo "" ;;
  esac
}
variant_for_target() {
  case "$1" in
    aarch64-apple-watchos-sim|aarch64-apple-visionos-sim) echo "simulator" ;;
    *) echo "" ;;
  esac
}

# 再実行時は一時ディレクトリを作り直す。完成後にだけ最終パスへ rename するため、
# xcframework_dir には触れない（既存の完成品は mv 直前まで残る）。
rm -rf "${staging_dir}"
mkdir -p "${staging_dir}"
trap 'rm -rf "${staging_dir}"' EXIT

libraries_plist_entries=()

for target in ${targets}; do
  slice="$(slice_for_target "${target}")"
  if [[ -z "${slice}" ]]; then
    echo "[build-bridge-xcframework] エラー: 未知のターゲット: ${target}" >&2
    exit 1
  fi

  echo "[build-bridge-xcframework] rustup target add --toolchain ${toolchain} ${target}"
  rustup target add --toolchain "${toolchain}" "${target}" >/dev/null

  echo "[build-bridge-xcframework] cargo +${toolchain} build -p ${package} --release --target ${target}"
  cargo "+${toolchain}" build --manifest-path "${repo_root}/Cargo.toml" -p "${package}" --release --target "${target}"

  built_lib="${repo_root}/target/${target}/release/${lib_name}"
  if [[ ! -f "${built_lib}" ]]; then
    echo "[build-bridge-xcframework] エラー: 期待したビルド成果物が見つからない: ${built_lib}" >&2
    exit 1
  fi

  slice_dir="${staging_dir}/${slice}"
  mkdir -p "${slice_dir}/Headers"
  cp "${built_lib}" "${slice_dir}/${lib_name}"
  # ヘッダの SSOT は `Sources/CFandheBridge/include/fandhe_bridge.h`。
  # 各スライスへはビルド成果物として複製するのみで、編集対象は常にソース側とする。
  cp "${header_src}" "${slice_dir}/Headers/fandhe_bridge.h"

  variant="$(variant_for_target "${target}")"
  platform="$(platform_for_target "${target}")"
  if [[ -n "${variant}" ]]; then
    libraries_plist_entries+=("      <dict>
        <key>LibraryIdentifier</key>
        <string>${slice}</string>
        <key>LibraryPath</key>
        <string>${lib_name}</string>
        <key>HeadersPath</key>
        <string>Headers</string>
        <key>SupportedArchitectures</key>
        <array>
          <string>arm64</string>
        </array>
        <key>SupportedPlatform</key>
        <string>${platform}</string>
        <key>SupportedPlatformVariant</key>
        <string>${variant}</string>
      </dict>")
  else
    libraries_plist_entries+=("      <dict>
        <key>LibraryIdentifier</key>
        <string>${slice}</string>
        <key>LibraryPath</key>
        <string>${lib_name}</string>
        <key>HeadersPath</key>
        <string>Headers</string>
        <key>SupportedArchitectures</key>
        <array>
          <string>arm64</string>
        </array>
        <key>SupportedPlatform</key>
        <string>${platform}</string>
      </dict>")
  fi

  echo "[build-bridge-xcframework] スライス組み立て OK: ${slice_dir}"
done

libraries_plist="$(IFS=$'\n'; echo "${libraries_plist_entries[*]}")"

cat > "${staging_dir}/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundlePackageType</key>
  <string>XFWK</string>
  <key>XCFrameworkFormatVersion</key>
  <string>1.0</string>
  <key>AvailableLibraries</key>
  <array>
${libraries_plist}
  </array>
</dict>
</plist>
EOF

# 全スライス・Info.plist が揃った完成状態でのみ最終パスへ原子的に配置する（同一 FS 内の `mv` は
# アトミック）。旧成果物は mv 成功後にだけ削除する。先に `rm -rf` すると mv 失敗時に EXIT トラップが
# ステージングごと削除し、再ビルド成功まで XCFramework が無い状態になる。
xcframework_backup_dir="${xcframework_dir}.old"
# 前回実行が `.old` への退避直後・昇格前に異常終了（kill -9・OOM 等、EXIT トラップが及ばない終了）
# すると、正規パスが無く `.old` にだけ直前の正常成果物が残る。無条件に `rm -rf` すると今回の
# ビルドの成否に関わらず失うため、先に `.old` から復元する。
if [[ ! -e "${xcframework_dir}" && ! -L "${xcframework_dir}" ]] \
  && [[ -e "${xcframework_backup_dir}" || -L "${xcframework_backup_dir}" ]]; then
  echo "[build-bridge-xcframework] 警告: 前回実行の異常終了を検知。旧成果物（.old）から復元する: ${xcframework_dir}" >&2
  mv "${xcframework_backup_dir}" "${xcframework_dir}"
fi
rm -rf "${xcframework_backup_dir}"
# 想定外にファイル等が残っていても退避対象にする（`-e`/`-L` で存在確認）。
if [[ -e "${xcframework_dir}" || -L "${xcframework_dir}" ]]; then
  mv "${xcframework_dir}" "${xcframework_backup_dir}"
fi
if ! mv "${staging_dir}" "${xcframework_dir}"; then
  echo "[build-bridge-xcframework] エラー: 最終パスへの mv に失敗。旧成果物を復元する: ${xcframework_dir}" >&2
  # mv 失敗時に中途半端な残骸が xcframework_dir に残っている可能性があるため、
  # 復元の有無に関わらず必ず削除してから待避先を書き戻す。
  rm -rf "${xcframework_dir}"
  if [[ -e "${xcframework_backup_dir}" || -L "${xcframework_backup_dir}" ]]; then
    mv "${xcframework_backup_dir}" "${xcframework_dir}"
  fi
  exit 1
fi
rm -rf "${xcframework_backup_dir}"
trap - EXIT

echo "[build-bridge-xcframework] 完了: ${xcframework_dir}"

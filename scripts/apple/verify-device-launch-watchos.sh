#!/usr/bin/env bash
# watchOS 実機へ `FandheWatchApp` をビルド・インストール・起動し、クラッシュせず立ち上がることを検証する（REQ-3 / TASK-3.5-S1）。
# - 設計: verify-simulator-launch.sh の実機版（macOS 限定・冪等・ログは stderr / テンプレート値は stdout・UDID 解決で A03）。
#   相違は署名が必須なことと、デバイス操作が `devicectl` なこと。
# - 呼び出し先: build-bridge-xcframework.sh（初回の XCFramework 先行生成。既定ターゲットに実機向け
#   `aarch64-apple-watchos` を含む）・generate-xcodeproj.sh。呼び出し元は macOS 上の人間担当者で、CI には組み込まない。
# - 実行環境: Xcode・署名済みプロファイル・ペアリング済み実機が要るため macOS 限定。Linux では手順を案内して失敗する
#   （ci.md 準拠で xcodegen 等は自動インストールしない）。
# - 前提（検査せず実行前に満たす）: Issue #12（TASK-18.2）の Apple Developer Program 登録・証明書・プロファイル取得。
#   実機は Series 9 / Ultra 2 以降（XCFramework の実機スライスは arm64 のみで arm64_32 世代は対象外）で、
#   ペアリング済みの iPhone 経由で devicectl から見えること。
#
# 使い方: scripts/apple/verify-device-launch-watchos.sh
#   FANDHE_WATCH_DEVICE_NAME: 機種名（例: "Apple Watch Series 10 (46mm)"。`hardwareProperties.marketingName`）。
#     実在する機種名との完全一致のみ許容し、それ以外は停止する。一致したデバイスの identifier
#     （`^[0-9A-Fa-f-]{8,64}$` で検証済み）へ解決して install/launch に渡す（A03: 名前文字列は展開しない）。
#     既定は watchOS かつ `pairingState == paired` の実機を自動選択（`tunnelState` は必須にせず `connected` を優先、
#     同順位は先頭。未ペアリングは除外）。
#   FANDHE_DEVELOPMENT_TEAM: 署名チーム。未指定なら Xcode 側の既定チームに従う（project.yml には書かない）。
#   FANDHE_ALLOW_PROVISIONING_UPDATES=1: `xcodebuild -allowProvisioningUpdates` を有効にする（`~/Library` への
#     書き込みを伴うため既定オフの明示的オプトイン）。冪等: インストール済みでも再実行できる（上書きインストール）。
# 出力: 標準出力末尾に §5-3 結果記録テンプレートへ転記する値。進捗ログ・xcodebuild の出力は標準エラー。
# 秘密情報（security.md）: 証明書シリアル・署名アイデンティティ名・Team ID・デバイス個体識別子は出力しない
# （署名アイデンティティは件数のみ）。xcodebuild の全出力はログファイルへだけ書き、標準エラーへは末尾のみ出す。
# ログは Issue・PR に貼らない（手順書 §5-4）。
# 自動化対象外の目視確認（手順書 §5-2-1）: 表示文言が `fandhe_core::sample_screen()` 由来でフォールバックでないこと・
# ボタン押下が Rust コア側に反映されること・`WatchScreenModel.lastError == nil` かつクラッシュなしで起動完了すること。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"
apple_dir="${repo_root}/platforms/apple"
xcodeproj_path="${apple_dir}/Fandhe.xcodeproj"
xcframework_info_plist="${apple_dir}/FandheSwiftUIBridge/Artifacts/FandheBridge.xcframework/Info.plist"
# `/target` は .gitignore 済みなので DerivedData もここに置く（新規 .gitignore エントリ不要）。
derived_data_dir="${repo_root}/target/apple-device-derived-data"
build_log_dir="${derived_data_dir}/build-logs"

scheme="FandheWatchApp"
bundle_id="com.fandhe.watchapp"

# 進捗ログ・エラーは標準エラー出力へ書く（標準出力は関数の戻り値・最終テンプレート専用）。
log() {
  echo "[verify-device-launch-watchos] $*" >&2
}

err() {
  echo "[verify-device-launch-watchos] エラー: $*" >&2
}

# --- 1. 環境検査（macOS + 必須ツール） -------------------------------------
if [[ "$(uname -s)" != "Darwin" ]]; then
  err "本スクリプトは macOS 上でのみ実行できます（Xcode ツールチェーン・実機接続必須）。"
  echo "[verify-device-launch-watchos] 手順: macOS 上で以下を実行してください。" >&2
  echo "[verify-device-launch-watchos]   1. brew install xcodegen jq" >&2
  echo "[verify-device-launch-watchos]   2. bash scripts/apple/verify-device-launch-watchos.sh" >&2
  exit 1
fi

for tool in xcodebuild xcrun xcodegen jq security; do
  if ! command -v "${tool}" >/dev/null 2>&1; then
    err "${tool} が見つかりません。"
    echo "[verify-device-launch-watchos] 導入手順（自動インストールは行いません — ci.md 準拠）: Xcode / Xcode Command Line Tools を導入し、xcodegen・jq は 'brew install xcodegen jq' で導入してください。" >&2
    exit 1
  fi
done

mkdir -p "${build_log_dir}"

# --- 2. 署名アイデンティティの存在確認（件数のみログへ出す。A05/秘密情報対策） ----
identity_count="$(security find-identity -v -p codesigning 2>/dev/null | grep -cE '^[[:space:]]*[0-9]+\)' || true)"
if [[ "${identity_count}" -eq 0 ]]; then
  err "コード署名アイデンティティがキーチェーンに見つかりません（件数: 0）。"
  echo "[verify-device-launch-watchos] docs/environment/apple-developer-setup.md に従い Apple Development 証明書を取得・インポートしてください。" >&2
  exit 1
fi
log "コード署名アイデンティティ: ${identity_count} 件確認（詳細はログへ出力しません）。"

# --- 3. 実機の解決（devicectl の JSON 出力から identifier を取得） --------------
# テキスト表は将来の形式変更に弱く、実機 identifier は simctl の UDID と形式が異なる
# （8-4-4-4-12 の保証がない）ため、`--json-output` を jq で解析する。
devicectl_json="${derived_data_dir}/devicectl-list-devices.json"
log "xcrun devicectl list devices --json-output ${devicectl_json}"
# `--json-output` 指定時も人間可読の表が標準出力へ出続ける。この表にはデバイス名・identifier が
# 含まれ、標準エラーへ流すと秘密情報の混入禁止方針（security.md）に反するため、標準出力は破棄する。
if ! xcrun devicectl list devices --json-output "${devicectl_json}" >/dev/null; then
  err "devicectl list devices に失敗しました。実機が Mac（または経由の iPhone）とペアリング済みか確認してください。"
  exit 1
fi

# watchOS デバイスを "<表示名>\t<identifier>" で 1 行ずつ抽出する。
# - 表示名: 個体名でなく機種名（`hardwareProperties.marketingName`、例: "Apple Watch Series 10 (46mm)"）を
#   優先する。§5-3 テンプレートへそのまま転記されるため、個体名を記録に残さない。取得できない場合のみ
#   deviceProperties.name にフォールバックする。
# - identifier: 固定長を仮定せず `^[0-9A-Fa-f-]{8,64}$` で緩く検証する。
# - 候補: `reality` が "physical"（シミュレーターを除外）で、`pairingState` が "paired" のものだけ（未ペアリングを除外）。`tunnelState` は条件にしない。
#   ペアリング済みでも install/launch 前は "available" や "disconnected" が多く、必須にすると
#   使用可能な実機が見つからずインストール前に中断してしまう。`connected` は成功率が高いので
#   同じ集合の中で先に並べる（sort_by のタイブレーク。除外はしない）。
watch_devices="$(jq -r '
  [
    .result.devices[]?
    | select(.deviceProperties.platform // .hardwareProperties.platform // "" | test("watch"; "i"))
    | select((.hardwareProperties.reality // "") == "physical")
    | select(((.connectionProperties.pairingState // "") | ascii_downcase) == "paired")
  ]
  | sort_by(if ((.connectionProperties.tunnelState // "") | ascii_downcase) == "connected" then 0 else 1 end)
  | .[]
  | [(.hardwareProperties.marketingName // .deviceProperties.name), .identifier] | @tsv
' "${devicectl_json}" 2>/dev/null || true)"

if [[ -z "${watch_devices}" ]]; then
  err "ペアリング済みの watchOS 実機が見つかりません（devicectl list devices の結果に該当なし。未ペアリングのデバイスは候補から除外しています）。"
  echo "[verify-device-launch-watchos] 実機を Mac にペアリング済みの iPhone 経由で接続し、信頼設定を済ませてください。Apple Watch アプリで「このデバイスとの接続」が確立されているかも確認してください。" >&2
  exit 1
fi

override_value="${FANDHE_WATCH_DEVICE_NAME:-}"
matched_line=""
if [[ -n "${override_value}" ]]; then
  matched_line="$(echo "${watch_devices}" | while IFS=$'\t' read -r name identifier; do
    if [[ "${name}" == "${override_value}" ]]; then
      printf '%s\t%s\n' "${name}" "${identifier}"
      break
    fi
  done)"
  if [[ -z "${matched_line}" ]]; then
    err "FANDHE_WATCH_DEVICE_NAME=${override_value} は検出済みの watchOS 実機に見つかりません（完全一致のみ許容）。"
    echo "[verify-device-launch-watchos] 検出済みデバイス一覧:" >&2
    echo "${watch_devices}" | cut -f1 >&2
    exit 1
  fi
else
  matched_line="$(echo "${watch_devices}" | head -n 1)"
fi

device_name="$(echo "${matched_line}" | cut -f1)"
device_identifier="$(echo "${matched_line}" | cut -f2)"

# A03 対策: identifier を保守的な文字集合で検証してからのみ後続コマンドへ渡す。
if [[ ! "${device_identifier}" =~ ^[0-9A-Fa-f-]{8,64}$ ]]; then
  err "デバイス identifier の形式が想定外です（devicectl の出力形式が変わった可能性があります。identifier 自体は個体識別子のためログへ出しません）。"
  exit 1
fi
log "watchOS 実機: ${device_name}（identifier は個体識別子のためログへ出しません）"

# install/launch 失敗時のログ抜粋（tail）には devicectl が identifier（UDID 相当）を
# 含めて出力することがあるため、表示前に必ず本関数を通して redact する
# （security.md: 標準出力・標準エラーいずれにも UDID 相当の識別子を出力しない）。
redact_device_identifiers() {
  sed -E "s/${device_identifier}/<device-identifier-redacted>/g; s/[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}/<uuid-redacted>/g"
}

# --- 4. 初回制約への対応（XCFramework 先行生成） ----------------------------
# `build-bridge-xcframework.sh` の既定ターゲットには実機向け `aarch64-apple-watchos`
# （slice: watchos-arm64）が含まれるため、追加の環境変数指定は不要。
if [[ ! -f "${xcframework_info_plist}" ]]; then
  log "Artifacts/FandheBridge.xcframework が未生成のため先行生成します（実機スライス aarch64-apple-watchos を含む）。"
  bash "${script_dir}/build-bridge-xcframework.sh" 1>&2
else
  log "Artifacts/FandheBridge.xcframework は生成済みです（先行生成をスキップ）。実機スライスが含まれているか不明な場合は削除して再生成してください。"
fi

# --- 5. .xcodeproj 生成 ------------------------------------------------------
log "generate-xcodeproj.sh を実行します。"
bash "${script_dir}/generate-xcodeproj.sh" 1>&2

# --- 6. 実機向け署名付きビルド ------------------------------------------------
# DEVELOPMENT_TEAM は project.yml に一切書かず、環境変数からのみ注入する
# （project.yml 末尾コメント・security.md 準拠）。xcodebuild の全出力（Team ID を
# 含みうる）はログファイルへのみ書き、標準エラーへは要点のみを表示する。
log "xcodebuild build -scheme ${scheme} -destination 'generic/platform=watchOS'"
build_log_file="${build_log_dir}/${scheme}-device.log"

xcodebuild_args=(
  build
  -project "${xcodeproj_path}"
  -scheme "${scheme}"
  -destination "generic/platform=watchOS"
  -derivedDataPath "${derived_data_dir}"
)
if [[ -n "${FANDHE_DEVELOPMENT_TEAM:-}" ]]; then
  xcodebuild_args+=("DEVELOPMENT_TEAM=${FANDHE_DEVELOPMENT_TEAM}")
  log "DEVELOPMENT_TEAM を環境変数から注入します（値はログへ出しません）。"
else
  log "FANDHE_DEVELOPMENT_TEAM 未指定。Xcode 側の既定チーム設定に従います（未設定の場合は署名エラーになります）。"
fi
if [[ "${FANDHE_ALLOW_PROVISIONING_UPDATES:-0}" == "1" ]]; then
  xcodebuild_args+=(-allowProvisioningUpdates)
  log "FANDHE_ALLOW_PROVISIONING_UPDATES=1 のため -allowProvisioningUpdates を有効化します（~/Library への書き込みを伴います）。"
fi

if ! xcodebuild "${xcodebuild_args[@]}" >"${build_log_file}" 2>&1; then
  err "xcodebuild build に失敗しました（${scheme}）。詳細ログ: ${build_log_file}"
  echo "[verify-device-launch-watchos] 注意: 上記ログファイルには DEVELOPMENT_TEAM 等の署名情報が含まれる場合があります。Issue・PR には貼らず、要点のみ共有してください。" >&2
  tail -n 40 "${build_log_file}" >&2
  exit 1
fi

app_path="$(find "${derived_data_dir}/Build/Products" -maxdepth 2 -type d -name "${scheme}.app" | head -n 1)"
if [[ -z "${app_path}" ]]; then
  err "${scheme}.app のビルド成果物が見つかりません（${derived_data_dir}/Build/Products 配下）。詳細ログ: ${build_log_file}"
  exit 1
fi
log "ビルド成功: ${app_path}"

# --- 7. 実機へのインストール・起動 --------------------------------------------
# identifier のみを devicectl へ渡す（A03 対策。§3 で実在確認済みの identifier）。
log "xcrun devicectl device install app --device <identifier> ${app_path}"
install_log_file="${build_log_dir}/${scheme}-install.log"
if ! xcrun devicectl device install app --device "${device_identifier}" "${app_path}" >"${install_log_file}" 2>&1; then
  err "devicectl device install app に失敗しました。詳細ログ: ${install_log_file}"
  tail -n 40 "${install_log_file}" | redact_device_identifiers >&2
  exit 1
fi
log "インストール成功。"

log "xcrun devicectl device process launch --device <identifier> ${bundle_id}"
launch_log_file="${build_log_dir}/${scheme}-launch.log"
if ! xcrun devicectl device process launch --terminate-existing --device "${device_identifier}" "${bundle_id}" >"${launch_log_file}" 2>&1; then
  err "devicectl device process launch に失敗しました。詳細ログ: ${launch_log_file}"
  echo "[verify-device-launch-watchos] devicectl 経路が使えない場合は手順書の Xcode GUI（Run ボタン）フォールバック手順を使用してください。" >&2
  tail -n 40 "${launch_log_file}" | redact_device_identifiers >&2
  exit 1
fi
log "起動コマンド発行成功（クラッシュせず起動しているかは実機の目視確認が必要です）。"

# --- 8. §5-3 結果記録テンプレート向けの整形出力（標準出力） -------------------
log "完了。以下の結果記録テンプレートを控えてください。"
cat <<EOF

--- watchOS 実機起動 ---
デバイス機種: ${device_name}
ビルド構成: Debug（xcodebuild 既定）
インストール結果: 成功
起動コマンド発行結果: 成功（devicectl の終了コードで判定。クラッシュ有無は目視確認が必要）

--- 目視確認（自動化対象外・手動で確認のうえ記入） ---
表示文言（フォールバックでないか）:
lastError（watchOS）:
クラッシュの有無:
スクリーンショット:
合否:
EOF

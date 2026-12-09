#!/usr/bin/env bash
# visionOS 実機（Apple Vision Pro）上で `FandheVisionApp` が署名ビルドで起動することを macOS 上で 1 コマンド検証する
# （REQ-3 / TASK-3.5-S2）。
# - 設計: verify-simulator-launch.sh の実機版（署名ビルド・devicectl 経由のインストール・起動）。watchOS 実機検証と
#   並列に作られたため共有スクリプトにせず、visionOS 専用のファイルとして独立させている。
# - 呼び出し先: build-bridge-xcframework.sh（初回の XCFramework 先行生成）・generate-xcodeproj.sh。ビルドロジックは
#   重複させず、両者と `xcodebuild` / `xcrun devicectl` の呼び出し順序の統合だけを担う。呼び出し元は macOS 上の人間担当者。
# - 実行環境: Xcode と Apple Development 証明書が要るため macOS 限定。Linux では手順を案内して失敗する
#   （ci.md 準拠で xcodegen 等は自動インストールせず、存在確認と導入案内のみ）。
# - 前提: Issue #12（TASK-18.2）の Apple Developer Program 登録・証明書・Development プロファイル・実機 UDID の登録。
#   Vision Pro 実機の Developer Mode 有効化と Xcode との Wi-Fi ペアリング。macOS + Xcode（visionOS SDK）・xcodegen 導入済み。
#
# 使い方: scripts/apple/verify-visionos-device-launch.sh
#   FANDHE_VISION_DEVICE: デバイス名の上書き（既定: `xcrun devicectl list devices` の visionOS 実機の先頭）。devicectl の
#     出力はカラム区切り表で名前欄の抽出に実機依存の前提があるため、前方一致で判定する（resolve_device_identifier 内コメント
#     参照）。一致した行から実在確認済みの識別子（UUID）だけを抽出して後続コマンドへ渡す（A03: 一致の厳密さによらず
#     UUID だけを展開する）。
#   FANDHE_DEVELOPMENT_TEAM（Apple Developer Team ID）: 必須。実機向け署名ビルドは Automatic Signing でも CLI
#     （xcodebuild -allowProvisioningUpdates）から対象チームを解決できず署名エラーになるため、未設定は案内のうえ即座に
#     失敗する（fail-fast）。`DEVELOPMENT_TEAM=<値>` としてビルド設定へ注入し、project.yml・リポジトリへは書かない。
#     値はログへ出さず、xcodebuild の出力ダンプからもマスクする。
#   冪等: インストール済みでも再実行できる（install は上書き）。
# 出力: 標準出力末尾に結果記録テンプレートへ転記する値。進捗ログ・xcodebuild の出力は標準エラー。
# 自動化対象外の目視確認（手順書）: 表示文言が `fandhe_core::sample_screen()` 由来でフォールバック文言でないこと・
# ボタン押下が Rust コア側に反映されること・一定時間クラッシュしないこと。
# セキュリティ（security.md）: 証明書シリアル・Team ID・UDID はログ・stdout へ出さない（件数・成否のみ表示）。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"
apple_dir="${repo_root}/platforms/apple"
xcodeproj_path="${apple_dir}/Fandhe.xcodeproj"
xcframework_info_plist="${apple_dir}/FandheSwiftUIBridge/Artifacts/FandheBridge.xcframework/Info.plist"
# `/target` は .gitignore 済みなので DerivedData もここに置く（新規 .gitignore エントリ不要）。
derived_data_dir="${repo_root}/target/apple-device-derived-data"
build_log_dir="${derived_data_dir}/build-logs"

scheme_name="FandheVisionApp"
app_name="FandheVisionApp"
bundle_id="com.fandhe.visionapp"

# 進捗ログ・エラーは標準エラー出力へ書く（標準出力は関数の戻り値・最終テンプレート専用）。
log() {
  echo "[verify-visionos-device-launch] $*" >&2
}

err() {
  echo "[verify-visionos-device-launch] エラー: $*" >&2
}

# --- 1. 環境検査（macOS + 必須ツール） -------------------------------------
if [[ "$(uname -s)" != "Darwin" ]]; then
  err "本スクリプトは macOS 上でのみ実行できます（Xcode ツールチェーン必須）。"
  echo "[verify-visionos-device-launch] 手順: macOS 上で以下を実行してください。" >&2
  echo "[verify-visionos-device-launch]   1. brew install xcodegen" >&2
  echo "[verify-visionos-device-launch]   2. bash scripts/apple/verify-visionos-device-launch.sh" >&2
  exit 1
fi

for tool in xcodebuild xcrun xcodegen python3; do
  if ! command -v "${tool}" >/dev/null 2>&1; then
    err "${tool} が見つかりません。"
    echo "[verify-visionos-device-launch] 導入手順（自動インストールは行いません — ci.md 準拠）: Xcode / Xcode Command Line Tools を導入し、xcodegen は 'brew install xcodegen' で導入してください。" >&2
    exit 1
  fi
done

if ! xcrun devicectl --version >/dev/null 2>&1; then
  err "xcrun devicectl が利用できません（Xcode 15 以降が必要です）。"
  echo "[verify-visionos-device-launch] Xcode を最新版へ更新してください。" >&2
  exit 1
fi

mkdir -p "${build_log_dir}"

# --- 2. 署名前提の検査（Apple Development 証明書） --------------------------
# 証明書シリアル・Team ID はログへ出力しない（件数のみ表示。security.md 準拠）。
codesigning_identity_count="$(security find-identity -v -p codesigning 2>/dev/null | grep -cE '"Apple Development' || true)"
if [[ "${codesigning_identity_count}" -lt 1 ]]; then
  err "Apple Development 証明書がキーチェーンに見つかりません（0 件）。"
  echo "[verify-visionos-device-launch] docs/environment/apple-developer-setup.md の手順に従い、Apple Developer Program 登録・証明書取得（Issue #12）を先に完了してください。" >&2
  exit 1
fi
log "Apple Development 証明書を ${codesigning_identity_count} 件検出しました（詳細はログへ出力しません）。"

# FANDHE_DEVELOPMENT_TEAM の未設定を実行前に検出する（fail-fast）。Automatic Signing でも CLI
# （xcodebuild -allowProvisioningUpdates）は Xcode のログイン済みアカウントの既定チームを解決できず、
# 未設定だと xcodebuild build の段階で署名エラーになる。値はログへ出さず件数・成否のみ表示する。
if [[ -z "${FANDHE_DEVELOPMENT_TEAM:-}" ]]; then
  err "環境変数 FANDHE_DEVELOPMENT_TEAM が未設定です。"
  echo "[verify-visionos-device-launch] 実機向け署名ビルドには Apple Developer Team ID が必要です。" >&2
  echo "[verify-visionos-device-launch] 手順: Apple Developer サイト（Membership 詳細）または" >&2
  echo "[verify-visionos-device-launch]   Xcode > Settings > Accounts > (Apple ID を選択) > Team 一覧で確認し、" >&2
  echo "[verify-visionos-device-launch]   'export FANDHE_DEVELOPMENT_TEAM=<Team ID>' を実行してから再実行してください" >&2
  echo "[verify-visionos-device-launch]   （Team ID 自体をコミット・ログ・Issue へ貼り付けないこと。security.md 準拠）。" >&2
  exit 1
fi
log "FANDHE_DEVELOPMENT_TEAM の設定を確認しました（値はログへ出力しません）。"

# --- 3. 初回制約への対応（XCFramework 先行生成） ----------------------------
# generate-xcodeproj.sh 冒頭コメントに記載のとおり、Package.swift の binaryTarget は
# SwiftPM マニフェスト評価（依存解決）時点で XCFramework の存在を判定するため、
# 初回のみ「xcodegen generate / Xcode を開く」より前に生成しておく必要がある。
if [[ ! -f "${xcframework_info_plist}" ]]; then
  log "Artifacts/FandheBridge.xcframework が未生成のため先行生成します。"
  bash "${script_dir}/build-bridge-xcframework.sh" 1>&2
else
  log "Artifacts/FandheBridge.xcframework は生成済みです（先行生成をスキップ）。"
fi

# --- 4. .xcodeproj 生成 ------------------------------------------------------
log "generate-xcodeproj.sh を実行します。"
bash "${script_dir}/generate-xcodeproj.sh" 1>&2

# --- 5. 実機デバイス解決 ------------------------------------------------------
#
# `xcrun devicectl list devices` の出力から visionOS 実機を抽出し、"<表示名>|<識別子>" で 1 件返す。
# FANDHE_VISION_DEVICE 指定時は名前の前方一致を許容する（devicectl はカラム区切り表のため、名前欄の
# 抽出方法が simulator 版の resolve_sim_device と異なる）。install/launch へは実在確認済みの識別子
# （UUID）だけを渡す（A03: 名前は自由テキストのため展開しない。この安全性は一致の厳密さに依存しない）。
#
# 【devicectl の出力形式に関する前提（要 macOS 実機確認）】
# `xcrun devicectl list devices` はヘッダー行＋「Name  Hostname  Identifier  State  Model」の
# 2 個以上スペース区切り表を出す想定（Xcode 15 系の一般的な形式）。simctl と違い名前欄と UUID の間に
# Hostname 列が挟まるため、UUID 手前までを名前とすると Hostname を巻き込む。そこで「2 個以上の空白」を
# カラム区切りとみなして名前欄だけを抽出する（デバイス名は単一スペースを含みうるが、カラム区切りは
# それより広い前提）。実機の出力と異なる場合は、下記 `extract_device_name` の sed パターンを実測値に合わせて調整する。
extract_device_name() {
  sed -E 's/[[:space:]]{2,}.*$//' | sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//'
}

# devicectl の生出力（Identifier 列に UUID を含む）をログ・stderr へ出す前に必ず通す
# （UDID をログに残さない方針。security.md）。
mask_device_identifiers() {
  sed -E 's/[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}/<REDACTED-UDID>/g'
}

# xcodebuild の出力（失敗時ログダンプ等）を通す共通マスク。xcodebuild は `DEVELOPMENT_TEAM = XXXXXXXXXX`
# の形でビルド設定をそのまま書くため、UUID マスクだけでは Team ID が漏れる（security.md）。
# 1) FANDHE_DEVELOPMENT_TEAM は冒頭の fail-fast で必須化済みなので、その値をリテラル一致で置換する（主経路）。
# 2) 保険として `DEVELOPMENT_TEAM = <値>` 形式の設定行も捕捉する。右辺だけを対象にした狭い正規表現にするのは、
#    英数字 10 文字全体を対象にするとターゲット名・ハッシュ断片等まで潰し、失敗診断の情報を失うため。
mask_secrets() {
  local input
  input="$(cat)"
  if [[ -n "${FANDHE_DEVELOPMENT_TEAM:-}" ]]; then
    input="${input//${FANDHE_DEVELOPMENT_TEAM}/<REDACTED-TEAM>}"
  fi
  printf '%s\n' "${input}" \
    | mask_device_identifiers \
    | sed -E 's/(DEVELOPMENT_TEAM[[:space:]]*[:=][[:space:]]*)[A-Za-z0-9]+/\1<REDACTED-TEAM>/g'
}

resolve_device_identifier() {
  local override_value="${FANDHE_VISION_DEVICE:-}"
  local list_output
  if ! list_output="$(xcrun devicectl list devices 2>&1)"; then
    err "xcrun devicectl list devices に失敗しました: $(echo "${list_output}" | mask_device_identifiers)"
    exit 1
  fi

  # 既定の表に Reality 列は無いため、--json-output で reality が physical の Identifier を集め、
  # その Identifier を含む行だけを残す（シミュレーターを除く。判定は scripts/ios/lib/devicectl-devices.py と同じ）。
  local json_file physical_ids
  json_file="$(mktemp)"
  if ! xcrun devicectl list devices --json-output "${json_file}" >/dev/null 2>&1; then
    rm -f "${json_file}"
    err "xcrun devicectl list devices --json-output に失敗しました。"
    exit 1
  fi
  physical_ids="$(python3 - "${json_file}" <<'PYEOF' 2>/dev/null || true
import json, sys
with open(sys.argv[1]) as f:
    data = json.load(f)
for device in data.get("result", {}).get("devices", []):
    if (device.get("hardwareProperties") or {}).get("reality") == "physical" and device.get("identifier"):
        print(device["identifier"])
PYEOF
)"
  rm -f "${json_file}"

  # visionOS 実機は Model 列等に "Vision" を含む行として現れる想定。
  # UUID は `[0-9A-Fa-f-]{36}` 形式で抽出する（simulator 版の extract_udid と同一パターン）。
  local vision_lines=""
  if [[ -n "${physical_ids}" ]]; then
    vision_lines="$(echo "${list_output}" | grep -iE 'vision' | grep -iF -f <(printf '%s\n' "${physical_ids}") || true)"
  fi

  # available（接続・ペアリング済み）でない行を選ぶと install が失敗する。devicectl には simulator 版の
  # `list devices available` 相当のフィルタが無いため、該当時は警告ログへ状態を残す。
  local matched_line=""
  if [[ -n "${override_value}" ]]; then
    matched_line="$(echo "${vision_lines}" | while IFS= read -r line; do
      name="$(extract_device_name <<<"${line}")"
      # 完全一致だと Hostname 巻き込みの実測差異で常に不一致になりうるため、前方一致を許容する。
      if [[ "${name}" == "${override_value}"* ]]; then
        echo "${line}"
        break
      fi
    done)"
    if [[ -z "${matched_line}" ]]; then
      err "FANDHE_VISION_DEVICE=$(echo "${override_value}" | mask_device_identifiers) は接続済みの visionOS 実機に見つかりません（前方一致で判定）。"
      echo "[verify-visionos-device-launch] 接続済みデバイス一覧（該当行。識別子（UUID）はマスク済み）:" >&2
      echo "${vision_lines}" | mask_device_identifiers >&2
      exit 1
    fi
  else
    matched_line="$(echo "${vision_lines}" | head -n 1)"
    if [[ -z "${matched_line}" ]]; then
      err "接続済みの visionOS 実機が見つかりません。"
      echo "[verify-visionos-device-launch] Apple Vision Pro の Developer Mode を有効化し、Xcode と同一 Wi-Fi でペアリングしてください。" >&2
      exit 1
    fi
  fi

  if ! grep -qi 'available' <<<"${matched_line}"; then
    log "警告: 選択したデバイス行に 'available' 相当の状態表記が見当たりません。接続・ペアリング状態を確認してください（該当行の状態表記はログ上部の devicectl 生出力を参照）。"
  fi

  local device_name
  device_name="$(extract_device_name <<<"${matched_line}")"
  local device_identifier
  device_identifier="$(echo "${matched_line}" | grep -oE '[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}' | head -n 1 || true)"
  if [[ -z "${device_identifier}" ]]; then
    err "デバイス行から識別子（UUID）を抽出できませんでした（該当行の形式が想定と異なります）。devicectl の出力形式が本スクリプトの前提と異なる可能性があります。"
    exit 1
  fi
  echo "${device_name}|${device_identifier}"
}

device_resolved="$(resolve_device_identifier)"
device_name="${device_resolved%%|*}"
device_identifier="${device_resolved##*|}"
# UDID・個体識別子はログへ出力しない（機種名のみ表示。security.md 準拠）。
log "visionOS 実機デバイス: ${device_name}"

# --- 6. 実機向け署名ビルド ----------------------------------------------------
#
# `-allowProvisioningUpdates` は Apple Development 証明書・Development プロファイルの自動更新を許可するが、
# 署名種別は project.yml の CODE_SIGN_STYLE: Automatic の範囲に閉じる（A05: 過剰権限を追加しない）。
# FANDHE_DEVELOPMENT_TEAM は手順 2 の fail-fast で未設定を検出済みのため、無条件にビルド設定へ注入する。
# 値はログへ出さず、失敗ログダンプからも mask_secrets でマスクする。
build_args=(
  build
  -project "${xcodeproj_path}"
  -scheme "${scheme_name}"
  -destination "generic/platform=visionOS"
  -derivedDataPath "${derived_data_dir}"
  -allowProvisioningUpdates
  "DEVELOPMENT_TEAM=${FANDHE_DEVELOPMENT_TEAM}"
)

log "xcodebuild build -scheme ${scheme_name} -destination 'generic/platform=visionOS'"
log_file="${build_log_dir}/${scheme_name}-device.log"
if ! xcodebuild "${build_args[@]}" >"${log_file}" 2>&1; then
  err "xcodebuild build に失敗しました（${scheme_name}）。詳細ログ: ${log_file}"
  # 詳細ログファイル自体（${log_file}）には Team ID 等がマスクされずに残るため、
  # フォローアップ（GitHub issue へ貼り付け等）ではこの stderr 出力（マスク済み）のみを
  # 使うこと。ログファイルそのものを配布・貼付しないこと（security.md 準拠）。
  tail -n 40 "${log_file}" | mask_secrets >&2
  exit 1
fi

app_path="$(find "${derived_data_dir}/Build/Products" -maxdepth 2 -type d -name "${app_name}.app" 2>/dev/null | head -n 1 || true)"
if [[ -z "${app_path}" ]]; then
  err "${app_name}.app のビルド成果物が見つかりません（${derived_data_dir}/Build/Products 配下）。詳細ログ: ${log_file}"
  exit 1
fi

# --- 7. インストール・起動 ----------------------------------------------------
#
# UDID のみを引数として devicectl へ渡す（A03 対策。resolve_device_identifier が
# 実在確認済み）。launch 成功（PID 取得）を成否判定とする。
log "xcrun devicectl device install app --device <device> ${app_path}"
install_output=""
if ! install_output="$(xcrun devicectl device install app --device "${device_identifier}" "${app_path}" 2>&1)"; then
  err "devicectl device install app に失敗しました: $(echo "${install_output}" | mask_device_identifiers)"
  exit 1
fi
log "install 完了。"

log "xcrun devicectl device process launch --device <device> ${bundle_id}"
launch_output=""
if ! launch_output="$(xcrun devicectl device process launch --device "${device_identifier}" "${bundle_id}" 2>&1)"; then
  err "devicectl device process launch に失敗しました: $(echo "${launch_output}" | mask_device_identifiers)"
  exit 1
fi

# 成否判定は devicectl launch コマンド自体の終了コードだけで行う（上の if で確認済み）。PID の抽出は
# テンプレートへの参考情報にすぎず、devicectl の出力キー名は Linux では実測できないため、抽出できなくても
# 致命エラーにしない（launch は成功しており、macOS 側の運用者を手詰まりにしない）。
# 抽出できなければ生出力をそのままテンプレートへ流す。
launch_pid="$(echo "${launch_output}" | grep -oE 'processIdentifier[[:space:]:=]+[0-9]+' | grep -oE '[0-9]+' | head -n 1 || true)"
if [[ -z "${launch_pid}" ]]; then
  launch_pid="(未取得。生出力（識別子（UUID）はマスク済み）: $(echo "${launch_output}" | mask_device_identifiers))"
  log "警告: process launch の出力から PID を自動抽出できませんでした。生出力をテンプレートへ転記します（devicectl の出力キー名が想定と異なる可能性があります）。"
else
  log "launch 成功（PID: ${launch_pid}）。"
fi

# --- 8. 結果記録テンプレート向けの整形出力（標準出力） -------------------------
log "完了。以下の結果記録テンプレートを控えてください。"
cat <<EOF

--- visionOS 実機 ---
機種: ${device_name}
起動結果: 成功（devicectl launch の終了コードで判定。PID: ${launch_pid}）

--- 目視確認（自動化対象外・手動で確認のうえ記入） ---
表示文言（フォールバックでないか）:
一定時間クラッシュしないこと:
スクリーンショット:
合否:

（注意）UDID・証明書シリアル・Team ID は記録に含めないこと（security.md 準拠）。
EOF

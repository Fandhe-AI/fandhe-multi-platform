#!/usr/bin/env bash
# iPhone 実機（無料 Apple ID の Personal Team・free provisioning 前提）への fandhe アプリのビルド・実署名・
# インストール・起動確認を行う（TASK-1.4 系 / REQ-1）。計測は含まない（scripts/ios/measure-cold-start.sh 等、
# 有償 Apple Developer Program〔Issue #12〕完了後のスコープ）。
# - 由来: measure-cold-start.sh のフェーズ 1〜3（接続確認・cargo build → .app 手組み → .mobileprovision 埋め込み →
#   entitlements 抽出 → codesign）を、計測なしの起動確認専用に独立実装する（あちらは Xcode 16 必須の --console 計測を含む）。
#   規約（フェーズ分割・決定的パス受け渡し・進捗ログは stderr／結果は stdout）は build-simulator-app.sh に倣う。
# - 範囲: 前提検査 → 接続確認 → プロファイル確保 → ビルド → 実署名 → インストール → 起動コマンド送出まで。起動後の判定は
#   人間の目視に委ねる（devicectl に logcat・screencap 相当が無く libimobiledevice 等の追加依存が要るため。Android 版
#   scripts/android/verify-android-launch.sh とは粒度が異なる）。uninstall は既定で行わない。
# - 署名: platforms/apple/project.yml の FandheIosApp（CODE_SIGN_STYLE: Automatic）を bundle id を
#   FANDHE_IOS_BUNDLE_ID に替えて `-allowProvisioningUpdates` でビルドさせてプロファイルを自動生成させ、
#   その .mobileprovision を手組みの Rust/winit 製 FandheIosApp（fandhe-gallery）へ流用する。
#   App ID は全チームで重複できないため、ほかのチームが登録済みの bundle id は Personal Team では取れない。
#   ワイルドカードのプロファイルも受ける。署名の entitlements は cargo-fandhe と同じ規則で作る
#   （application-identifier を `<prefix>.<bundle id>` に、宣言のキーは宣言の値に。scripts/ios/lib/provisioning_profile.py）。
#
# 環境変数（値・個体識別子はログへ出さない。UDID・SHA1 は末尾数桁のマスク表示のみ。security.md）:
#   FANDHE_IOS_BUNDLE_ID          既定: com.fandhe.iosapp。Personal Team ではほかのチームと重ならない値
#                                  （自分のドメインの逆順など）にする。プロファイル生成・選定・Info.plist・起動に使う。
#   FANDHE_IOS_DEVICE_UDID        既定: 空（`xcrun devicectl list devices` から接続中の iOS 実機を自動解決。シミュレーターは除く。
#                                  複数台なら候補を列挙して停止）。Finder・Xcode の UDID でも、devicectl の Identifier でもよい。
#   FANDHE_DEVELOPMENT_TEAM       既定: 空（署名証明書から Team ID を自動解決。曖昧なら候補件数のみ報告して停止。
#                                  命名は verify-device-launch-watchos.sh・verify-visionos-device-launch.sh と同じ）。
#   FANDHE_IOS_PROVISIONING_PROFILE 既定: 空（自動生成・自動解決）。指定時も自動選定と同じ 4 条件（bundle id〔完全一致か
#                                  ワイルドカード〕・development team・対象実機・有効期限）を検証してから採用する。署名前の必須検証を無効化しないため迂回手段は無い（fail-closed）。不一致・検証不能は原因別
#                                  （no-bundle-match / team-mismatch / device-not-provisioned / expired）に案内して停止する。
#   FANDHE_IOS_CODESIGN_IDENTITY  既定: 空（プロファイルの証明書と `security find-identity -v -p codesigning` を SHA1 ハッシュで
#                                  突き合わせて自動解決。曖昧なら候補数のみ報告し、手動確認コマンドを案内して停止）。
#   FANDHE_IOS_UNINSTALL_AFTER    既定: 空（起動確認後もアプリを残して目視確認できるようにする）。"1" の時のみ uninstall する。
#   FANDHE_IOS_DESTINATION_TIMEOUT xcodebuild -destination-timeout の秒数（既定: 120）。無線（localNetwork）接続は
#                                  DDI（Developer Disk Image）マウントに時間がかかり、15 秒では不足する（実機で確認済み）。
#   FANDHE_ITEMS_URL              既定: 空。指定時は `http_fetch` 型サンプルの取得先をビルド時に焼き込み（`fandhe-cap-http-get` の
#                                  `option_env!("FANDHE_ITEMS_URL")`）、`.app` の Info.plist に LAN 限定の ATS 例外
#                                  （NSAllowsLocalNetworking）と NSLocalNetworkUsageDescription を差し替える。ストア提出パイプライン
#                                  （scripts/build/）はこの経路を通らない。ビルド後は unset すること。

# 使い方:
#   scripts/ios/verify-device-launch.sh                # 全フェーズを順に実行
#   scripts/ios/verify-device-launch.sh --phase <name>  # フェーズ単体実行
#     <name>: profile | build | bundle | sign | install | launch
#   scripts/ios/verify-device-launch.sh --help
#
# フェーズ間の状態受け渡し: profile フェーズが選定した .mobileprovision のパスを
# target/ios-device-launch/ 配下の状態ファイルへ書き出し、bundle フェーズがそれを読んで
# アプリバンドルへ embedded.mobileprovision として同梱する。sign フェーズは
# embedded.mobileprovision（bundle 済みの .app 内）から entitlements を抽出するため、
# profile フェーズの選定結果を再解決する必要がない（build-simulator-app.sh と同じ
# 「決定的パス経由でフェーズを疎結合にする」設計）。
set -euo pipefail

unset CDPATH

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P)"
repo_root="$(cd -- "${script_dir}/../.." >/dev/null 2>&1 && pwd -P)"

log() {
  echo "[verify-device-launch] $*" >&2
}

fail() {
  echo "[verify-device-launch] エラー: $*" >&2
  exit 1
}

# UDID・SHA1 等の識別子は末尾数桁のみを表示する（security.md 準拠）。
mask_tail() {
  local value="$1"
  local len="${#value}"
  if [[ "${len}" -le 4 ]]; then
    printf '****\n'
  else
    printf '...%s\n' "${value: -4}"
  fi
}

# --- フェーズ 0: 環境検査（macOS 限定） -------------------------------------
if [[ "$(uname -s)" != "Darwin" ]]; then
  fail "本スクリプトは macOS 上でのみ実行できます（Xcode ツールチェーン・xcrun devicectl 必須）。
  手順:
  1. macOS + Xcode 環境で本スクリプトを実行する
  2. 無料 Apple ID で Xcode にサインインしておく（Xcode > Settings > Accounts）
  3. iPhone を USB/Wi-Fi で接続し、端末を信頼済みにする
  4. bash scripts/ios/verify-device-launch.sh を再実行する"
fi

for tool in xcrun cargo rustup security xcodebuild python3; do
  command -v "${tool}" >/dev/null 2>&1 || fail "${tool} が見つかりません（Xcode Command Line Tools・Rust ツールチェーン導入を確認してください）。"
done
[[ -x /usr/libexec/PlistBuddy ]] || fail "/usr/libexec/PlistBuddy が見つかりません（macOS 標準搭載のはずです）。"

devicectl_help="$(xcrun devicectl device install app --help 2>&1 || true)"
printf '%s\n' "${devicectl_help}" | grep -q -- "--device" \
  || fail "xcrun devicectl が利用できません（Xcode 15 以上が必要です）。Xcode のバージョンを確認してください。"

out_dir="${repo_root}/target/ios-device-launch"
mkdir -p "${out_dir}"

app_name="FandheIosApp"
bundle_id="${FANDHE_IOS_BUNDLE_ID:-com.fandhe.iosapp}"
# 英数・ハイフンのラベルをドットでつないだ形だけを受ける（xcodebuild の設定値・plist へ渡すため。A03）。
bundle_id_re='^[A-Za-z0-9][A-Za-z0-9-]*(\.[A-Za-z0-9][A-Za-z0-9-]*)+$'
[[ "${bundle_id}" =~ ${bundle_id_re} ]] \
  || fail "FANDHE_IOS_BUNDLE_ID の形式が不正です（英数・ハイフンのラベルをドットでつないだ形。例: dev.example.fandhe）。"
fandhe_target="aarch64-apple-ios"
fandhe_bin_name="fandhe-gallery-desktop"
# Info.plist・entitlements は機能 crate の宣言とアプリ設定から生成する（project.yml の FandheIosApp も
# 生成した entitlements を指す）。バンドルへの配置は scripts/ios/stage-info-plist.sh。
"${repo_root}/scripts/build/gen-gallery.sh" || fail "cargo fandhe gen に失敗しました"

app_dir="${out_dir}/${app_name}.app"
profile_state_file="${out_dir}/resolved-provisioning-profile-path"

# --- デバイス UDID 解決 ------------------------------------------------------
# 戻り値は CoreDevice の識別子（devicectl の identifier）。devicectl にはこの値を渡す。
# xcodebuild -destination と ProvisionedDevices の照合は UDID（resolve_device_hardware_udid）で行う。
# 候補の条件と指定値の照合は scripts/ios/lib/devicectl-devices.py（シミュレーターは除く）。
# 指定値は Finder・Xcode の UDID（hardwareProperties.udid）でも identifier でもよく、どちらも identifier へ引き直す。
# A03 対策: 指定値は形を検査してから python3 へ渡す。値・個体名はログへ出さない（機種名と末尾 4 桁だけ）。
resolve_device_udid() {
  local override="${FANDHE_IOS_DEVICE_UDID:-}"
  if [[ -n "${override}" && ! "${override}" =~ ^[0-9A-Fa-f-]{8,64}$ ]]; then
    fail "FANDHE_IOS_DEVICE_UDID の形式が不正です（16 進数とハイフンのみ。Finder・Xcode の UDID か、
  xcrun devicectl list devices の Identifier を指定してください）。"
  fi

  local json_file
  json_file="$(mktemp)"
  if ! xcrun devicectl list devices --json-output "${json_file}" >/dev/null 2>&1; then
    rm -f "${json_file}"
    fail "xcrun devicectl list devices に失敗しました。実機接続・端末の信頼済み状態を確認してください（人間担当手順）。"
  fi

  local sorted
  sorted="$(python3 "${script_dir}/lib/devicectl-devices.py" "${json_file}" "${override}" 2>/dev/null || true)"
  rm -f "${json_file}"

  if [[ -z "${sorted}" ]]; then
    if [[ -n "${override}" ]]; then
      fail "FANDHE_IOS_DEVICE_UDID に当たる接続中の iOS 実機が見つかりません（シミュレーターは対象外）。
  値と、USB/Wi-Fi 接続・端末の信頼済み状態を確認してください（人間担当手順）。"
    fi
    fail "接続中の iOS 実機が見つかりません（シミュレーターは対象外）。USB/Wi-Fi 接続・端末の信頼済み状態を確認してください（人間担当手順）。"
  fi

  local count
  count="$(printf '%s\n' "${sorted}" | grep -c . || true)"
  if [[ "${count}" -gt 1 ]]; then
    log "複数の利用可能な iOS 実機が見つかりました。FANDHE_IOS_DEVICE_UDID で対象を指定してください
  （Finder・Xcode の UDID でも、devicectl の Identifier でもよい）。候補（機種名のみ表示。個体名は出力しません）:"
    while IFS=$'\t' read -r _priority _identifier udid model; do
      log "  - ${model}（UDID 末尾: $(mask_tail "${udid}")）"
    done <<<"${sorted}"
    exit 1
  fi

  printf '%s\n' "${sorted}" | cut -f2
}

# codesign 用の署名 ID（SHA1）集合に対応する証明書の development team（Team ID）を集める
# （resolve_development_team 専用ヘルパー）。`security find-identity -v -p codesigning` の CN 末尾の括弧書き
# （"(<証明書 ID>)"）は証明書 ID であって Team ID ではないため使わない（誤採用すると後続のプロファイル検証が
# team-mismatch で必ず失敗する）。Team ID は証明書 subject の OU にあるため、`security find-certificate -a -Z -p`
# で全証明書の SHA-1 hash + PEM を取得し、対象 SHA1 に一致する PEM だけを `openssl x509 -noout -subject` に
# 通して OU を抜き出す。証明書名での部分一致検索（find-certificate -c "<name>"）は同名証明書で別証明書を拾うため
# 使わない。値（Team ID・証明書内容）はログへ出力しない。
resolve_team_ids_for_sha1s() {
  local target_sha1s_file="$1"
  local certs_file
  certs_file="$(mktemp)"
  security find-certificate -a -Z -p >"${certs_file}" 2>/dev/null || true

  python3 - "${certs_file}" "${target_sha1s_file}" <<'PYEOF' 2>/dev/null || true
import re
import subprocess
import sys

certs_path, targets_path = sys.argv[1], sys.argv[2]

with open(targets_path) as f:
    targets = {line.strip().upper() for line in f if line.strip()}

with open(certs_path) as f:
    text = f.read()

team_ids = set()
for block in re.split(r"(?=SHA-1 hash: )", text):
    m = re.match(r"SHA-1 hash: ([0-9A-Fa-f]{40})", block)
    if not m or m.group(1).upper() not in targets:
        continue
    cert_m = re.search(
        r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", block, re.S
    )
    if not cert_m:
        continue
    result = subprocess.run(
        ["openssl", "x509", "-noout", "-subject", "-nameopt", "sep_multiline"],
        input=cert_m.group(0),
        capture_output=True,
        text=True,
    )
    for line in result.stdout.splitlines():
        line = line.strip()
        if line.startswith("OU="):
            team_ids.add(line[len("OU=") :])

for team_id in sorted(team_ids):
    print(team_id)
PYEOF

  rm -f "${certs_file}"
}

# --- development team（Team ID）解決 -----------------------------------------
# FANDHE_DEVELOPMENT_TEAM が注入されていればそれを使う（project.yml には書かず環境変数からのみ注入する方針）。
# 未指定時は `security find-identity -v -p codesigning` の有効な署名 ID（SHA1）を集め、
# resolve_team_ids_for_sha1s で証明書 subject の OU から Team ID を求め、一意に決まる場合のみ採用する。
# 値そのものはログへ出力しない。
resolve_development_team() {
  local override="${FANDHE_DEVELOPMENT_TEAM:-}"
  if [[ -n "${override}" ]]; then
    printf '%s\n' "${override}"
    return 0
  fi

  local find_identity_output
  find_identity_output="$(security find-identity -v -p codesigning 2>/dev/null || true)"
  local identity_sha1s
  identity_sha1s="$(printf '%s\n' "${find_identity_output}" | grep -oE '[0-9A-Fa-f]{40}' | tr '[:lower:]' '[:upper:]' | sort -u || true)"

  if [[ -z "${identity_sha1s}" ]]; then
    fail "codesign 用の証明書が見つからず、development team を自動解決できませんでした。
  Xcode に無料 Apple ID がサインインされているか確認するか、
  FANDHE_DEVELOPMENT_TEAM を明示指定してください。"
  fi

  local sha1s_file
  sha1s_file="$(mktemp)"
  printf '%s\n' "${identity_sha1s}" >"${sha1s_file}"
  local team_ids
  team_ids="$(resolve_team_ids_for_sha1s "${sha1s_file}")"
  rm -f "${sha1s_file}"

  local count
  count="$(printf '%s\n' "${team_ids}" | grep -c . || true)"
  if [[ "${count}" -eq 0 ]]; then
    fail "codesign 用の証明書から development team（証明書 subject の OU）を取得できませんでした。
  FANDHE_DEVELOPMENT_TEAM を明示指定してください。"
  fi
  if [[ "${count}" -gt 1 ]]; then
    fail "development team の候補が ${count} 件あるため一意に決まりません。
  FANDHE_DEVELOPMENT_TEAM を明示指定してください。候補の確認は
  \`security find-identity -v -p codesigning\` と \`security find-certificate -a -Z -p\`
  の証明書 subject（OU）で行えます。"
  fi

  printf '%s\n' "${team_ids}"
}

# --- 端末 OS バージョン解決（DDI 不整合の事前情報用） -------------------------
# 受け取る udid（CoreDevice 識別子）で `xcrun devicectl device info details --device <udid>` を直接呼ぶ。
# JSON 出力（--json-output のみが公式にサポートされたスクリプト用インターフェース）から osVersionNumber を再帰的に
# 探して返す。取得に失敗しても致命的にせず空文字を返す（DDI マウント失敗時のガイダンス表示を補強する
# best-effort 情報のため）。
resolve_device_os_version() {
  local udid="$1"
  local json_file
  json_file="$(mktemp)"
  if ! xcrun devicectl device info details --device "${udid}" --json-output "${json_file}" >/dev/null 2>&1; then
    rm -f "${json_file}"
    return 0
  fi
  python3 - "${json_file}" <<'PYEOF' 2>/dev/null
import json
import sys


def find(obj, key):
    if isinstance(obj, dict):
        if key in obj:
            return obj[key]
        for value in obj.values():
            found = find(value, key)
            if found is not None:
                return found
    elif isinstance(obj, list):
        for item in obj:
            found = find(item, key)
            if found is not None:
                return found
    return None


with open(sys.argv[1]) as f:
    data = json.load(f)

version = find(data, "osVersionNumber")
if version is not None:
    print(version)
PYEOF
  rm -f "${json_file}"
}

# --- 端末の接続形態解決（無線 vs USB。DDI マウント失敗時のガイダンス用） ---------
# 受け取る udid は resolve_device_udid が返す CoreDevice 識別子（トップレベル "identifier"）。
# `xcrun devicectl list devices --json-output` の各要素をトップレベル "identifier" で引き当て、
# connectionProperties.transportType（"localNetwork" | "wired" 等）を返す。hardwareProperties.udid とは別物で、
# 比較すると常に不一致になる。取得失敗時は空文字を返し best-effort に留める（resolve_device_os_version と同方針）。
resolve_device_transport_type() {
  local udid="$1"
  local json_file
  json_file="$(mktemp)"
  if ! xcrun devicectl list devices --json-output "${json_file}" >/dev/null 2>&1; then
    rm -f "${json_file}"
    return 0
  fi
  python3 - "${json_file}" "${udid}" <<'PYEOF' 2>/dev/null
import json
import sys

with open(sys.argv[1]) as f:
    data = json.load(f)
target_udid = sys.argv[2]

for device in data.get("result", {}).get("devices", []):
    if device.get("identifier") == target_udid:
        transport = device.get("connectionProperties", {}).get("transportType")
        if transport:
            print(transport)
        break
PYEOF
  rm -f "${json_file}"
}

# --- 実機のハードウェア UDID 解決（ProvisionedDevices 照合用） -----------------
# 受け取る coredevice_udid は resolve_device_udid と同じ CoreDevice 識別子（トップレベル "identifier"）。
# `xcrun devicectl list devices --json-output` の各要素を "identifier" で引き当て、.mobileprovision の
# ProvisionedDevices に入る「ハードウェア UDID」（hardwareProperties.udid、xcodebuild が使う値）を返す。
# 取得失敗時は呼び出し元が fail する（プロファイル選定の必須条件のため best-effort にはしない）。
resolve_device_hardware_udid() {
  local coredevice_udid="$1"
  local json_file
  json_file="$(mktemp)"
  if ! xcrun devicectl list devices --json-output "${json_file}" >/dev/null 2>&1; then
    rm -f "${json_file}"
    return 1
  fi
  local hw_udid
  hw_udid="$(python3 - "${json_file}" "${coredevice_udid}" <<'PYEOF' 2>/dev/null
import json
import sys

with open(sys.argv[1]) as f:
    data = json.load(f)
target = sys.argv[2]

for device in data.get("result", {}).get("devices", []):
    if device.get("identifier") == target:
        udid = device.get("hardwareProperties", {}).get("udid")
        if udid:
            print(udid)
        break
PYEOF
  )"
  rm -f "${json_file}"
  [[ -n "${hw_udid}" ]] || return 1
  printf '%s\n' "${hw_udid}"
}

# xcodebuild のビルドログ（target/ios-device-launch/xcodebuild-profile.log へ保存する）は、保存する時点でマスクを通す。
# scripts/apple/verify-visionos-device-launch.sh の mask_secrets は stderr 表示時のみマスクするのに対し、本スクリプトは
# ファイル本体を確実にマスク済みにする（ログを人間が Issue・PR に共有する運用のため、security.md
# 「ログ・エラーメッセージにシークレットを出力しない」を保存物にも適用する）。
# 渡された各値（Team ID・CoreDevice UDID・ハードウェア UDID・署名 ID・プロファイルパス等）をリテラル置換した上で、
# UUID 形式トークン・`DEVELOPMENT_TEAM = <値>` 形式のビルド設定行・`Signing Identity` 行（証明書の氏名・メール
# アドレスを含み得る）・40 桁の 16 進（証明書 SHA1）・$HOME（ユーザー固有パス）も汎用パターンで捕捉する。
#
# 【注意】このマスクは既知パターンの伏せ字化に留まり、完全性を保証しない（プロビジョニングプロファイル名等、
# 想定外の形式で氏名・識別情報が漏れる余地は残る）。ログを Issue・PR へ共有する前に必ず内容を目視確認すること。
mask_secrets() {
  local input
  input="$(cat)"
  local value
  for value in "$@" "${HOME}"; do
    if [[ -n "${value}" ]]; then
      # value 未クォートだとパターン置換（${var//pattern/repl}）の pattern 側がグロブとして解釈される
      # （例: value に "*" を含むと意図せず広く一致する）。クォートしてリテラル置換に固定する。
      input="${input//"${value}"/<REDACTED>}"
    fi
  done
  printf '%s\n' "${input}" \
    | sed -E 's/[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}/<REDACTED-UDID>/g' \
    | sed -E 's/(DEVELOPMENT_TEAM[[:space:]]*[:=][[:space:]]*)[A-Za-z0-9]+/\1<REDACTED-TEAM>/g' \
    | sed -E 's/(Signing Identity[[:space:]]*[:=]?[[:space:]]*).*/\1<REDACTED-IDENTITY>/g' \
    | sed -E 's/[0-9A-Fa-f]{40}/<REDACTED-SHA1>/g'
}

# --- プロビジョニングプロファイルの検証・選定（共通処理） --------------------
# 自動選定（select）と明示指定（check、FANDHE_IOS_PROVISIONING_PROFILE の 1 件）を同じ 4 条件（bundle id・
# development team・対象実機・有効期限）で検証する。判定と出力の契約は scripts/ios/lib/provisioning_profile.py。
select_or_check_profile() {
  python3 "${script_dir}/lib/provisioning_profile.py" "$@"
}

# --- フェーズ 1: profile ------------------------------------------------------
# プロビジョニングプロファイルを確保する。FANDHE_IOS_PROVISIONING_PROFILE 指定時はそれを使う
# （select_or_check_profile の check モードで 4 条件を検証）。未指定時は project.yml の FandheIosApp
# ホストターゲットを `-allowProvisioningUpdates` でビルドさせて Personal Team 向けに自動生成させ、保存先
# ディレクトリから 4 条件（bundle id・development team・対象実機・有効期限。select モード）を満たす候補中、
# 完全一致をワイルドカードより先に、同じ種類なら有効期限が最も新しいものを選ぶ。候補が複数あっても
# 決定的に絞るため、追加の曖昧性検査は行わない。
phase_profile() {
  local explicit="${FANDHE_IOS_PROVISIONING_PROFILE:-}"
  if [[ -n "${explicit}" ]]; then
    [[ -f "${explicit}" ]] || fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたファイルが見つかりません（値はログへ出力しません）。"

    # 検証を迂回する手段は用意しない（fail-closed）。自動選定経路と同じ 4 条件を検証するため、
    # 明示指定経路でも Team ID・対象実機のハードウェア UDID を先に解決する。
    local device_udid team_id hardware_udid
    device_udid="$(resolve_device_udid)"
    team_id="$(resolve_development_team)"
    hardware_udid="$(resolve_device_hardware_udid "${device_udid}")" \
      || fail "対象実機のハードウェア UDID を解決できませんでした（xcrun devicectl list
  devices --json-output の hardwareProperties.udid）。実機接続・信頼済み状態を
  確認してください。"

    local check_output
    if ! check_output="$(select_or_check_profile check "${explicit}" "${bundle_id}" "${team_id}" "${hardware_udid}")"; then
      case "${check_output}" in
        REASON:no-bundle-match)
          fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたプロファイルは bundle id
  ${bundle_id} に一致しません（読み取り不能な場合も含みます。パスの値はログへ
  出力しません）。誤ったファイルを指定していないか確認するか、正しい bundle id
  向けのプロファイルを Xcode で生成し直してください。"
          ;;
        REASON:team-mismatch)
          fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたプロファイルは
  development team（値はログへ出力しません）と一致しません。対象 Team の
  プロファイルを Xcode で生成し直すか、FANDHE_DEVELOPMENT_TEAM が正しいか
  確認してください。"
          ;;
        REASON:device-not-provisioned)
          fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたプロファイルの
  ProvisionedDevices に対象実機（UDID 末尾: $(mask_tail "${hardware_udid}")）が
  含まれていません。Xcode の自動プロビジョニングで端末を登録してから
  プロファイルを生成し直してください。"
          ;;
        REASON:expired)
          fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたプロファイルは有効期限
  切れです。Xcode で再生成してから再実行してください。"
          ;;
        *)
          fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたプロファイルの検証に
  失敗しました（想定外の出力: ${check_output}）。"
          ;;
      esac
    fi

    printf '%s' "${explicit}" > "${profile_state_file}"
    log "FANDHE_IOS_PROVISIONING_PROFILE 指定によりプロファイルを確定しました（bundle id・
  development team・対象実機・有効期限を検証済み）。"
    return 0
  fi

  local project_yml="${repo_root}/platforms/apple/project.yml"
  [[ -f "${project_yml}" ]] || fail "platforms/apple/project.yml が見つかりません。"
  grep -qE '^[[:space:]]*FandheIosApp:[[:space:]]*$' "${project_yml}" \
    || fail "platforms/apple/project.yml に iOS ホストターゲット FandheIosApp が
  定義されていません（bundle id ${bundle_id}、CODE_SIGN_STYLE: Automatic）。
  通常は本リポジトリに追加済みのはずです。取得したチェックアウトが古い・
  ローカルで誤って削除した等の場合は、最新の main を取得し直してください。"

  command -v xcodegen >/dev/null 2>&1 || fail "xcodegen が見つかりません。導入手順（自動インストールは行いません — ci.md 準拠）: brew install xcodegen"

  local apple_dir="${repo_root}/platforms/apple"
  local xcodeproj_path="${apple_dir}/Fandhe.xcodeproj"
  # project.yml が SSOT のため、.xcodeproj が未生成・project.yml より古い・FandheIosApp scheme が含まれていない
  # のいずれかなら再生成する。xcodegen generate は冪等（generate-xcodeproj.sh 冒頭コメント参照）なので
  # 都度実行のコストは小さく、無条件の毎回再生成より軽い判定に留める。
  local needs_regen=0
  if [[ ! -d "${xcodeproj_path}" ]]; then
    needs_regen=1
  elif [[ "${project_yml}" -nt "${xcodeproj_path}" ]]; then
    log "project.yml が Fandhe.xcodeproj より新しいため再生成します。"
    needs_regen=1
  else
    # `xcodebuild -list ... | grep -q` はパイプ直結にすると、grep が一致時点で読み取りを
    # 打ち切った際に producer 側の xcodebuild が SIGPIPE で非 0 終了し、set -o pipefail の
    # 下で「scheme が存在するのに未検出」と誤判定し得る。出力をいったん変数へ受けてから
    # here-string で grep することで producer を SIGPIPE から切り離す。
    local scheme_list
    scheme_list="$(xcodebuild -list -project "${xcodeproj_path}" 2>/dev/null || true)"
    if ! grep -qx '[[:space:]]*FandheIosApp' <<<"${scheme_list}"; then
      log "既存の Fandhe.xcodeproj に FandheIosApp scheme が見つからないため再生成します。"
      needs_regen=1
    fi
  fi
  if [[ "${needs_regen}" -eq 1 ]]; then
    log "scripts/apple/generate-xcodeproj.sh を実行して Fandhe.xcodeproj を（再）生成します。"
    bash "${script_dir}/../apple/generate-xcodeproj.sh" 1>&2
  fi
  [[ -d "${xcodeproj_path}" ]] || fail "Fandhe.xcodeproj の生成に失敗しました: ${xcodeproj_path}"

  local device_udid
  device_udid="$(resolve_device_udid)"
  log "実機（UDID 末尾: $(mask_tail "${device_udid}")）向けに FandheIosApp をビルドし、Personal Team のプロビジョニングプロファイルを自動生成させます。"

  # DEVELOPMENT_TEAM は project.yml へ書かず環境変数からのみ注入する（verify-device-launch-watchos.sh・
  # verify-visionos-device-launch.sh と同方針）。CODE_SIGN_STYLE: Automatic でも DEVELOPMENT_TEAM 自体は必須のため、
  # 未指定時は codesign 用証明書から自動解決する（resolve_development_team 参照）。
  local team_id
  team_id="$(resolve_development_team)"
  log "development team を解決しました（値はログへ出力しません）。"

  # .mobileprovision の ProvisionedDevices と照合するためのハードウェア UDID
  # （resolve_device_udid が返す CoreDevice 識別子とは別物。上記
  # resolve_device_hardware_udid 参照）。
  local hardware_udid
  hardware_udid="$(resolve_device_hardware_udid "${device_udid}")" \
    || fail "対象実機のハードウェア UDID を解決できませんでした（xcrun devicectl list
  devices --json-output の hardwareProperties.udid）。実機接続・信頼済み状態を
  確認してください。"
  log "実機のハードウェア UDID を解決しました（値はログへ出力しません）。"

  # xcodebuild は既定 60 秒 destination を待ち、DDI（Developer Disk Image）がマウントできない場合も
  # 「タイムアウトした」としか表示せず原因が読み取りにくい。-destination-timeout で早めに失敗させ、
  # 下記のログ検査で原因を補足する。既定 120 秒: 無線（localNetwork）接続では DDI マウントに時間がかかり、
  # 15 秒では不足・120 秒で成功することを実機で確認済み。
  local destination_timeout="${FANDHE_IOS_DESTINATION_TIMEOUT:-120}"
  local -a xcodebuild_args=(
    -allowProvisioningUpdates
    -project "${xcodeproj_path}"
    -scheme "FandheIosApp"
    -destination "platform=iOS,id=${hardware_udid}"
    -destination-timeout "${destination_timeout}"
    "DEVELOPMENT_TEAM=${team_id}"
    "PRODUCT_BUNDLE_IDENTIFIER=${bundle_id}"
    build
  )

  # DDI 不整合（Xcode 同梱 DDI が端末 iOS より古い）の事前情報として、Xcode ビルド番号・端末 OS バージョン・
  # 接続形態（無線 vs USB）を表示する。バージョン比較による事前ブロックは行わない（新しい Xcode が新 OS に対応済みの
  # ケースを誤って弾かないため。失敗時のガイダンス強化が目的）。無線（localNetwork）接続は DDI マウントが
  # 遅延・失敗しやすい（実測の主因）ため、ビルド前に警告を出す。
  local xcode_build_version device_os_version device_transport_type
  xcode_build_version="$(xcodebuild -version 2>/dev/null | awk '/Build version/{print $NF}')"
  device_os_version="$(resolve_device_os_version "${device_udid}")"
  device_transport_type="$(resolve_device_transport_type "${device_udid}")"
  log "Xcode ビルド番号: ${xcode_build_version:-不明} / 端末 OS バージョン: ${device_os_version:-不明} / 接続形態: ${device_transport_type:-不明}"
  if [[ "${device_transport_type}" == "localNetwork" ]]; then
    log "端末が無線（localNetwork）接続です。DDI（Developer Disk Image）のマウントに
  時間がかかる・失敗しやすいため、可能であれば USB 直結で再試行してください。"
  fi

  log "xcodebuild -allowProvisioningUpdates -scheme FandheIosApp -destination 'platform=iOS,id=<UDID>' -destination-timeout ${destination_timeout} PRODUCT_BUNDLE_IDENTIFIER=${bundle_id} build"
  local build_log="${out_dir}/xcodebuild-profile.log"
  # スクリプト冒頭の `set -euo pipefail` により、パイプの終了ステータスは
  # 右端から見て最初の非 0（＝ xcodebuild の失敗）になる（mask_secrets は常に 0 で
  # 終了するため PIPESTATUS の個別参照は不要）。ログファイルはマスク済みの内容のみを
  # 書き込む（未加工の出力を一切ディスクへ残さない）。
  if ! xcodebuild "${xcodebuild_args[@]}" 2>&1 \
    | mask_secrets "${team_id}" "${device_udid}" "${hardware_udid}" "${FANDHE_IOS_CODESIGN_IDENTITY:-}" >"${build_log}"; then
    tail -n 60 "${build_log}" >&2
    if grep -qi "developer disk image could not be mounted\|Timed out waiting for all destinations" "${build_log}"; then
      log "DDI（Developer Disk Image）のマウントに失敗した可能性があります。主な原因:
  1. 端末が無線（localNetwork）接続の場合、DDI マウントに時間がかかり失敗しやすい
     ため、USB 直結を試してください（接続形態: ${device_transport_type:-不明}）。
  2. -destination-timeout（現在 ${destination_timeout} 秒）が不足している可能性があり
     ます。FANDHE_IOS_DESTINATION_TIMEOUT でさらに延ばして再試行してください。
  3. （副次的な可能性）Xcode ビルド番号（${xcode_build_version:-不明}）が端末の OS
     バージョン（${device_os_version:-不明}）に対応していない場合があります。"
    fi
    if grep -qi "No Account for Team" "${build_log}"; then
      log "署名証明書から選んだ Team のアカウントが Xcode にありません。Xcode にサインインした
  Team を FANDHE_DEVELOPMENT_TEAM で指定してください。"
    fi
    if grep -qi "No profiles for\|cannot be registered" "${build_log}"; then
      log "bundle id ${bundle_id} の App ID をこの Team で取れない可能性があります（ほかのチームが
  登録済みなど）。FANDHE_IOS_BUNDLE_ID にほかと重ならない値を指定してください。"
    fi
    fail "xcodebuild によるプロファイル自動生成に失敗しました（詳細ログ: ${build_log}）。Xcode に
  無料 Apple ID がサインインされているか（Xcode > Settings > Accounts）、端末が信頼済みかを
  確認してください。ログファイルは DEVELOPMENT_TEAM・UDID・Signing Identity・証明書 SHA1 等
  主要な署名情報はマスク済みですが、マスクの完全性は保証していません（想定外の形式で
  証明書の氏名・プロファイル名等が残る可能性があります）。Issue・PR へ共有する前に
  必ず内容を目視確認してください。"
  fi

  # Xcode 16 以降、プロビジョニングプロファイルの保存先は ~/Library/Developer/Xcode/UserData/Provisioning Profiles/
  # （新パス）に変わった。ただし Xcode の更新・切り戻しや複数バージョン併用で、旧パス
  # （~/Library/MobileDevice/Provisioning Profiles）にのみ有効なプロファイルが残る環境もあるため、
  # 存在する方だけに絞らず両方を探索対象にする。
  local profiles_dir_new="${HOME}/Library/Developer/Xcode/UserData/Provisioning Profiles"
  local profiles_dir_legacy="${HOME}/Library/MobileDevice/Provisioning Profiles"
  local -a profiles_dirs=()
  [[ -d "${profiles_dir_new}" ]] && profiles_dirs+=("${profiles_dir_new}")
  [[ -d "${profiles_dir_legacy}" ]] && profiles_dirs+=("${profiles_dir_legacy}")
  if [[ "${#profiles_dirs[@]}" -eq 0 ]]; then
    fail "プロビジョニングプロファイルディレクトリが見つかりません:
  ${profiles_dir_new}
  ${profiles_dir_legacy}"
  fi
  log "プロビジョニングプロファイルの探索先（${#profiles_dirs[@]} 件）:"
  local dir
  for dir in "${profiles_dirs[@]}"; do
    log "  - ${dir}"
  done

  # bundle id・development team・対象実機（ProvisionedDevices）が一致し、かつ有効期限内のプロファイルを選ぶ。
  # 判定条件は select_or_check_profile()（上部共通処理）に集約し、明示指定経路（mode=check）とロジックを共有する。
  # `security cms -D` による復号と有効期限比較は plistlib（<date> を素の datetime として解釈できる）に任せ、
  # PlistBuddy の日時書式パースの脆さを避ける。同一 bundle id のプロファイルが複数 Team・複数端末向けに同居し得る
  # ため（実機検証で確認済み）、Team・端末不一致のものは候補から除外する。ExpirationDate は plist 上 UTC を表す
  # naive datetime として復元されるため、比較対象の「今」も UTC 基準（datetime.now(timezone.utc) を naive 化）に
  # 揃える（ローカル時刻のまま比較すると UTC より進んだタイムゾーンで早期に期限切れと誤判定する）。
  local selection_output
  if ! selection_output="$(select_or_check_profile select "${bundle_id}" "${team_id}" "${hardware_udid}" "${profiles_dirs[@]}")"; then
    case "${selection_output}" in
      REASON:no-bundle-match)
        fail "bundle id ${bundle_id} に一致するプロビジョニングプロファイルが
  探索先（$(printf '%s ' "${profiles_dirs[@]}")）に見つかりません（自動生成に失敗した可能性があります）。"
        ;;
      REASON:team-mismatch)
        fail "bundle id ${bundle_id} に一致するプロファイルはありますが、development
  team（値はログへ出力しません）と一致するものがありません。同一マシンに複数 Team
  のプロファイルが同居している可能性があります。FANDHE_IOS_PROVISIONING_PROFILE で
  対象プロファイルを明示指定するか、Xcode で当該 Team のプロファイルを再生成して
  ください。"
        ;;
      REASON:device-not-provisioned)
        fail "bundle id・development team に一致するプロファイルはありますが、対象
  実機（UDID 末尾: $(mask_tail "${hardware_udid}")）が ProvisionedDevices に
  含まれていません。Xcode の自動プロビジョニングで端末を登録してから再実行するか、
  FANDHE_IOS_PROVISIONING_PROFILE で対象プロファイルを明示指定してください。"
        ;;
      REASON:expired)
        fail "bundle id・development team・対象実機に一致するプロファイルはあります
  が、有効期限内のものがありません。Xcode で再生成してから再実行してください。"
        ;;
      *)
        fail "bundle id ${bundle_id} に一致する有効なプロビジョニングプロファイルが
  探索先（$(printf '%s ' "${profiles_dirs[@]}")）に見つかりません（自動生成に失敗した可能性があります）。"
        ;;
    esac
  fi

  local selected="${selection_output}"
  printf '%s' "${selected}" > "${profile_state_file}"
  log "プロビジョニングプロファイルを自動選定しました（パスはログへ出力しません）。"
}

# --- フェーズ 2: build ---------------------------------------------------
# 実機向け crate ビルド。既定では計測用 feature を付けない（起動確認専用）。`FANDHE_IOS_CARGO_FEATURES` を
# 指定した場合のみ、その feature 付きでビルドする（実機フレームレート計測で `frame-metrics` を渡すため。
# 環境変数名・入力検証は scripts/ios/build-simulator-app.sh と同一の契約）。
phase_build() {
  log "rustup target add ${fandhe_target}"
  rustup target add "${fandhe_target}" >/dev/null

  # 英数・ハイフン・カンマのみを許容する（cargo の feature 名規約に合わせた
  # ホワイトリスト）。任意文字列をそのまま `--features` へ展開しない（A03 対策）。
  local cargo_features="${FANDHE_IOS_CARGO_FEATURES:-}"
  if [[ -n "${cargo_features}" ]] && [[ ! "${cargo_features}" =~ ^[A-Za-z0-9,-]+$ ]]; then
    fail "FANDHE_IOS_CARGO_FEATURES に許容されない文字が含まれています: ${cargo_features}"
  fi

  # 未指定時に空要素が `cargo build` へ渡らないよう、配列自体を分岐で組み立てる。
  local -a feature_args=()
  if [[ -n "${cargo_features}" ]]; then
    feature_args=(--features "${cargo_features}")
    log "計測用 feature を有効化します: ${cargo_features}"
  fi

  log "cargo build -p fandhe-gallery --bin ${fandhe_bin_name} --target ${fandhe_target} --profile release${cargo_features:+ --features ${cargo_features}}"
  cargo build --manifest-path "${repo_root}/Cargo.toml" -p fandhe-gallery --bin "${fandhe_bin_name}" \
    --target "${fandhe_target}" --profile release "${feature_args[@]+"${feature_args[@]}"}"

  local built_binary="${repo_root}/target/${fandhe_target}/release/${fandhe_bin_name}"
  [[ -f "${built_binary}" ]] || fail "ビルド成果物が見つかりません: ${built_binary}"
}

# --- フェーズ 3: bundle ----------------------------------------------------
# .app を組み立てる（バイナリ + Info.plist + embedded.mobileprovision）。
# プロファイルは profile フェーズが検証済みで書き出した状態ファイル（profile_state_file）からのみ読む。
# FANDHE_IOS_PROVISIONING_PROFILE をここで直接参照すると、`--phase bundle` 単体実行時に select_or_check_profile の
# 4 条件検証を通らず未検証のプロファイルを採用できてしまうため、「検証を通った状態ファイル経由でのみ次フェーズへ
# 進む」疎結合契約（本ファイル冒頭コメント参照）を検証契約としても適用する。FANDHE_IOS_PROVISIONING_PROFILE を
# 使うなら `--phase profile` を先に実行して状態ファイルへ検証済みパスを確定させる。
#
# 状態ファイルは検証時点のパス 1 行のみで、対象実機・Team・検証日時とは結び付いていない（ディスク上に増える
# 識別子を避けるため UDID・Team ID は平文で永続化しない）。profile フェーズ後に対象実機・Team・有効期限が
# 変わっても検知できないため、bundle フェーズの冒頭で現在の team / hardware_udid により select_or_check_profile
# check を再実行し、状態ファイルの内容が今も有効か確認してから採用する。
phase_bundle() {
  local built_binary="${repo_root}/target/${fandhe_target}/release/${fandhe_bin_name}"
  [[ -f "${built_binary}" ]] || fail "ビルド成果物が見つかりません: ${built_binary}（先に build フェーズを実行してください）"

  [[ -f "${profile_state_file}" ]] || fail "プロビジョニングプロファイルが未解決です（先に profile フェーズを実行してください。
  FANDHE_IOS_PROVISIONING_PROFILE を使う場合も --phase profile を先に実行し、
  4 条件検証を通した状態ファイルを確定させる必要があります）。"
  local profile_path
  profile_path="$(cat "${profile_state_file}")"
  [[ -f "${profile_path}" ]] || fail "プロビジョニングプロファイルが見つかりません（値はログへ出力しません）。"

  local device_udid team_id hardware_udid
  device_udid="$(resolve_device_udid)"
  team_id="$(resolve_development_team)"
  hardware_udid="$(resolve_device_hardware_udid "${device_udid}")" \
    || fail "対象実機のハードウェア UDID を解決できませんでした（xcrun devicectl list
  devices --json-output の hardwareProperties.udid）。実機接続・信頼済み状態を
  確認してください。"

  local recheck_output
  if ! recheck_output="$(select_or_check_profile check "${profile_path}" "${bundle_id}" "${team_id}" "${hardware_udid}")"; then
    fail "profile フェーズで検証したプロビジョニングプロファイルが、現在の対象実機・
  development team に対して無効になっています（理由: ${recheck_output#REASON:}）。
  対象実機・Team を変更していないか、プロファイルの有効期限が切れていないかを
  確認したうえで、--phase profile を再実行してください。"
  fi

  log "アプリバンドル組み立て: ${app_dir}"
  rm -rf "${app_dir}"
  mkdir -p "${app_dir}"
  cp "${built_binary}" "${app_dir}/${app_name}"
  "${repo_root}/scripts/ios/stage-info-plist.sh" "${app_dir}" "${app_name}" \
    || fail "Info.plist の配置に失敗しました"
  # gen の Info.plist は Cargo.toml の bundle id を持つ。プロファイルの App ID と揃える。
  plutil -replace CFBundleIdentifier -string "${bundle_id}" "${app_dir}/Info.plist" \
    || fail "Info.plist の CFBundleIdentifier の差し替えに失敗しました。"

  # FANDHE_ITEMS_URL 指定時のみ、LAN 限定の ATS 例外を .app 側の Info.plist へ追加する（リポジトリの plist
  # ファイル自体は変更しない）。`fandhe-cap-http-get` の `driver.rs` の FANDHE_ITEMS_URL 形式検証
  # （http://<host>...、ビルド時 assert）に加えて、ここでも許容文字のホワイトリストで弾く（A03 対策、
  # FANDHE_IOS_CARGO_FEATURES の検査に倣う）。値をログへ出す場合はホスト部をマスクする（security.md ログ方針）。
  local items_url="${FANDHE_ITEMS_URL:-}"
  if [[ -n "${items_url}" ]]; then
    # 正規表現は変数に置く（`[[ =~ ]]` に直書きすると角括弧の扱いが意図とずれる）。
    # IPv6 の角括弧表記は fandhe-device 側でも許可対象外のため受け付けない。
    local items_url_re='^http://[A-Za-z0-9][A-Za-z0-9.:-]*(/[A-Za-z0-9._/-]*)?$'
    if [[ ! "${items_url}" =~ ${items_url_re} ]]; then
      fail "FANDHE_ITEMS_URL に許容されない形式が含まれています（値はログへ出力しません）。"
    fi
    log "FANDHE_ITEMS_URL 指定を検出しました。LAN 限定の ATS 例外を Info.plist へ追加します。"
    # リポジトリ側 plist に同キーがあるため `-replace`（`-insert` は既存キーで失敗する）。
    plutil -replace NSAppTransportSecurity -xml \
      '<dict><key>NSAllowsLocalNetworking</key><true/></dict>' \
      "${app_dir}/Info.plist" \
      || fail "Info.plist への NSAppTransportSecurity 差し替えに失敗しました。"
    # 同じくリポジトリ側 plist にあるキーのため `-replace`。
    plutil -replace NSLocalNetworkUsageDescription -string \
      '型サンプル「HTTP 取得」の実機確認で Mac 上のダミー API へ接続します' \
      "${app_dir}/Info.plist" \
      || fail "Info.plist への NSLocalNetworkUsageDescription 差し替えに失敗しました。"
  fi

  cp "${profile_path}" "${app_dir}/embedded.mobileprovision"
  log "バンドル組み立て OK: ${app_dir}"
}

# sign フェーズが作る一時 plist の後始末。trap へはこの関数名だけを登録し、
# パスをコマンド文字列として展開しない（インジェクション経路を作らないため）。
# 対象パスは phase_sign が sign_entitlements_plist / sign_embedded_profile_plist へ
# 設定する（local にすると関数を抜けた時点で参照できなくなるためグローバル）。
sign_entitlements_plist=""
sign_embedded_profile_plist=""
cleanup_sign_artifacts() {
  rm -f -- "${sign_entitlements_plist}" "${sign_embedded_profile_plist}"
}

# --- フェーズ 4: sign ------------------------------------------------------
# embedded.mobileprovision（bundle フェーズで同梱済み）から entitlements を抽出し、
# 実署名する（measure-cold-start.sh フェーズ 3 と同じ手順）。
phase_sign() {
  [[ -d "${app_dir}" ]] || fail "アプリバンドルが見つかりません: ${app_dir}（先に bundle フェーズを実行してください）"
  local embedded_profile="${app_dir}/embedded.mobileprovision"
  [[ -f "${embedded_profile}" ]] || fail "embedded.mobileprovision が見つかりません（先に bundle フェーズを実行してください）。"

  local identity="${FANDHE_IOS_CODESIGN_IDENTITY:-}"
  if [[ -z "${identity}" ]]; then
    identity="$(resolve_codesign_identity "${embedded_profile}")"
  else
    # 明示指定された署名 ID も、embedded profile の DeveloperCertificates に含まれるかを検証する
    # （未検証のまま通すと自動解決経路と同型の迂回になる。resolve_codesign_identity と同じ
    # SHA1 突き合わせロジックを check モードとして共有する）。
    check_codesign_identity "${identity}" "${embedded_profile}"
  fi
  [[ -n "${identity}" ]] || fail "codesign 用の署名 ID を解決できませんでした。"

  # sign フェーズが途中で失敗しても、entitlements.plist・embedded-profile.plist（Team prefix 付き App ID を含む）を
  # target/ 配下に残置しない。set -e により失敗時は `return` を経由せず即座にプロセスが終了するため、
  # RETURN トラップではなく EXIT トラップを使う。正常終了時は明示的に rm したうえでトラップを解除する。
  # trap にパスをコマンド文字列として埋め込むと、repo_root（checkout 先の絶対パス）にシングルクォートが含まれる
  # 場合に引用が閉じて任意コマンドが実行される（再現確認済み）。パスはグローバル変数へ渡し、trap には
  # 固定の関数名だけを登録する。
  sign_entitlements_plist="${out_dir}/entitlements.plist"
  sign_embedded_profile_plist="${out_dir}/embedded-profile.plist"
  local entitlements_plist="${sign_entitlements_plist}"
  local embedded_profile_plist="${sign_embedded_profile_plist}"
  trap cleanup_sign_artifacts EXIT

  # entitlements の application-identifier は Info.plist の bundle id と一致させる（--phase で
  # FANDHE_IOS_BUNDLE_ID を変えて bundle と sign を別々に走らせた食い違いを止める）。
  local bundled_id
  bundled_id="$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "${app_dir}/Info.plist" 2>/dev/null || true)"
  [[ "${bundled_id}" == "${bundle_id}" ]] \
    || fail ".app の CFBundleIdentifier（${bundled_id:-不明}）が FANDHE_IOS_BUNDLE_ID（${bundle_id}）と違います。--phase bundle からやり直してください。"

  security cms -D -i "${embedded_profile}" > "${embedded_profile_plist}"
  # 宣言（gen の App.entitlements）のキーがプロファイルに無ければ、端末が入れるのを拒むため止める。
  local declared_entitlements="${repo_root}/crates/fandhe-gallery/gen/ios/App.entitlements"
  [[ -f "${declared_entitlements}" ]] || fail "${declared_entitlements} が見つかりません（scripts/build/gen-gallery.sh の生成物）。"
  # 宣言は gen の Info.plist の bundle id で作られる。その形の値を実効 bundle id へ書き換えるために渡す。
  local declared_bundle_id
  declared_bundle_id="$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" \
    "${repo_root}/crates/fandhe-gallery/gen/ios/Info.plist" 2>/dev/null || true)"
  [[ -n "${declared_bundle_id}" ]] \
    || fail "gen の Info.plist から bundle id を読めません。scripts/build/gen-gallery.sh で作り直してください。"
  local entitlements_output
  if ! entitlements_output="$(python3 "${script_dir}/lib/provisioning_profile.py" entitlements \
    "${embedded_profile_plist}" "${bundle_id}" "${declared_entitlements}" "${declared_bundle_id}")"; then
    case "${entitlements_output}" in
      REASON:unreadable-profile)
        fail "embedded.mobileprovision を復号した plist が読めません（壊れています）。--phase profile からやり直してください。"
        ;;
      REASON:unreadable-entitlements)
        fail "${declared_entitlements} が読めません（壊れています）。scripts/build/gen-gallery.sh で作り直してください。"
        ;;
      REASON:usage)
        fail "provisioning_profile.py entitlements への引数の数が違います（本スクリプトの不具合）。"
        ;;
      REASON:missing-entitlements:*)
        fail "機能が使う entitlements がプロビジョニングプロファイルにありません（${entitlements_output#REASON:missing-entitlements:}）。
  ワイルドカードの App ID はこれらを持てません。bundle id ${bundle_id} の App ID で作ったプロファイルを使ってください。"
        ;;
      REASON:missing-app-groups:*)
        fail "App Group（${entitlements_output#REASON:missing-app-groups:}）がプロビジョニングプロファイルにありません。
  Apple Developer で App ID にその App Group を割り当て、プロファイルを作り直してください。"
        ;;
      *)
        fail "embedded.mobileprovision が bundle id ${bundle_id} 向けではありません。--phase profile からやり直してください。"
        ;;
    esac
  fi
  printf '%s\n' "${entitlements_output}" > "${entitlements_plist}"

  log "実署名: codesign --sign <identity> --entitlements <profile 抽出分> --force ${app_dir}（identity はログへ出力しません）"
  codesign --sign "${identity}" --entitlements "${entitlements_plist}" --force "${app_dir}"
  codesign --verify --verbose=2 "${app_dir}"
  rm -f "${entitlements_plist}" "${embedded_profile_plist}"
  trap - EXIT
  log "実署名 OK"
}

# embedded.mobileprovision の DeveloperCertificates（DER 証明書群）から SHA1 ハッシュ一覧を抽出する
# （resolve_codesign_identity・check_codesign_identity の共通処理）。
extract_profile_cert_sha1s() {
  local profile_path="$1"
  python3 - "${profile_path}" <<'PYEOF' 2>/dev/null
import hashlib
import plistlib
import subprocess
import sys

decoded = subprocess.run(
    ["security", "cms", "-D", "-i", sys.argv[1]],
    check=True, capture_output=True,
).stdout
profile = plistlib.loads(decoded)
hashes = set()
for der in profile.get("DeveloperCertificates", []):
    hashes.add(hashlib.sha1(der).hexdigest().upper())
for h in sorted(hashes):
    print(h)
PYEOF
}

# embedded.mobileprovision の DeveloperCertificates（DER 証明書群）の SHA1 と
# `security find-identity -v -p codesigning` の有効な署名 ID を突き合わせ、一意に
# 決まる場合のみその SHA1 を返す（codesign --sign には SHA1 ハッシュをそのまま渡せるため、
# 証明書名・Team ID を含む識別子文字列自体はログへ一切出力しない）。
resolve_codesign_identity() {
  local profile_path="$1"
  local find_identity_output
  find_identity_output="$(security find-identity -v -p codesigning 2>/dev/null || true)"

  local profile_cert_sha1s
  profile_cert_sha1s="$(extract_profile_cert_sha1s "${profile_path}")"
  [[ -n "${profile_cert_sha1s}" ]] || fail "プロビジョニングプロファイルから証明書を抽出できませんでした。"

  local candidates=()
  local sha1
  while IFS= read -r sha1; do
    [[ -z "${sha1}" ]] && continue
    if grep -qF "${sha1}" <<<"${find_identity_output}"; then
      candidates+=("${sha1}")
    fi
  done <<<"${profile_cert_sha1s}"

  if [[ "${#candidates[@]}" -eq 0 ]]; then
    fail "プロファイルの証明書に一致する codesign 用の署名 ID がキーチェーンに見つかりません。
  \`security find-identity -v -p codesigning\` で有効な署名 ID を確認し、
  FANDHE_IOS_CODESIGN_IDENTITY で明示指定してください。"
  fi
  if [[ "${#candidates[@]}" -gt 1 ]]; then
    fail "codesign 用の署名 ID が複数一致し曖昧です（${#candidates[@]} 件）。
  \`security find-identity -v -p codesigning\` を確認し、
  FANDHE_IOS_CODESIGN_IDENTITY で明示指定してください。"
  fi

  printf '%s\n' "${candidates[0]}"
}

# FANDHE_IOS_CODESIGN_IDENTITY で明示指定された署名 ID を検証する（fail-closed。resolve_codesign_identity と
# 同じ SHA1 突き合わせロジックを使う）。SHA1 ハッシュ（40 桁 16 進）をそのまま指定した場合は直接照合する。
# それ以外（証明書名等）を指定した場合は `security find-identity -v -p codesigning` から一意に対応する SHA1 を
# 引き当てたうえで照合する（曖昧な場合は SHA1 での明示指定を促して停止する）。
check_codesign_identity() {
  local identity="$1"
  local profile_path="$2"

  local sha1_to_check
  if [[ "${identity}" =~ ^[0-9A-Fa-f]{40}$ ]]; then
    sha1_to_check="$(printf '%s' "${identity}" | tr '[:lower:]' '[:upper:]')"
  else
    local find_identity_output matches match_count
    find_identity_output="$(security find-identity -v -p codesigning 2>/dev/null || true)"
    matches="$(printf '%s\n' "${find_identity_output}" | grep -F -- "${identity}" | grep -oE '[0-9A-Fa-f]{40}' || true)"
    match_count="$(printf '%s\n' "${matches}" | grep -c . || true)"
    if [[ "${match_count}" -ne 1 ]]; then
      fail "FANDHE_IOS_CODESIGN_IDENTITY（値はログへ出力しません）に一致する署名 ID を
  一意に特定できませんでした。\`security find-identity -v -p codesigning\` の
  SHA1 ハッシュ（40 桁 16 進）を直接指定してください。"
    fi
    sha1_to_check="$(printf '%s\n' "${matches}" | head -n1 | tr '[:lower:]' '[:upper:]')"
  fi

  local profile_cert_sha1s
  profile_cert_sha1s="$(extract_profile_cert_sha1s "${profile_path}")"
  if ! grep -qxF "${sha1_to_check}" <<<"${profile_cert_sha1s}"; then
    fail "FANDHE_IOS_CODESIGN_IDENTITY で指定された署名 ID は embedded.mobileprovision
  の DeveloperCertificates に含まれていません（値はログへ出力しません）。
  対象プロファイルに対応する証明書を指定するか、指定を外して自動解決に
  任せてください。"
  fi
}

# --- フェーズ 5: install ---------------------------------------------------
# device UDID は profile フェーズと独立に毎回 resolve_device_udid() で解決し直す（状態ファイルへ UDID を平文で
# 永続化しない方針）。実害は限定的:
# - 端末が 1 台のみ、または FANDHE_IOS_DEVICE_UDID 明示指定時は毎回同じ値に決定的に解決される（挙動が変わり得るのは
#   複数台環境で自動選定に委ねた場合のみ）。
# - 万一 profile フェーズと異なる端末へインストールしても、その端末に対象プロファイルが登録されていなければ iOS 側の
#   署名・プロビジョニング検証で install/launch が失敗する（fail-closed。「誤った端末へ黙って配布される」事態には
#   ならない）。
# 複数台を明示的に切り替えて検証する場合は、各 --phase 実行のたびに FANDHE_IOS_DEVICE_UDID を明示指定すること。
phase_install() {
  [[ -d "${app_dir}" ]] || fail "アプリバンドルが見つかりません: ${app_dir}（先に sign フェーズを実行してください）"
  local device_udid
  device_udid="$(resolve_device_udid)"
  log "xcrun devicectl device install app --device <UDID> ${app_name}.app（UDID はログへ出力しません）"
  xcrun devicectl device install app --device "${device_udid}" "${app_dir}" >/dev/null
  log "インストール OK"
}

# --- フェーズ 6: launch ---------------------------------------------------
# `--console`（Xcode 16+ 必須）は使わない。起動プロセスの出力中継は行わず、
# `--terminate-existing` のみで既存インスタンスを終了してから起動する。
# device UDID の独立再解決については phase_install 冒頭コメントを参照。
phase_launch() {
  local device_udid
  device_udid="$(resolve_device_udid)"
  log "xcrun devicectl device process launch --terminate-existing --device <UDID> ${bundle_id}（UDID はログへ出力しません）"
  if ! xcrun devicectl device process launch --terminate-existing --device "${device_udid}" "${bundle_id}" 1>&2; then
    fail "アプリの起動に失敗しました。実機の画面ロック解除・信頼済み状態を確認してください。"
  fi
  log "起動コマンド送出 OK"
  log ""
  log "=== 目視確認のお願い（人間担当） ==="
  log "実機の画面で fandhe_core::sample_screen() 由来の代表 1 画面サンプルが描画されていることを確認してください。"
  log "確認項目: 日本語ラベルがフォールバック文言・tofu 表示でないこと / ボタン押下やテキスト入力の状態反映。"

  if [[ "${FANDHE_IOS_UNINSTALL_AFTER:-}" == "1" ]]; then
    log "FANDHE_IOS_UNINSTALL_AFTER=1 のためアプリを uninstall します。"
    xcrun devicectl device uninstall app --device "${device_udid}" "${bundle_id}" >/dev/null 2>&1 || true
  else
    log "目視確認のためアプリは端末に残置します（uninstall する場合は FANDHE_IOS_UNINSTALL_AFTER=1 を指定して再実行してください）。"
  fi
}

# --- 引数解析（--phase <name> / --help） -------------------------------------
print_help() {
  cat <<'EOF'
使い方: scripts/ios/verify-device-launch.sh [--phase <name>]

iPhone 実機（無料 Apple ID の Personal Team）へ fandhe アプリをビルド・実署名・
インストールし、起動確認する（TASK-1.4 系 / Issue #567）。

オプション:
  --phase <name>  指定フェーズのみ実行する。
                  <name>: profile | build | bundle | sign | install | launch
                  省略時は全フェーズを順に実行する。
  --help          このヘルプを表示する。

環境変数:
  FANDHE_IOS_BUNDLE_ID             bundle id（既定: com.fandhe.iosapp。Personal Team では
                                    ほかのチームと重ならない値にする）
  FANDHE_IOS_DEVICE_UDID           対象実機の UDID（既定: 自動解決）。Finder・Xcode の
                                    UDID でも、devicectl の Identifier でもよい
  FANDHE_DEVELOPMENT_TEAM          development team（Team ID）。既定: 自動解決
                                    （codesign 用証明書から。曖昧な場合は候補件数のみ
                                    報告して停止する）
  FANDHE_IOS_PROVISIONING_PROFILE  .mobileprovision のパス（既定: 自動生成・自動解決。
                                    ワイルドカードも可。指定時も bundle id・development team・対象実機・
                                    有効期限を自動選定経路と同じ条件で検証する。
                                    この検証を迂回する手段はない）
  FANDHE_IOS_CODESIGN_IDENTITY     codesign 用の署名 ID（既定: 自動解決）
  FANDHE_IOS_UNINSTALL_AFTER       "1" 指定時のみ起動確認後に uninstall する
  FANDHE_IOS_DESTINATION_TIMEOUT   xcodebuild -destination-timeout の秒数（既定: 120。
                                    無線接続端末での DDI マウント遅延を考慮した値）
EOF
}

requested_phase="all"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --phase)
      [[ $# -ge 2 ]] || fail "--phase にはフェーズ名を指定してください。"
      requested_phase="$2"
      shift 2
      ;;
    --help | -h)
      print_help
      exit 0
      ;;
    *)
      fail "未知の引数です: $1（--help を参照してください）"
      ;;
  esac
done

case "${requested_phase}" in
  all | profile | build | bundle | sign | install | launch) ;;
  *)
    fail "未知のフェーズです: ${requested_phase}（対応: profile/build/bundle/sign/install/launch、省略時は全フェーズ）"
    ;;
esac

# --- ディスパッチ -----------------------------------------------------------
case "${requested_phase}" in
  all)
    phase_profile
    phase_build
    phase_bundle
    phase_sign
    phase_install
    phase_launch
    ;;
  profile) phase_profile ;;
  build) phase_build ;;
  bundle) phase_bundle ;;
  sign) phase_sign ;;
  install) phase_install ;;
  launch) phase_launch ;;
esac

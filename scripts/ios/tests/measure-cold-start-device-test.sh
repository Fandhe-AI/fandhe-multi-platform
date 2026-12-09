#!/usr/bin/env bash
# measure-cold-start.sh の端末の渡し分けの自己チェック（実機・Xcode のビルド不要、macOS で実行）。
#
# 偽の xcrun・xcodebuild が呼ばれた値を記録する。
# - xcodebuild -destination には UDID（-showdestinations の id と同じ値）を渡す。UDID が無い実機は Identifier
# - devicectl の --device にはどれも Identifier を渡す
#
# 使い方: bash scripts/ios/tests/measure-cold-start-device-test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[[ "$(uname -s)" == "Darwin" ]] || { echo "[measure-cold-start-device-test] macOS で実行してください" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

# 本物の cargo・xcodegen・codesign を走らせないよう、スクリプトを仮のリポへ写し、成果物を先に置く。
repo="${work}/repo"
mkdir -p "${repo}/scripts/ios" "${repo}/scripts/build" "${work}/bin" \
  "${repo}/target/aarch64-apple-ios/release" \
  "${repo}/benchmarks/coldstart/ios-native/FandheColdStartNative.xcodeproj" \
  "${repo}/target/ios-device-native/build/FandheColdStartNative.app"
cp -R "${script_dir}/../measure-cold-start.sh" "${script_dir}/../lib" "${repo}/scripts/ios/"
touch "${repo}/benchmarks/coldstart/ios-native/project.yml" "${repo}/target/aarch64-apple-ios/release/fandhe-gallery-desktop" \
  "${work}/profile.mobileprovision"
for f in "${repo}/scripts/build/gen-gallery.sh" "${repo}/scripts/ios/stage-info-plist.sh" \
  "${work}/bin/rustup" "${work}/bin/cargo" "${work}/bin/xcodegen" "${work}/bin/codesign"; do
  printf '#!/bin/sh\nexit 0\n' >"${f}"
done
cat >"${work}/bin/security" <<'SH'
#!/bin/sh
# security cms -D の代わりに、Entitlements だけを持つ plist を返す。
printf '<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict><key>Entitlements</key><dict/></dict></plist>\n'
SH
# 計測のウォッチドッグの sleep が $(...) の出力を握り続けて待たせないよう、出力を外して眠る。
printf '#!/bin/sh\nexec /bin/sleep "$@" >/dev/null 2>&1\n' >"${work}/bin/sleep"
cat >"${work}/bin/xcodebuild" <<'SH'
#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = "-destination" ] && echo "$2" >>"${RECORD}.xcodebuild"; shift; done
SH
cat >"${work}/bin/xcrun" <<'SH'
#!/bin/sh
case "$*" in
  "devicectl device process launch --help") echo "--terminate-existing --console" ;;
  "devicectl list devices --json-output "*) cp "${FIXTURE}" "$5" ;;
  "devicectl device "*)
    case "$*" in *" process launch "*) echo "COLD_START_MS=100;" ;; esac
    while [ $# -gt 0 ]; do [ "$1" = "--device" ] && echo "$2" >>"${RECORD}.devicectl"; shift; done ;;
  *) exit 1 ;;
esac
SH
chmod +x "${repo}/scripts/build/gen-gallery.sh" "${repo}/scripts/ios/stage-info-plist.sh" "${work}/bin/"*

phys_id="11111111-2222-3333-4444-555555555555"
phys_udid="00008120-0011223344556677"
sim_id="AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"

# device <identifier> <udid> <reality>
device() {
  printf '{"identifier":"%s","hardwareProperties":{"platform":"iOS","reality":"%s","udid":"%s",' "$1" "$3" "$2"
  printf '"marketingName":"iPhone","productType":"iPhone15,4"},'
  printf '"connectionProperties":{"pairingState":"paired","tunnelState":"connected"}}'
}
printf '{"result":{"devices":[%s,%s]}}' "$(device "${sim_id}" "${sim_id}" simulated)" \
  "$(device "${phys_id}" "${phys_udid}" physical)" >"${work}/devices.json"
printf '{"result":{"devices":[%s]}}' "$(device "${phys_id}" "" physical)" >"${work}/no-udid.json"

fail_count=0

# run_case <説明> <fixture> <FANDHE_IOS_DEVICE_UDID> <期待する xcodebuild の -destination>
run_case() {
  local desc="$1" fixture="$2" value="$3" expected="$4" rc=0 destination devices
  rm -f "${work}/record".*
  PATH="${work}/bin:${PATH}" FIXTURE="${fixture}" RECORD="${work}/record" FANDHE_IOS_DEVICE_UDID="${value}" \
    FANDHE_IOS_TEAM_ID="TEAMID0000" FANDHE_IOS_PROVISIONING_PROFILE="${work}/profile.mobileprovision" \
    FANDHE_IOS_CODESIGN_IDENTITY="Apple Development" FANDHE_COLD_START_TRIALS=1 \
    bash "${repo}/scripts/ios/measure-cold-start.sh" >/dev/null 2>"${work}/stderr" || rc=$?
  destination="$(cat "${work}/record.xcodebuild" 2>/dev/null || true)"
  devices="$(sort -u "${work}/record.devicectl" 2>/dev/null || true)"
  if [[ "${rc}" -eq 0 && "${destination}" == "${expected}" && "${devices}" == "${phys_id}" ]]; then
    echo "[measure-cold-start-device-test] OK: ${desc}"
  else
    echo "[measure-cold-start-device-test] NG: ${desc}（終了コード: ${rc} / -destination: ${destination:-なし} /" \
      "--device: ${devices:-なし}）" >&2
    sed 's/^/    /' "${work}/stderr" >&2
    fail_count=$((fail_count + 1))
  fi
}

run_case "Finder・Xcode の UDID を指定" "${work}/devices.json" "${phys_udid}" "id=${phys_udid}"
run_case "devicectl の Identifier を指定" "${work}/devices.json" "${phys_id}" "id=${phys_udid}"
run_case "UDID の無い実機は Identifier で代える" "${work}/no-udid.json" "${phys_id}" "id=${phys_id}"

if [[ "${fail_count}" -gt 0 ]]; then
  echo "[measure-cold-start-device-test] ${fail_count} 件失敗" >&2
  exit 1
fi
echo "[measure-cold-start-device-test] すべて OK"

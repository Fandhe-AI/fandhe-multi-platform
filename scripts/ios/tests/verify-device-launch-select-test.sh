#!/usr/bin/env bash
# verify-device-launch.sh の端末選び（resolve_device_udid）の自己チェック（実機・Xcode のビルド不要、macOS で実行）。
#
# 偽の xcrun が devicectl の JSON（下の fixture）を返し、--phase launch が devicectl へ渡す --device を記録する。
# - シミュレーター（reality: simulated）は数えない。実機 1 台なら指定なしで決まる
# - FANDHE_IOS_DEVICE_UDID は Finder・Xcode の UDID でも devicectl の Identifier でもよく、Identifier へ引き直す
# - シミュレーター・未知の値を指定したら止まる。実機 2 台で指定なしなら止まる
# - UDID の無い実機が並んでも、候補の機種名と末尾の表示がずれない（末尾は Identifier で出す）
# - --phase profile の xcodebuild -destination には UDID を渡す（devicectl には Identifier）
#
# 使い方: bash scripts/ios/tests/verify-device-launch-select-test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[[ "$(uname -s)" == "Darwin" ]] || { echo "[verify-device-launch-select-test] macOS で実行してください" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

# 本物の gen-gallery.sh・cargo を走らせないよう、スクリプトを仮のリポへ写す。
mkdir -p "${work}/repo/scripts/ios" "${work}/repo/scripts/build" "${work}/bin"
cp -R "${script_dir}/../verify-device-launch.sh" "${script_dir}/../lib" "${work}/repo/scripts/ios/"
printf '#!/bin/sh\nexit 0\n' >"${work}/repo/scripts/build/gen-gallery.sh"
for tool in cargo rustup security xcodegen; do
  printf '#!/bin/sh\nexit 0\n' >"${work}/bin/${tool}"
done
# --phase profile で本物の xcodegen・xcodebuild を走らせないよう、生成済みの .xcodeproj を置く。
mkdir -p "${work}/repo/platforms/apple"
printf 'targets:\n  FandheIosApp:\n' >"${work}/repo/platforms/apple/project.yml"
touch -t 202001010000 "${work}/repo/platforms/apple/project.yml"
mkdir -p "${work}/repo/platforms/apple/Fandhe.xcodeproj"
cat >"${work}/bin/xcodebuild" <<'SH'
#!/bin/sh
# -list には scheme を返し、build の -destination を記録する。
[ "$1" = "-list" ] && { echo "    FandheIosApp"; exit 0; }
while [ $# -gt 0 ]; do [ "$1" = "-destination" ] && echo "$2" >"${DESTINATION}"; shift; done
exit 0
SH
cat >"${work}/bin/xcrun" <<'SH'
#!/bin/sh
# devicectl の 3 つの呼び出しだけを真似る。
case "$*" in
  "devicectl device install app --help") echo "--device" ;;
  "devicectl list devices --json-output "*) cp "${FIXTURE}" "$5" ;;
  "devicectl device process launch "*)
    while [ $# -gt 0 ]; do [ "$1" = "--device" ] && echo "$2" >"${LAUNCHED}"; shift; done ;;
  *) exit 1 ;;
esac
SH
chmod +x "${work}/repo/scripts/build/gen-gallery.sh" "${work}/bin/"*

phys_id="11111111-2222-3333-4444-555555555555"
phys_udid="00008120-0011223344556677"
phys2_id="66666666-7777-8888-9999-AAAAAAAAAAAA"
sim_id="AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"

# device <identifier> <udid> <reality>
device() {
  printf '{"identifier":"%s","hardwareProperties":{"platform":"iOS","reality":"%s","udid":"%s",' "$1" "$3" "$2"
  printf '"marketingName":"iPhone","productType":"iPhone15,4"},'
  printf '"connectionProperties":{"pairingState":"paired","tunnelState":"disconnected"}}'
}
sims="$(device "${sim_id}" "${sim_id}" simulated),$(device "BBBBBBBB-CCCC-DDDD-EEEE-FFFFFFFFFFFF" "BBBBBBBB-CCCC-DDDD-EEEE-FFFFFFFFFFFF" simulated)"
printf '{"result":{"devices":[%s,%s]}}' "${sims}" "$(device "${phys_id}" "${phys_udid}" physical)" >"${work}/one.json"
printf '{"result":{"devices":[%s,%s,%s]}}' "${sims}" "$(device "${phys_id}" "${phys_udid}" physical)" \
  "$(device "${phys2_id}" "00008120-8899AABBCCDDEEFF" physical)" >"${work}/two.json"
printf '{"result":{"devices":[%s,%s]}}' "$(device "${phys_id}" "" physical)" "$(device "${phys2_id}" "" physical)" \
  >"${work}/no-udid.json"

fail_count=0

# run_case <説明> <fixture> <FANDHE_IOS_DEVICE_UDID> <期待する --device（空なら止まること）> [止まるときの文言]
run_case() {
  local desc="$1" fixture="$2" value="$3" expected="$4" message="${5:-}" launched="${work}/launched" rc=0 actual
  rm -f "${launched}"
  PATH="${work}/bin:${PATH}" FIXTURE="${fixture}" LAUNCHED="${launched}" FANDHE_IOS_DEVICE_UDID="${value}" \
    bash "${work}/repo/scripts/ios/verify-device-launch.sh" --phase launch >/dev/null 2>"${work}/stderr" || rc=$?
  actual="$(cat "${launched}" 2>/dev/null || true)"
  # 選べる場合は終了コードと --device だけを見る。文言は止まる場合だけ確かめる（空の stderr に grep "" は当たらない）
  if [[ -n "${expected}" && "${rc}" -eq 0 && "${actual}" == "${expected}" ]] \
    || { [[ -z "${expected}" && "${rc}" -ne 0 && -z "${actual}" ]] && grep -qF -- "${message}" "${work}/stderr"; }; then
    echo "[verify-device-launch-select-test] OK: ${desc}"
  else
    echo "[verify-device-launch-select-test] NG: ${desc}（終了コード: ${rc} / --device: ${actual:-なし}）" >&2
    sed 's/^/    /' "${work}/stderr" >&2
    fail_count=$((fail_count + 1))
  fi
}

run_case "シミュレーター 2 台 + 実機 1 台、指定なし" "${work}/one.json" "" "${phys_id}"
run_case "Finder・Xcode の UDID（8-16）を指定" "${work}/one.json" "${phys_udid}" "${phys_id}"
run_case "実機 2 台、devicectl の Identifier を小文字で指定" "${work}/two.json" "$(tr 'A-F' 'a-f' <<<"${phys2_id}")" "${phys2_id}"
run_case "実機 2 台、指定なしは止まる" "${work}/two.json" "" "" "複数の利用可能な iOS 実機"
run_case "シミュレーターの Identifier を指定したら止まる" "${work}/one.json" "${sim_id}" "" "当たる接続中の iOS 実機が見つかりません"
run_case "どの端末にも当たらない値は止まる" "${work}/one.json" "00008120-FFFFFFFFFFFFFFFF" "" "当たる接続中の iOS 実機が見つかりません"
run_case "形の不正な値は止まる" "${work}/one.json" "abc;rm" "" "形式が不正"
run_case "UDID の無い実機 2 台、候補の機種名と末尾を Identifier で出す" "${work}/no-udid.json" "" "" \
  "  - iPhone (iPhone15,4)（UDID 末尾: ...5555）"

# --phase profile の xcodebuild -destination（その先のプロファイル探しで止まってよい。記録だけを見る）
rm -f "${work}/destination"
PATH="${work}/bin:${PATH}" FIXTURE="${work}/one.json" DESTINATION="${work}/destination" FANDHE_DEVELOPMENT_TEAM="TEAMID0000" \
  FANDHE_IOS_DEVICE_UDID="${phys_id}" bash "${work}/repo/scripts/ios/verify-device-launch.sh" --phase profile \
  >/dev/null 2>"${work}/stderr" || true
actual="$(cat "${work}/destination" 2>/dev/null || true)"
if [[ "${actual}" == "platform=iOS,id=${phys_udid}" ]]; then
  echo "[verify-device-launch-select-test] OK: xcodebuild -destination に UDID を渡す"
else
  echo "[verify-device-launch-select-test] NG: xcodebuild -destination に UDID を渡す（-destination: ${actual:-なし}）" >&2
  sed 's/^/    /' "${work}/stderr" >&2
  fail_count=$((fail_count + 1))
fi

if [[ "${fail_count}" -gt 0 ]]; then
  echo "[verify-device-launch-select-test] ${fail_count} 件失敗" >&2
  exit 1
fi
echo "[verify-device-launch-select-test] すべて OK"

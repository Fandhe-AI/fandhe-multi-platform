#!/usr/bin/env bash
# verify-visionos-device-launch.sh の端末選び（resolve_device_identifier）の自己チェック（実機・Xcode のビルド不要、macOS で実行）。
#
# 偽の xcrun が devicectl の既定の表と JSON（下の fixture）を返し、install・launch へ渡す --device を記録する。
# - 既定の表に Reality 列は無い。JSON の reality が simulated の端末（シミュレーター）は選ばない
# - シミュレーターにだけ当たる名前の指定・シミュレーターしか無いときは止まる
#
# 使い方: bash scripts/apple/tests/verify-visionos-device-select-test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[[ "$(uname -s)" == "Darwin" ]] || { echo "[verify-visionos-device-select-test] macOS で実行してください" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

# 本物の XCFramework 生成・xcodegen・xcodebuild を走らせないよう、スクリプトを仮のリポへ写し、成果物を先に置く。
repo="${work}/repo"
mkdir -p "${repo}/scripts/apple" "${work}/bin" \
  "${repo}/target/apple-device-derived-data/Build/Products/Debug-xros/FandheVisionApp.app"
cp "${script_dir}/../verify-visionos-device-launch.sh" "${repo}/scripts/apple/"
for f in "${repo}/scripts/apple/build-bridge-xcframework.sh" "${repo}/scripts/apple/generate-xcodeproj.sh" \
  "${work}/bin/xcodegen" "${work}/bin/xcodebuild"; do
  printf '#!/bin/sh\nexit 0\n' >"${f}"
done
printf '#!/bin/sh\necho "  1) 0000 \\"Apple Development: test\\""\n' >"${work}/bin/security"
cat >"${work}/bin/xcrun" <<'SH'
#!/bin/sh
case "$*" in
  "devicectl --version") echo "1" ;;
  "devicectl list devices") cat "${TABLE}" ;;
  "devicectl list devices --json-output "*) cp "${FIXTURE}" "$5" ;;
  "devicectl device "*)
    while [ $# -gt 0 ]; do [ "$1" = "--device" ] && echo "$2" >>"${RECORD}"; shift; done ;;
  *) exit 1 ;;
esac
SH
chmod +x "${repo}/scripts/apple/"*.sh "${work}/bin/"*

phys_id="11111111-2222-3333-4444-555555555555"
sim_id="AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"

# row <名前> <identifier>（devicectl の既定の表。Reality 列は無い）
row() {
  printf '%-20s%-30s%-40s%-21s%s\n' "$1" "host.coredevice.local" "$2" "available (paired)" "Apple Vision Pro (RealityDevice14,1)"
}
# device <identifier> <reality>
device() {
  printf '{"identifier":"%s","hardwareProperties":{"platform":"xrOS","reality":"%s"}}' "$1" "$2"
}
{ printf '%-20s%-30s%-40s%-21s%s\n' Name Hostname Identifier State Model; row "Apple Vision Pro" "${sim_id}"
  row "Test Vision Pro" "${phys_id}"; } >"${work}/both.txt"
printf '{"result":{"devices":[%s,%s]}}' "$(device "${sim_id}" simulated)" "$(device "${phys_id}" physical)" >"${work}/both.json"
head -n 2 "${work}/both.txt" >"${work}/sim.txt"
printf '{"result":{"devices":[%s]}}' "$(device "${sim_id}" simulated)" >"${work}/sim.json"

fail_count=0

# run_case <説明> <fixture の名前> <FANDHE_VISION_DEVICE> <期待する --device（空なら止まること）> [止まるときの文言]
run_case() {
  local desc="$1" fixture="$2" value="$3" expected="$4" message="${5:-}" rc=0 actual
  rm -f "${work}/record"
  PATH="${work}/bin:${PATH}" TABLE="${work}/${fixture}.txt" FIXTURE="${work}/${fixture}.json" RECORD="${work}/record" \
    FANDHE_VISION_DEVICE="${value}" FANDHE_DEVELOPMENT_TEAM="TEAMID0000" \
    bash "${repo}/scripts/apple/verify-visionos-device-launch.sh" >/dev/null 2>"${work}/stderr" || rc=$?
  actual="$(sort -u "${work}/record" 2>/dev/null || true)"
  # 選べる場合は終了コードと --device だけを見る。文言は止まる場合だけ確かめる（空の stderr に grep "" は当たらない）
  if [[ -n "${expected}" && "${rc}" -eq 0 && "${actual}" == "${expected}" ]] \
    || { [[ -z "${expected}" && "${rc}" -ne 0 && -z "${actual}" ]] && grep -qF -- "${message}" "${work}/stderr"; }; then
    echo "[verify-visionos-device-select-test] OK: ${desc}"
  else
    echo "[verify-visionos-device-select-test] NG: ${desc}（終了コード: ${rc} / --device: ${actual:-なし}）" >&2
    sed 's/^/    /' "${work}/stderr" >&2
    fail_count=$((fail_count + 1))
  fi
}

run_case "シミュレーターが先の行でも、指定なしで実機を選ぶ" both "" "${phys_id}"
run_case "実機の名前を前方一致で指定" both "Test" "${phys_id}"
run_case "シミュレーターにだけ当たる名前は止まる" both "Apple Vision Pro" "" "visionOS 実機に見つかりません"
run_case "シミュレーターしか無ければ止まる" sim "" "" "接続済みの visionOS 実機が見つかりません"

if [[ "${fail_count}" -gt 0 ]]; then
  echo "[verify-visionos-device-select-test] ${fail_count} 件失敗" >&2
  exit 1
fi
echo "[verify-visionos-device-select-test] すべて OK"

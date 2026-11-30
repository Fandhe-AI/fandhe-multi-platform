#!/usr/bin/env bash
# scripts/android/lib/abis.sh（FANDHE_ANDROID_ABIS の解決）の自己チェック（NDK・実機不要）。
#
# build-aab.sh と verify-android-artifacts.sh が共有する解決の規則を確かめる。
# - 許可する ABI だけの値はその ABI に絞る（並びは arm64-v8a・armeabi-v7a・x86_64 の順、重複なし）
# - 未設定・空・空白だけは 3 ABI（警告なし）
# - 許可する集合の外の語（区切りの誤り・glob・改行・大文字など）を 1 つでも含めば 3 ABI（警告あり）
# - ABI から triple への対応と、集合の外の ABI で失敗すること
# assert_eq / assert_contains 様式・jq 非依存の方針を measure-frame-drop-rate-test.sh に揃える。
#
# 使い方: bash scripts/android/tests/android-abis-test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/abis.sh
. "${script_dir}/../lib/abis.sh"

all="arm64-v8a armeabi-v7a x86_64"
fail_count=0

assert_eq() {
  local desc="$1" expected="$2" actual="$3"
  if [[ "${expected}" != "${actual}" ]]; then
    echo "[android-abis-test] NG: ${desc}（期待: ${expected} / 実際: ${actual}）" >&2
    fail_count=$((fail_count + 1))
  else
    echo "[android-abis-test] OK: ${desc}"
  fi
}

# resolve_case <説明> <期待する ABI> <期待する警告の有無 0/1> <値>
resolve_case() {
  local desc="$1" expected="$2" want_warn="$3" value="$4" out err_file warned
  err_file="$(mktemp)"
  out="$(fandhe_resolve_android_abis "${value}" 2>"${err_file}")"
  warned=0
  [ -s "${err_file}" ] && warned=1
  rm -f "${err_file}"
  assert_eq "${desc}: ABI" "${expected}" "${out}"
  assert_eq "${desc}: 警告の有無" "${want_warn}" "${warned}"
}

# --- 絞る（許可する ABI だけ） ---
resolve_case "arm64-v8a だけ" "arm64-v8a" 0 "arm64-v8a"
resolve_case "x86_64 だけ" "x86_64" 0 "x86_64"
resolve_case "2 ABI は既定の並びに揃える" "arm64-v8a x86_64" 0 "x86_64 arm64-v8a"
resolve_case "重複は 1 つにする" "arm64-v8a" 0 "arm64-v8a arm64-v8a"
resolve_case "前後と間の余分な空白は無視する" "armeabi-v7a x86_64" 0 "  armeabi-v7a   x86_64 "
resolve_case "3 ABI の指定" "${all}" 0 "${all}"

# --- 3 ABI に倒す（警告なし） ---
resolve_case "空" "${all}" 0 ""
resolve_case "空白だけ" "${all}" 0 "   "

# --- 3 ABI に倒す（警告あり。一部だけ有効でも絞らない） ---
resolve_case "未知の ABI" "${all}" 1 "mips"
resolve_case "有効な ABI と未知の語の混在" "${all}" 1 "arm64-v8a foo"
resolve_case "カンマ区切り" "${all}" 1 "arm64-v8a,x86_64"
resolve_case "glob" "${all}" 1 "*"
resolve_case "大文字" "${all}" 1 "ARM64-V8A"
resolve_case "改行で後ろに未知の語" "${all}" 1 "arm64-v8a"$'\n'"foo"
resolve_case "改行で後ろに有効な ABI" "${all}" 1 "arm64-v8a"$'\n'"x86_64"
resolve_case "タブ区切り" "${all}" 1 "arm64-v8a"$'\t'"x86_64"
# shellcheck disable=SC2016 # 展開しない文字列そのものを渡す
resolve_case "コマンド置換の文字列" "${all}" 1 '$(true) arm64-v8a'
resolve_case "ABI の部分文字列" "${all}" 1 "arm64"

# --- 未設定（引数なし）でも 3 ABI ---
out="$(fandhe_resolve_android_abis 2>/dev/null)"
assert_eq "引数なし: 3 ABI" "${all}" "${out}"

# --- ABI から triple への対応 ---
assert_eq "triple: arm64-v8a" "aarch64-linux-android" "$(fandhe_android_abi_triple arm64-v8a)"
assert_eq "triple: armeabi-v7a" "armv7-linux-androideabi" "$(fandhe_android_abi_triple armeabi-v7a)"
assert_eq "triple: x86_64" "x86_64-linux-android" "$(fandhe_android_abi_triple x86_64)"
rc=0
fandhe_android_abi_triple mips >/dev/null || rc=$?
assert_eq "triple: 集合の外は終了コード 1" "1" "${rc}"

# --- 許可する ABI と versions.env の RUST_ANDROID_TARGETS の対応（並びも揃える） ---
targets="$(
  # shellcheck source=../versions.env
  # shellcheck disable=SC1091
  . "${script_dir}/../versions.env"
  echo "${RUST_ANDROID_TARGETS}"
)"
mapped=""
for abi in ${FANDHE_ANDROID_ALL_ABIS}; do
  mapped="${mapped:+${mapped} }$(fandhe_android_abi_triple "${abi}")"
done
assert_eq "許可する ABI の triple が RUST_ANDROID_TARGETS と一致する" "${targets}" "${mapped}"

if [ "${fail_count}" -ne 0 ]; then
  echo "[android-abis-test] ${fail_count} 件 NG" >&2
  exit 1
fi
echo "[android-abis-test] 全ケース OK"

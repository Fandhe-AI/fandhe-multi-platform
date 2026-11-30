#!/usr/bin/env bash
# scripts/android/jnilibs-digest.sh の自己チェック（NDK・実機不要。一時ディレクトリだけを使う）。
#
# 確かめること:
# - print が 64 桁の 16 進を出し、同じ中身なら同じ値、中身・名前・ファイルの数が変われば別の値になる
# - check が 3 ABI の一致で 0、次のどれでも非 0 で終わる（fail-closed）:
#   中身の食い違い・期待値が空・64 桁の 16 進以外・ABI の欠け・重複・許可外の ABI・`=` の無い引数・
#   受け取ったディレクトリの対象外の ABI・余分なファイル・.so の欠け・シンボリックリンク
# assert_eq / assert_contains 様式・jq 非依存の方針を measure-frame-drop-rate-test.sh に揃える。
#
# 使い方: bash scripts/android/tests/jnilibs-digest-test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
target_script="${script_dir}/../jnilibs-digest.sh"

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

fail_count=0

assert_eq() {
  local desc="$1" expected="$2" actual="$3"
  if [[ "${expected}" != "${actual}" ]]; then
    echo "[jnilibs-digest-test] NG: ${desc}（期待: ${expected} / 実際: ${actual}）" >&2
    fail_count=$((fail_count + 1))
  else
    echo "[jnilibs-digest-test] OK: ${desc}"
  fi
}

assert_contains() {
  local desc="$1" haystack="$2" pattern="$3"
  if grep -qE -- "${pattern}" <<<"${haystack}"; then
    echo "[jnilibs-digest-test] OK: ${desc}"
  else
    echo "[jnilibs-digest-test] NG: ${desc}（${pattern} が見つかりません: ${haystack}）" >&2
    fail_count=$((fail_count + 1))
  fi
}

# run_case <引数...>: 終了コードと出力（stdout+stderr）を rc / out に入れる
rc=0
out=""
run_case() {
  set +e
  out="$(bash "${target_script}" "$@" 2>&1)"
  rc=$?
  set -e
}

# make_jnilibs <dir>: 3 ABI に中身の異なる .so を置く
make_jnilibs() {
  local dir="$1" abi
  for abi in arm64-v8a armeabi-v7a x86_64; do
    mkdir -p "${dir}/${abi}"
    printf 'so-%s\n' "${abi}" >"${dir}/${abi}/libfandhe_gallery.so"
  done
}

# digest <dir> <abi>: print の値（失敗は空）
digest() {
  bash "${target_script}" print "$1" "$2" 2>/dev/null || true
}

ok="${work_dir}/ok"
make_jnilibs "${ok}"
d_arm="$(digest "${ok}" arm64-v8a)"
d_v7="$(digest "${ok}" armeabi-v7a)"
d_x86="$(digest "${ok}" x86_64)"

# --- print ---
assert_eq "print: 64 桁の 16 進" "1" "$([[ "${d_arm}" =~ ^[0-9a-f]{64}$ ]] && echo 1 || echo 0)"
copy="${work_dir}/copy"
make_jnilibs "${copy}"
assert_eq "print: 同じ中身は同じ値" "${d_arm}" "$(digest "${copy}" arm64-v8a)"
assert_eq "print: ABI ごとに別の値" "1" "$([ "${d_arm}" != "${d_v7}" ] && echo 1 || echo 0)"
printf 'changed\n' >"${copy}/arm64-v8a/libfandhe_gallery.so"
assert_eq "print: 中身が変われば別の値" "1" "$([ "${d_arm}" != "$(digest "${copy}" arm64-v8a)" ] && echo 1 || echo 0)"
make_jnilibs "${copy}"
: >"${copy}/arm64-v8a/libc++_shared.so"
assert_eq "print: ファイルが増えれば別の値" "1" "$([ "${d_arm}" != "$(digest "${copy}" arm64-v8a)" ] && echo 1 || echo 0)"
run_case print "${ok}" mips
assert_eq "print: 許可外の ABI は終了コード 1" "1" "${rc}"
run_case print "${work_dir}/none" arm64-v8a
assert_eq "print: ディレクトリが無ければ終了コード 1" "1" "${rc}"
run_case print "${ok}"
assert_eq "print: 引数不足は終了コード 1" "1" "${rc}"

all_args=("arm64-v8a=${d_arm}" "armeabi-v7a=${d_v7}" "x86_64=${d_x86}")

# --- check: 成功（陽性の対照。指定の順序は問わない） ---
run_case check "${ok}" "${all_args[@]}"
assert_eq "check: 3 ABI の一致は終了コード 0" "0" "${rc}"
assert_contains "check: 一致を出す" "${out}" "ダイジェスト一致 OK: x86_64"
run_case check "${ok}" "x86_64=${d_x86}" "arm64-v8a=${d_arm}" "armeabi-v7a=${d_v7}"
assert_eq "check: 順序が違っても終了コード 0" "0" "${rc}"

# --- check: 期待値の誤り ---
run_case check "${ok}" "arm64-v8a=${d_v7}" "armeabi-v7a=${d_v7}" "x86_64=${d_x86}"
assert_eq "check: 食い違いは終了コード 1" "1" "${rc}"
assert_contains "check: 食い違いを出す" "${out}" "arm64-v8a のダイジェストが一致しません"
run_case check "${ok}" "arm64-v8a=" "armeabi-v7a=${d_v7}" "x86_64=${d_x86}"
assert_eq "check: 空の期待値は終了コード 1" "1" "${rc}"
assert_contains "check: 空の理由を出す" "${out}" "64 桁の 16 進ではありません"
run_case check "${ok}" "arm64-v8a=${d_arm^^}" "armeabi-v7a=${d_v7}" "x86_64=${d_x86}"
assert_eq "check: 大文字の 16 進は終了コード 1" "1" "${rc}"
run_case check "${ok}" "arm64-v8a=${d_arm:0:63}" "armeabi-v7a=${d_v7}" "x86_64=${d_x86}"
assert_eq "check: 63 桁は終了コード 1" "1" "${rc}"
run_case check "${ok}" "arm64-v8a=${d_arm}" "armeabi-v7a=${d_v7}"
assert_eq "check: ABI の欠けは終了コード 1" "1" "${rc}"
assert_contains "check: 欠けた ABI を出す" "${out}" "x86_64 の期待するダイジェストが指定されていません"
run_case check "${ok}" "${all_args[@]}" "arm64-v8a=${d_arm}"
assert_eq "check: 重複は終了コード 1" "1" "${rc}"
run_case check "${ok}" "${all_args[@]}" "mips=${d_arm}"
assert_eq "check: 許可外の ABI は終了コード 1" "1" "${rc}"
run_case check "${ok}" "arm64-v8a" "armeabi-v7a=${d_v7}" "x86_64=${d_x86}"
assert_eq "check: = の無い引数は終了コード 1" "1" "${rc}"
run_case check "${ok}"
assert_eq "check: 期待値なしは終了コード 1" "1" "${rc}"

# --- check: 受け取ったディレクトリの誤り ---
bad="${work_dir}/extra-abi"
make_jnilibs "${bad}"
mkdir -p "${bad}/x86"
: >"${bad}/x86/libfandhe_gallery.so"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: 対象外の ABI のディレクトリは終了コード 1" "1" "${rc}"
assert_contains "check: 対象外を出す" "${out}" "3 ABI 以外のものがあります: x86"
bad="${work_dir}/extra-file"
make_jnilibs "${bad}"
: >"${bad}/stray.txt"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: 直下の余分なファイルは終了コード 1" "1" "${rc}"
bad="${work_dir}/hidden"
make_jnilibs "${bad}"
: >"${bad}/.hidden"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: 直下の隠しファイルは終了コード 1" "1" "${rc}"
bad="${work_dir}/missing-so"
make_jnilibs "${bad}"
rm "${bad}/armeabi-v7a/libfandhe_gallery.so"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: .so の欠けは終了コード 1" "1" "${rc}"
bad="${work_dir}/missing-abi"
make_jnilibs "${bad}"
rm -rf "${bad}/x86_64"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: ABI のディレクトリの欠けは終了コード 1" "1" "${rc}"
bad="${work_dir}/extra-in-abi"
make_jnilibs "${bad}"
: >"${bad}/x86_64/libextra.so"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: ABI のディレクトリの余分なファイルは終了コード 1" "1" "${rc}"
bad="${work_dir}/symlink"
make_jnilibs "${bad}"
ln -s libfandhe_gallery.so "${bad}/arm64-v8a/link.so"
run_case check "${bad}" "${all_args[@]}"
assert_eq "check: シンボリックリンクは終了コード 1" "1" "${rc}"
assert_contains "check: シンボリックリンクの理由を出す" "${out}" "通常ファイル以外があります"
run_case check "${work_dir}/none" "${all_args[@]}"
assert_eq "check: ディレクトリが無ければ終了コード 1" "1" "${rc}"

# --- サブコマンド ---
run_case
assert_eq "サブコマンドなしは終了コード 1" "1" "${rc}"
run_case verify "${ok}"
assert_eq "不明なサブコマンドは終了コード 1" "1" "${rc}"

if [ "${fail_count}" -ne 0 ]; then
  echo "[jnilibs-digest-test] ${fail_count} 件 NG" >&2
  exit 1
fi
echo "[jnilibs-digest-test] 全ケース OK"

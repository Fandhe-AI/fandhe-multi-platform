#!/usr/bin/env bash
# jniLibs（cargo-ndk `-o` の出力。`<dir>/<abi>/*.so`）の ABI ごとのダイジェストを出す・照合する。
#
# 呼び出し文脈: .github/workflows/ci.yml の android の ABI 別の並列ビルド（.claude/rules/ci.md の runner 方針）。
#   - ABI 別のジョブ（android-so-<abi>）が `print` で自分の ABI のダイジェストをジョブの出力に出し、
#     同じディレクトリを成果物（actions/upload-artifact）として渡す
#   - 組み立てのジョブ（android-build）が成果物を受け取った後に `check` で 3 ABI 分を照合する。
#     ジョブの出力（成果物とは別の経路）と一致しなければ失敗し、ABI 別のジョブが検査した .so と
#     .aab に入れる .so が同じものであることを確かめる
#
# ダイジェストの定義: `<dir>/<abi>/` の下の通常ファイルをすべて（相対パスの C ロケール順）
# `sha256  ./相対パス` の一覧にし、その一覧全体の SHA-256 を取る（64 桁の 16 進、小文字）。
# ファイルの中身・名前・数のどれが変わってもダイジェストが変わる。通常ファイルとディレクトリ以外
# （シンボリックリンク等）があれば失敗する（成果物の受け渡しで扱いが変わるため）。
#
# 使い方:
#   scripts/android/jnilibs-digest.sh print <dir> <abi>
#       <dir>/<abi> のダイジェストを標準出力へ 1 行で出す
#   scripts/android/jnilibs-digest.sh check <dir> <abi>=<digest> [<abi>=<digest> ...]
#       許可する 3 ABI（scripts/android/lib/abis.sh の FANDHE_ANDROID_ALL_ABIS）をちょうど 1 回ずつ
#       指定する。<dir> の ABI のディレクトリが 3 ABI とちょうど一致し、各 ABI のダイジェストが
#       指定した値と一致すれば 0。空・64 桁の 16 進以外の値・ABI の欠けや重複・対象外の ABI は失敗する
#
# 自己チェック: bash scripts/android/tests/jnilibs-digest-test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/abis.sh
. "${script_dir}/lib/abis.sh"

lib_file="libfandhe_gallery.so"
usage="jnilibs-digest.sh print <dir> <abi> | check <dir> <abi>=<digest>..."

log() {
  echo "[jnilibs-digest] $*" >&2
}

fail() {
  echo "[jnilibs-digest] ERROR: $*" >&2
  exit 1
}

# is_allowed_abi <abi>: 許可する 3 ABI のどれかなら 0
is_allowed_abi() {
  case " ${FANDHE_ANDROID_ALL_ABIS} " in
    *" ${1-} "*) [ -n "${1-}" ] ;;
    *) return 1 ;;
  esac
}

# sha256_lines: 標準入力のファイル名（NUL 区切り）ごとに `<sha256>  <名前>` を出す
sha256_lines() {
  if command -v sha256sum >/dev/null 2>&1; then
    xargs -0 sha256sum --
  elif command -v shasum >/dev/null 2>&1; then
    xargs -0 shasum -a 256 --
  else
    fail "sha256sum も shasum も見つかりません"
  fi
}

# sha256_stdin: 標準入力全体の SHA-256（16 進のみ）を出す
sha256_stdin() {
  local out
  if command -v sha256sum >/dev/null 2>&1; then
    out="$(sha256sum)"
  else
    out="$(shasum -a 256)"
  fi
  printf '%s\n' "${out%% *}"
}

# abi_digest <dir> <abi>: <dir>/<abi> のダイジェストを出す
abi_digest() {
  local dir="$1" abi="$2" abi_dir others listing
  is_allowed_abi "${abi}" || fail "許可する ABI（${FANDHE_ANDROID_ALL_ABIS}）ではありません: ${abi}"
  abi_dir="${dir}/${abi}"
  [ -d "${abi_dir}" ] || fail "ABI のディレクトリが見つかりません: ${abi_dir}"
  [ -f "${abi_dir}/${lib_file}" ] || fail "${lib_file} が見つかりません: ${abi_dir}/${lib_file}"
  others="$(cd "${abi_dir}" && find . ! -type f ! -type d -print)"
  [ -z "${others}" ] || fail "${abi_dir} に通常ファイル以外があります: ${others}"
  # 一覧は 1 件以上（上で ${lib_file} を確かめた）。xargs が空で sha256sum を標準入力で呼ぶことはない。
  listing="$(cd "${abi_dir}" && find . -type f -print0 | LC_ALL=C sort -z | sha256_lines)"
  [ -n "${listing}" ] || fail "${abi_dir} のファイル一覧を作れません"
  printf '%s\n' "${listing}" | sha256_stdin
}

[ "$#" -ge 1 ] || fail "サブコマンドを指定してください（使い方: ${usage}）"
cmd="$1"
shift

case "${cmd}" in
  print)
    [ "$#" -eq 2 ] || fail "print には <dir> <abi> を指定してください（使い方: ${usage}）"
    abi_digest "$1" "$2"
    ;;
  check)
    [ "$#" -ge 2 ] || fail "check には <dir> と <abi>=<digest> を指定してください（使い方: ${usage}）"
    dir="$1"
    shift
    [ -d "${dir}" ] || fail "ディレクトリが見つかりません: ${dir}"
    declare -A expected=()
    for pair in "$@"; do
      abi="${pair%%=*}"
      digest="${pair#*=}"
      [ "${abi}" != "${pair}" ] || fail "<abi>=<digest> の形ではありません: ${pair}"
      is_allowed_abi "${abi}" || fail "許可する ABI（${FANDHE_ANDROID_ALL_ABIS}）ではありません: ${abi}"
      [ -z "${expected[${abi}]+set}" ] || fail "ABI が重複しています: ${abi}"
      # 期待値が空（ABI 別のジョブの出力が無い等）・形が違うときは照合せずに失敗する
      [[ "${digest}" =~ ^[0-9a-f]{64}$ ]] || fail "${abi} の期待するダイジェストが 64 桁の 16 進ではありません（空を含む）"
      expected[${abi}]="${digest}"
    done
    for abi in ${FANDHE_ANDROID_ALL_ABIS}; do
      [ -n "${expected[${abi}]+set}" ] || fail "${abi} の期待するダイジェストが指定されていません"
    done
    # 受け取った jniLibs に対象外の ABI のディレクトリ（・ファイル）が無いこと
    for entry in "${dir}"/* "${dir}"/.[!.]*; do
      [ -e "${entry}" ] || [ -L "${entry}" ] || continue
      name="$(basename "${entry}")"
      if [ ! -d "${entry}" ] || [ -L "${entry}" ] || ! is_allowed_abi "${name}"; then
        fail "${dir} に 3 ABI 以外のものがあります: ${name}"
      fi
    done
    for abi in ${FANDHE_ANDROID_ALL_ABIS}; do
      actual="$(abi_digest "${dir}" "${abi}")"
      if [ "${actual}" != "${expected[${abi}]}" ]; then
        fail "${abi} のダイジェストが一致しません（期待: ${expected[${abi}]} / 実際: ${actual}）"
      fi
      log "ダイジェスト一致 OK: ${abi} ${actual}"
    done
    ;;
  *)
    fail "不明なサブコマンドです: ${cmd}（使い方: ${usage}）"
    ;;
esac

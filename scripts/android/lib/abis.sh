#!/usr/bin/env bash
# shellcheck shell=bash
# FANDHE_ANDROID_ABIS（release の cargo-ndk と成果物検証の対象 ABI）の解決。
#
# scripts/android/build-aab.sh と scripts/android/verify-android-artifacts.sh の両方が source し、
# 同じ値から同じ ABI の集合を得る（ビルドした ABI より少ない ABI だけを検証する経路を作らないため）。
# CI（.github/workflows/ci.yml）は ABI 別の 3 ジョブ（android-so-<abi>）がそれぞれ 1 ABI を渡して
# release の .so を並列にビルド・検査し、組み立てのジョブ（android-build）は未設定のまま 3 ABI で
# .aab を組み立てて検証する。PR でも 3 ABI のすべてをビルド・検査する（ABI を絞らない）。
#
# 規則:
# - 許可する ABI は FANDHE_ANDROID_ALL_ABIS の 3 つ。値は空白区切り
# - 未設定・空・空白だけ → 3 ABI（警告なし。組み立てのジョブ・ローカルの既定はこの経路を通る）
# - 許可する集合の外の語（区切りの誤り・glob・改行などを含む）を 1 つでも含む → 3 ABI
#   （一部だけ有効でも絞らない。標準エラーに警告を出す）
# - 出力は FANDHE_ANDROID_ALL_ABIS の並び順・重複なし
#
# 自己チェック: bash scripts/android/tests/android-abis-test.sh

# 許可する ABI（cargo-ndk の -t の表記）。並びは versions.env の RUST_ANDROID_TARGETS と対応させる。
FANDHE_ANDROID_ALL_ABIS="arm64-v8a armeabi-v7a x86_64"

# fandhe_resolve_android_abis <値>
# 標準出力: 解決した ABI（空白区切り）。戻り値は常に 0。
fandhe_resolve_android_abis() {
  local raw="${1-}" token abi selected="" unknown=0
  local -a tokens=()

  # 英小文字・数字・`-`・`_`・空白以外を含む値は、語に分ける前に集合外として扱う
  # （read は 1 行しか読まないため、改行を含む値で後ろの語を取りこぼさないようにする）。
  if [[ ! "${raw}" =~ ^[a-z0-9_\ -]*$ ]]; then
    unknown=1
  else
    # glob 展開を伴わない分割（配列への未クォート代入を使わない）。
    IFS=' ' read -r -a tokens <<<"${raw}"
    # 未設定・空・空白だけ。bash 4.4 未満は set -u で空配列の展開を未定義とみなすため、先に返す。
    if [ "${#tokens[@]}" -eq 0 ]; then
      printf '%s\n' "${FANDHE_ANDROID_ALL_ABIS}"
      return 0
    fi
    for token in "${tokens[@]}"; do
      case " ${FANDHE_ANDROID_ALL_ABIS} " in
        *" ${token} "*) ;;
        *) unknown=1 ;;
      esac
    done
  fi

  if [ "${unknown}" -eq 1 ]; then
    printf '[android-abis] 警告: FANDHE_ANDROID_ABIS に許可外の値が含まれるため、全 ABI（%s）を対象にします: %q\n' \
      "${FANDHE_ANDROID_ALL_ABIS}" "${raw}" >&2
    printf '%s\n' "${FANDHE_ANDROID_ALL_ABIS}"
    return 0
  fi

  for abi in ${FANDHE_ANDROID_ALL_ABIS}; do
    case " ${tokens[*]} " in
      *" ${abi} "*) selected="${selected:+${selected} }${abi}" ;;
    esac
  done
  printf '%s\n' "${selected}"
}

# fandhe_android_abi_triple <ABI>
# 標準出力: 対応する rustup / cargo の triple。許可する集合の外なら何も出さず 1 を返す。
fandhe_android_abi_triple() {
  case "${1-}" in
    arm64-v8a) printf '%s\n' "aarch64-linux-android" ;;
    armeabi-v7a) printf '%s\n' "armv7-linux-androideabi" ;;
    x86_64) printf '%s\n' "x86_64-linux-android" ;;
    *) return 1 ;;
  esac
}

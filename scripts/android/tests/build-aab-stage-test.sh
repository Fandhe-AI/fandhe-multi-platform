#!/usr/bin/env bash
# scripts/android/build-aab.sh の FANDHE_ANDROID_AAB_STAGE（all・so・package）の自己チェック（NDK・実機不要）。
#
# 偽の cargo（`cargo ndk` を含む）・cargo-ndk・gradle と偽の導入先を置き、一時ディレクトリへ写した
# スクリプトを動かす（リポジトリの target/・platforms/ には書かない）。確かめること:
# - so: 対象 ABI の .so だけを jniLibs へ作り、Gradle を呼ばない（CI の ABI 別のジョブ）
# - package: cargo を呼ばず、jniLibs を消さずに Gradle で .aab を組み立てる（CI の組み立てのジョブ）。
#   jniLibs が無い・ABI の .so の欠け・対象外の ABI のディレクトリでは Gradle の前に失敗する
# - all（既定）: 従来どおり cargo と Gradle を続けて呼ぶ。不明な値は拒否する
# 実物の cargo-ndk・Gradle での動作は CI の android クロスビルドで確かめる。
# assert_eq / assert_contains 様式・jq 非依存の方針を measure-frame-drop-rate-test.sh に揃える。
#
# 使い方: bash scripts/android/tests/build-aab-stage-test.sh
set -euo pipefail

# 呼び出し元の環境の値でケースが変わらないようにする
unset FANDHE_ANDROID_ABIS FANDHE_ANDROID_AAB_STAGE FANDHE_ANDROID_KEYSTORE FANDHE_ANDROID_KEYSTORE_PASSWORD

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
src_dir="${script_dir}/.."

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

fail_count=0

assert_eq() {
  local desc="$1" expected="$2" actual="$3"
  if [[ "${expected}" != "${actual}" ]]; then
    echo "[build-aab-stage-test] NG: ${desc}（期待: ${expected} / 実際: ${actual}）" >&2
    fail_count=$((fail_count + 1))
  else
    echo "[build-aab-stage-test] OK: ${desc}"
  fi
}

assert_contains() {
  local desc="$1" haystack="$2" pattern="$3"
  if grep -qE -- "${pattern}" <<<"${haystack}"; then
    echo "[build-aab-stage-test] OK: ${desc}"
  else
    echo "[build-aab-stage-test] NG: ${desc}（${pattern} が見つかりません: ${haystack}）" >&2
    fail_count=$((fail_count + 1))
  fi
}

if ! command -v python3 >/dev/null 2>&1; then
  echo "[build-aab-stage-test] SKIP: python3 が見つかりません（偽の Gradle が .aab を作るのに使う）"
  exit 0
fi

# --- 一時リポジトリ（スクリプトが参照するファイルだけを写す） ---
repo="${work_dir}/repo"
mkdir -p "${repo}/scripts/android/lib" "${repo}/scripts/build" "${repo}/platforms/android"
cp "${src_dir}/build-aab.sh" "${src_dir}/android-env.sh" "${src_dir}/versions.env" "${repo}/scripts/android/"
cp "${src_dir}/lib/abis.sh" "${repo}/scripts/android/lib/"
# gallery の設定の生成（cargo fandhe gen）は本テストの対象外のため何もしない
printf '#!/usr/bin/env bash\nexit 0\n' >"${repo}/scripts/build/gen-gallery.sh"
chmod +x "${repo}/scripts/build/gen-gallery.sh"
target_script="${repo}/scripts/android/build-aab.sh"
jnilibs="${repo}/target/android/jniLibs"
aab_path="${repo}/platforms/android/app/build/outputs/bundle/release/app-release.aab"

# --- 偽の導入先（android-env.sh が versions.env から導く JAVA_HOME・NDK・GRADLE_HOME） ---
android_root="${work_dir}/android"
# version_of <変数名>: versions.env の値を出す（呼び出し側の環境へ versions.env を読み込まない）
version_of() {
  (
    # shellcheck source=../versions.env
    # shellcheck disable=SC1091
    . "${repo}/scripts/android/versions.env"
    printf '%s\n' "${!1}"
  )
}
jdk_dir="$(version_of JDK_EXTRACTED_DIR)"
ndk_revision="$(version_of NDK_REVISION)"
gradle_version="$(version_of GRADLE_VERSION)"
[ -n "${jdk_dir}" ] && [ -n "${ndk_revision}" ] && [ -n "${gradle_version}" ] || {
  echo "[build-aab-stage-test] versions.env の値を読めません" >&2
  exit 1
}
mkdir -p "${android_root}/jdk/${jdk_dir}/bin" "${android_root}/sdk/ndk/${ndk_revision}"
gradle_bin="${android_root}/gradle/gradle-${gradle_version}/bin"
mkdir -p "${gradle_bin}"

# 偽の gradle: `-PfandheAndroidAbis=` の ABI（abiFilters 相当）の .so を jniLibs から .aab へ収める。
# 呼び出しの引数は FAKE_GRADLE_LOG に追記する。
cat >"${gradle_bin}/gradle" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >>"${FAKE_GRADLE_LOG}"
project="" abis=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -p) project="$2"; shift ;;
    -PfandheAndroidAbis=*) abis="${1#-PfandheAndroidAbis=}" ;;
  esac
  shift
done
repo="$(cd "${project}/../.." && pwd)"
stage="$(mktemp -d)"
mkdir -p "${stage}/base/manifest"
: >"${stage}/base/manifest/AndroidManifest.xml"
IFS=, read -r -a list <<<"${abis}"
for abi in "${list[@]}"; do
  mkdir -p "${stage}/base/lib/${abi}"
  cp "${repo}/target/android/jniLibs/${abi}/libfandhe_gallery.so" "${stage}/base/lib/${abi}/"
done
out="${project}/app/build/outputs/bundle/release/app-release.aab"
mkdir -p "$(dirname "${out}")"
rm -f "${out}"
(cd "${stage}" && python3 -m zipfile -c "${out}" base)
rm -rf "${stage}"
EOF
chmod +x "${gradle_bin}/gradle"

# 偽の cargo / cargo-ndk: `cargo ndk -t <abi>... -o <dir> build ...` で <dir>/<abi>/libfandhe_gallery.so を作る。
fake_bin="${work_dir}/bin"
mkdir -p "${fake_bin}"
cat >"${fake_bin}/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[ "${1:-}" = "ndk" ] || exit 0
shift
echo "$*" >>"${FAKE_CARGO_LOG}"
abis=() out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -t) abis+=("$2"); shift ;;
    -o) out="$2"; shift ;;
  esac
  shift
done
for abi in "${abis[@]}"; do
  mkdir -p "${out}/${abi}"
  printf 'so-%s\n' "${abi}" >"${out}/${abi}/libfandhe_gallery.so"
done
EOF
printf '#!/usr/bin/env bash\nexit 0\n' >"${fake_bin}/cargo-ndk"
chmod +x "${fake_bin}/cargo" "${fake_bin}/cargo-ndk"

export FANDHE_ANDROID_ROOT="${android_root}"
export FAKE_CARGO_LOG="${work_dir}/cargo.log"
export FAKE_GRADLE_LOG="${work_dir}/gradle.log"
base_path="${fake_bin}:${PATH}"

# make_jnilibs <ABI...>: 受け取った成果物に相当する jniLibs を作り直す
make_jnilibs() {
  local abi
  rm -rf "${jnilibs}"
  for abi in "$@"; do
    mkdir -p "${jnilibs}/${abi}"
    printf 'received-%s\n' "${abi}" >"${jnilibs}/${abi}/libfandhe_gallery.so"
  done
}

# run_case: 終了コードと出力（stdout+stderr）を rc / out に入れる（環境変数は呼び出し側で前置する）
rc=0
out=""
run_case() {
  : >"${FAKE_CARGO_LOG}"
  : >"${FAKE_GRADLE_LOG}"
  rm -f "${aab_path}"
  set +e
  out="$(cd "${work_dir}" && PATH="${base_path}" bash "${target_script}" 2>&1)"
  rc=$?
  set -e
}

# --- ケース 1: so（ABI 別のジョブ）は対象 ABI の .so だけを作り、Gradle を呼ばない ---
make_jnilibs x86_64
FANDHE_ANDROID_AAB_STAGE=so FANDHE_ANDROID_ABIS=arm64-v8a run_case
assert_eq "ケース 1: 終了コード 0" "0" "${rc}"
assert_contains "ケース 1: arm64-v8a だけをビルドする" "$(cat "${FAKE_CARGO_LOG}")" "^-t arm64-v8a --platform "
assert_eq "ケース 1: Gradle を呼ばない" "" "$(cat "${FAKE_GRADLE_LOG}")"
assert_eq "ケース 1: jniLibs は作り直して arm64-v8a だけ" "arm64-v8a" "$(ls "${jnilibs}")"
assert_eq "ケース 1: .aab を作らない" "0" "$([ -f "${aab_path}" ] && echo 1 || echo 0)"

# --- ケース 2: package（組み立てのジョブ）は cargo を呼ばず、受け取った jniLibs で .aab を作る ---
make_jnilibs arm64-v8a armeabi-v7a x86_64
FANDHE_ANDROID_AAB_STAGE=package run_case
assert_eq "ケース 2: 終了コード 0" "0" "${rc}"
assert_eq "ケース 2: cargo を呼ばない" "" "$(cat "${FAKE_CARGO_LOG}")"
assert_contains "ケース 2: 3 ABI で Gradle を呼ぶ" "$(cat "${FAKE_GRADLE_LOG}")" "-PfandheAndroidAbis=arm64-v8a,armeabi-v7a,x86_64"
assert_contains "ケース 2: .aab の 3 ABI の収載を確かめる" "${out}" "base/lib/x86_64/libfandhe_gallery.so 収載確認 OK"
assert_eq "ケース 2: 受け取った jniLibs を消さない" "received-armeabi-v7a" "$(cat "${jnilibs}/armeabi-v7a/libfandhe_gallery.so")"

# --- ケース 3: package で 1 ABI の .so が無い ---
make_jnilibs arm64-v8a armeabi-v7a
FANDHE_ANDROID_AAB_STAGE=package run_case
assert_eq "ケース 3: x86_64 の .so が無ければ終了コード 1" "1" "${rc}"
assert_contains "ケース 3: 欠けた .so を出す" "${out}" ".so が見つかりません: .*/x86_64/libfandhe_gallery.so"
assert_eq "ケース 3: Gradle を呼ばない" "" "$(cat "${FAKE_GRADLE_LOG}")"

# --- ケース 4: package で対象外の ABI のディレクトリがある ---
make_jnilibs arm64-v8a armeabi-v7a x86_64 x86
FANDHE_ANDROID_AAB_STAGE=package run_case
assert_eq "ケース 4: 対象外の ABI があれば終了コード 1" "1" "${rc}"
assert_contains "ケース 4: 理由を出す" "${out}" "対象外の ABI（x86）があります"
assert_eq "ケース 4: Gradle を呼ばない" "" "$(cat "${FAKE_GRADLE_LOG}")"
make_jnilibs arm64-v8a armeabi-v7a x86_64
FANDHE_ANDROID_AAB_STAGE=package FANDHE_ANDROID_ABIS=arm64-v8a run_case
assert_eq "ケース 4b: 対象 ABI より広い jniLibs は終了コード 1" "1" "${rc}"

# --- ケース 5: package で jniLibs が無い ---
rm -rf "${jnilibs}"
FANDHE_ANDROID_AAB_STAGE=package run_case
assert_eq "ケース 5: jniLibs が無ければ終了コード 1" "1" "${rc}"
assert_contains "ケース 5: 理由を出す" "${out}" "jniLibs が見つかりません"

# --- ケース 6: 既定（all）は cargo と Gradle を続けて呼ぶ ---
run_case
assert_eq "ケース 6: 終了コード 0" "0" "${rc}"
assert_contains "ケース 6: 3 ABI をビルドする" "$(cat "${FAKE_CARGO_LOG}")" "^-t arm64-v8a -t armeabi-v7a -t x86_64 "
assert_contains "ケース 6: Gradle を呼ぶ" "$(cat "${FAKE_GRADLE_LOG}")" ":app:bundleRelease"
assert_eq "ケース 6: .aab を作る" "1" "$([ -f "${aab_path}" ] && echo 1 || echo 0)"

# --- ケース 7: 不明な段は拒否する ---
FANDHE_ANDROID_AAB_STAGE=bogus run_case
assert_eq "ケース 7: 不明な値は終了コード 1" "1" "${rc}"
assert_contains "ケース 7: 理由を出す" "${out}" "FANDHE_ANDROID_AAB_STAGE は all・so・package のいずれか"
assert_eq "ケース 7: cargo を呼ばない" "" "$(cat "${FAKE_CARGO_LOG}")"

if [ "${fail_count}" -ne 0 ]; then
  echo "[build-aab-stage-test] ${fail_count} 件 NG" >&2
  exit 1
fi
echo "[build-aab-stage-test] 全ケース OK"

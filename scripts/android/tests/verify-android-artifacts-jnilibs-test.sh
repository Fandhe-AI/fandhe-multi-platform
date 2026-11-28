#!/usr/bin/env bash
# scripts/android/verify-android-artifacts.sh の `--jnilibs` の自己チェック（NDK・実機不要）。
#
# 偽の cargo（`cargo ndk` を含む）・cargo-ndk・llvm-nm を PATH と偽の導入先に置き、
# 一時ディレクトリへ写したスクリプトを動かす（リポジトリの target/ には書かない）。
# 確かめること:
# - `--jnilibs` の成功経路では fandhe-core だけをビルドし、fandhe-gallery を作り直さない
# - `--jnilibs` の失敗経路（ディレクトリ・ABI 別の .so・固定シンボル・llvm-nm・fandhe-core の
#   rlib の欠け、`--release` なし、値なし）がどれも非 0 で終わる（fail-closed）
# - 省略時は従来どおり fandhe-gallery も専用の target-dir で作り直す
# 実物の .so から llvm-nm が固定シンボルを拾えることは、CI の android クロスビルドで確かめる。
# assert_eq / assert_contains 様式・jq 非依存の方針を measure-frame-drop-rate-test.sh に揃える。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
src_dir="${script_dir}/.."

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

fail_count=0

assert_eq() {
  local desc="$1" expected="$2" actual="$3"
  if [[ "${expected}" != "${actual}" ]]; then
    echo "[verify-android-artifacts-jnilibs-test] NG: ${desc}（期待: ${expected} / 実際: ${actual}）" >&2
    fail_count=$((fail_count + 1))
  else
    echo "[verify-android-artifacts-jnilibs-test] OK: ${desc}"
  fi
}

assert_contains() {
  local desc="$1" haystack="$2" pattern="$3"
  if grep -qE -- "${pattern}" <<<"${haystack}"; then
    echo "[verify-android-artifacts-jnilibs-test] OK: ${desc}"
  else
    echo "[verify-android-artifacts-jnilibs-test] NG: ${desc}（${pattern} が見つかりません: ${haystack}）" >&2
    fail_count=$((fail_count + 1))
  fi
}

assert_not_contains() {
  local desc="$1" haystack="$2" pattern="$3"
  if grep -qE -- "${pattern}" <<<"${haystack}"; then
    echo "[verify-android-artifacts-jnilibs-test] NG: ${desc}（${pattern} が含まれています: ${haystack}）" >&2
    fail_count=$((fail_count + 1))
  else
    echo "[verify-android-artifacts-jnilibs-test] OK: ${desc}"
  fi
}

# --- 一時リポジトリ（スクリプトが参照する 3 ファイルだけを写す） ---
repo="${work_dir}/repo"
mkdir -p "${repo}/scripts/android"
cp "${src_dir}/verify-android-artifacts.sh" "${src_dir}/android-env.sh" "${src_dir}/versions.env" "${repo}/scripts/android/"
target_script="${repo}/scripts/android/verify-android-artifacts.sh"

ndk_revision="$(
  # shellcheck source=../versions.env
  # shellcheck disable=SC1091
  . "${repo}/scripts/android/versions.env"
  # shellcheck disable=SC2153 # versions.env が定義する
  echo "${NDK_REVISION}"
)"
android_root="${work_dir}/android"
ndk_bin="${android_root}/sdk/ndk/${ndk_revision}/toolchains/llvm/prebuilt/linux-x86_64/bin"
mkdir -p "${ndk_bin}"

# 偽の llvm-nm: .so の中身（`<addr> T <symbol>` の行）をそのまま出す。FAKE_NM_FAIL=1 で失敗する。
cat >"${ndk_bin}/llvm-nm" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[ "${FAKE_NM_FAIL:-0}" = "1" ] && { echo "fake llvm-nm: failure" >&2; exit 1; }
so="${!#}"
cat "${so}"
EOF
chmod +x "${ndk_bin}/llvm-nm"

good_symbols() {
  cat <<'EOF'
0000000000001000 T android_main
0000000000002000 T Java_com_fandhe_platform_ShareReceiveHelper_nativeOnShareReceived
0000000000003000 T Java_com_fandhe_platform_CameraCaptureHelper_nativeOnCameraResult
0000000000004000 T Java_com_fandhe_platform_DocumentScanHelper_nativeOnDocumentScanResult
EOF
}

# 偽の cargo / cargo-ndk: `cargo ndk ... build -p <pkg>... --target-dir <dir> [--release]` を解釈し、
# -p ごとの成果物（fandhe-core は rlib、fandhe-gallery は固定シンボル入りの .so）を作る。
# 呼び出しの引数は FAKE_CARGO_LOG に追記する。FAKE_SKIP_CORE_RLIB=1 で fandhe-core の rlib を作らない。
fake_bin="${work_dir}/bin"
mkdir -p "${fake_bin}"
cat >"${fake_bin}/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[ "${1:-}" = "ndk" ] || exit 0
shift
echo "$*" >>"${FAKE_CARGO_LOG}"
abis=() pkgs=() target_dir="" profile="debug"
while [ "$#" -gt 0 ]; do
  case "$1" in
    -t) abis+=("$2"); shift ;;
    -p) pkgs+=("$2"); shift ;;
    --target-dir) target_dir="$2"; shift ;;
    --release) profile="release" ;;
  esac
  shift
done
for abi in "${abis[@]}"; do
  case "${abi}" in
    arm64-v8a) triple=aarch64-linux-android ;;
    armeabi-v7a) triple=armv7-linux-androideabi ;;
    x86_64) triple=x86_64-linux-android ;;
    *) echo "fake cargo: unknown abi ${abi}" >&2; exit 1 ;;
  esac
  out="${target_dir}/${triple}/${profile}"
  mkdir -p "${out}"
  for pkg in "${pkgs[@]}"; do
    case "${pkg}" in
      fandhe-core)
        # 前のケースの rlib を残さない（一時ディレクトリの中だけ）
        rm -f "${out}/libfandhe_core.rlib"
        [ "${FAKE_SKIP_CORE_RLIB:-0}" = "1" ] || : >"${out}/libfandhe_core.rlib"
        ;;
      fandhe-gallery) printf '%s\n' "${FAKE_GOOD_SYMBOLS}" >"${out}/libfandhe_gallery.so" ;;
    esac
  done
done
EOF
cat >"${fake_bin}/cargo-ndk" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "${fake_bin}/cargo" "${fake_bin}/cargo-ndk"

FAKE_GOOD_SYMBOLS="$(good_symbols)"
export FAKE_GOOD_SYMBOLS
export FANDHE_ANDROID_ROOT="${android_root}"
export FAKE_CARGO_LOG="${work_dir}/cargo.log"
base_path="${fake_bin}:${PATH}"

# build-aab.sh の出力に相当する jniLibs を作る（各 ABI に固定シンボル入りの .so）
make_jnilibs() {
  local dir="$1"
  local abi
  for abi in arm64-v8a armeabi-v7a x86_64; do
    mkdir -p "${dir}/${abi}"
    good_symbols >"${dir}/${abi}/libfandhe_gallery.so"
  done
}

# run_case <名前> <引数...>: 終了コードと出力（stdout+stderr）を rc / out に入れる
rc=0
out=""
run_case() {
  : >"${FAKE_CARGO_LOG}"
  set +e
  out="$(cd "${work_dir}" && PATH="${base_path}" bash "${target_script}" "$@" 2>&1)"
  rc=$?
  set -e
}

# --- ケース 1: --jnilibs の成功経路（陽性の対照。fandhe-gallery を作り直さない） ---
jl="${work_dir}/jl-ok"
make_jnilibs "${jl}"
run_case --release --jnilibs "${jl}"
assert_eq "ケース 1: 終了コード 0" "0" "${rc}"
assert_contains "ケース 1: jniLibs の .so を検査する" "${out}" "シンボル確認 OK: ${jl}/x86_64/libfandhe_gallery.so"
cargo_log="$(cat "${FAKE_CARGO_LOG}")"
assert_contains "ケース 1: fandhe-core を 3 ABI でビルドする" "${cargo_log}" "-t arm64-v8a -t armeabi-v7a -t x86_64 .*-p fandhe-core .*--release"
assert_not_contains "ケース 1: fandhe-gallery を作り直さない" "${cargo_log}" "fandhe-gallery"

# --- ケース 2: --jnilibs のディレクトリが無い ---
run_case --release --jnilibs "${work_dir}/no-such-dir"
assert_eq "ケース 2: ディレクトリが無ければ終了コード 1" "1" "${rc}"
assert_contains "ケース 2: 理由を出す" "${out}" "ディレクトリが見つかりません"

# --- ケース 3: 1 ABI の .so が無い ---
jl="${work_dir}/jl-missing-abi"
make_jnilibs "${jl}"
mv "${jl}/x86_64/libfandhe_gallery.so" "${jl}/x86_64/libfandhe_gallery.so.bak"
run_case --release --jnilibs "${jl}"
assert_eq "ケース 3: x86_64 の .so が無ければ終了コード 1" "1" "${rc}"
assert_contains "ケース 3: 欠けた .so を出す" "${out}" "期待した .so が見つからない: ${jl}/x86_64/libfandhe_gallery.so"

# --- ケース 4: 固定シンボルの 1 つが無い（ABI ごとに 1 つずつ欠かす） ---
for sym in android_main nativeOnShareReceived nativeOnCameraResult nativeOnDocumentScanResult; do
  jl="${work_dir}/jl-no-${sym}"
  make_jnilibs "${jl}"
  good_symbols | grep -v -- "${sym}" >"${jl}/armeabi-v7a/libfandhe_gallery.so"
  run_case --release --jnilibs "${jl}"
  assert_eq "ケース 4: ${sym} が無ければ終了コード 1" "1" "${rc}"
  assert_contains "ケース 4: ${sym} の欠けを出す" "${out}" "armeabi-v7a/libfandhe_gallery.so に .*の定義がありません"
done

# --- ケース 5: Java_com_fandhe_platform_* が 1 つも無い（android_main だけ） ---
jl="${work_dir}/jl-no-jni"
make_jnilibs "${jl}"
good_symbols | grep -- ' android_main$' >"${jl}/arm64-v8a/libfandhe_gallery.so"
run_case --release --jnilibs "${jl}"
assert_eq "ケース 5: JNI のシンボルが無ければ終了コード 1" "1" "${rc}"
assert_contains "ケース 5: 理由を出す" "${out}" "Java_com_fandhe_platform_\\* の定義がありません"

# --- ケース 6: 空の .so（llvm-nm が何も出さない） ---
jl="${work_dir}/jl-empty"
make_jnilibs "${jl}"
: >"${jl}/arm64-v8a/libfandhe_gallery.so"
run_case --release --jnilibs "${jl}"
assert_eq "ケース 6: シンボルが空なら終了コード 1" "1" "${rc}"

# --- ケース 7: llvm-nm が失敗する ---
jl="${work_dir}/jl-nm-fail"
make_jnilibs "${jl}"
FAKE_NM_FAIL=1 run_case --release --jnilibs "${jl}"
assert_eq "ケース 7: llvm-nm が失敗すれば非 0" "1" "$([ "${rc}" -ne 0 ] && echo 1 || echo 0)"

# --- ケース 8: llvm-nm が無い ---
mv "${ndk_bin}/llvm-nm" "${ndk_bin}/llvm-nm.bak"
run_case --release --jnilibs "${work_dir}/jl-ok"
# llvm-nm の探索（ls | head）は見つからないと pipefail で止まるため、理由の行は出ないことがある。終了コードだけ見る
assert_eq "ケース 8: llvm-nm が無ければ非 0" "1" "$([ "${rc}" -ne 0 ] && echo 1 || echo 0)"
assert_not_contains "ケース 8: シンボル確認まで進まない" "${out}" "シンボル確認 OK"
mv "${ndk_bin}/llvm-nm.bak" "${ndk_bin}/llvm-nm"

# --- ケース 9: fandhe-core の rlib ができない ---
FAKE_SKIP_CORE_RLIB=1 run_case --release --jnilibs "${work_dir}/jl-ok"
assert_eq "ケース 9: fandhe-core の rlib が無ければ終了コード 1" "1" "${rc}"
assert_contains "ケース 9: 欠けた rlib を出す" "${out}" "期待したビルド成果物が見つからない: .*libfandhe_core\\.rlib"

# --- ケース 10: --release なし / 値なし ---
run_case --jnilibs "${work_dir}/jl-ok"
assert_eq "ケース 10a: --release なしは終了コード 1" "1" "${rc}"
assert_contains "ケース 10a: 理由を出す" "${out}" "--release と併用してください"
run_case --release --jnilibs
assert_eq "ケース 10b: 値なしは終了コード 1" "1" "${rc}"
assert_contains "ケース 10b: 理由を出す" "${out}" "ディレクトリを指定してください"

# --- ケース 11: 省略時は従来どおり fandhe-gallery も作り直して検査する ---
run_case --release
assert_eq "ケース 11: 終了コード 0" "0" "${rc}"
cargo_log="$(cat "${FAKE_CARGO_LOG}")"
assert_contains "ケース 11: fandhe-core と fandhe-gallery を作り直す" "${cargo_log}" "-p fandhe-core -p fandhe-gallery .*--target-dir ${repo}/target/android-verify"
assert_contains "ケース 11: 作り直した .so を検査する" "${out}" "シンボル確認 OK: ${repo}/target/android-verify/x86_64-linux-android/release/libfandhe_gallery.so"

if [ "${fail_count}" -ne 0 ]; then
  echo "[verify-android-artifacts-jnilibs-test] ${fail_count} 件 NG" >&2
  exit 1
fi
echo "[verify-android-artifacts-jnilibs-test] 全ケース OK"

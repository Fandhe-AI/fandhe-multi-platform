#!/usr/bin/env bash
# verify-android-artifacts.sh: Android 向けクロスビルド成果物の生成確認（TASK-1.5-S3 / REQ-1）。
# rustup ターゲット追加・cargo ndk 呼び出しを自己完結で行う（build-android.sh との cargo-ndk 引数の
# 二重管理は未解消。out-of-scope-tracking.md に記録）。fandhe-core は rlib、fandhe-gallery は対象 ABI 分の
# libfandhe_gallery.so を検証する（package ごとに成果物種別が違うため単一ループで両方を処理する）。
#
# `--aab`: build-aab.sh が生成した platforms/android/app/build/outputs/bundle/release/app-release.aab を
# 独立に事後検証する（zip 構造・AndroidManifest.xml 収載・対象 ABI 分の .so 収載）。build-aab.sh も同様の
# 検証を内蔵するが、別プロセス・別タイミング（CI の別ステップ、異常系確認等）から再検証できるよう
# 検証ロジックだけを本スクリプトに置く。事前に build-aab.sh の実行が必要（未生成時は案内付きで非 0 終了）。
#
# `--jnilibs <dir>`: fandhe-gallery を作り直さず、build-aab.sh が `cargo ndk -o` で書き出した jniLibs
# （`<dir>/<abi>/libfandhe_gallery.so`。.aab に収載されるのと同じ実物）の対象 ABI 分の存在と固定シンボルを
# 検査する（PR の CI の所要時間短縮）。fandhe-core の rlib は専用 target-dir で `-p fandhe-core` だけ
# ビルドして確かめる。`--release` と併用し（jniLibs は build-aab.sh の release ビルドの出力のため）、
# ディレクトリ・ABI 別の .so・llvm-nm のどれかが無ければ失敗する
# （fail-closed）。省略時（main への push・ローカルの既定）は fandhe-core と fandhe-gallery を専用の
# target-dir で作り直して検証する。
#
# `--no-build`（`--jnilibs` と併用）: cargo を呼ばず、jniLibs の対象 ABI 分の .so の存在・固定シンボル
# （と `--aab`）だけを検査する。CI の組み立てのジョブが、ABI 別のジョブ（android-so-<abi>）から受け取った
# .so の再検査に使う。fandhe-core の rlib と作り直しの検証は ABI 別のジョブが行い、ここでは繰り返さない。
#
# 対象 ABI（FANDHE_ANDROID_ABIS、空白区切り）: build-aab.sh と同じ scripts/android/lib/abis.sh で解決する。
# 許可集合は arm64-v8a・armeabi-v7a・x86_64 で、未設定・空・集合外を含むときは 3 ABI に倒す。ビルドより
# 狭い ABI で検証しないよう、`--jnilibs` のディレクトリと `.aab` に対象外の ABI があれば失敗する。
#
# 呼び出し元: ローカル開発者と .github/workflows/ci.yml。ABI 別の android-so-<abi> ジョブは
# FANDHE_ANDROID_ABIS=<abi> で `.so` を検証（PR は `--release --jnilibs`、main への push は `--release`）、
# 組み立ての android-build ジョブは build-aab.sh の後段で `--release --aab --jnilibs target/android/jniLibs
# --no-build`（3 ABI）を行う。前提: scripts/android/setup-android-env.sh 実行済み。冪等・set -euo pipefail。
# 自己チェック（NDK 不要）: bash scripts/android/tests/verify-android-artifacts-jnilibs-test.sh と
# android-abis-test.sh（偽の cargo / cargo-ndk / llvm-nm で失敗経路を確かめる）。
#
# 使い方: scripts/android/verify-android-artifacts.sh [--release] [--aab] [--jnilibs <dir> [--no-build]]
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"

log() {
  echo "[verify-android-artifacts] $*"
}

fail() {
  echo "[verify-android-artifacts] ERROR: $*" >&2
  exit 1
}

usage="verify-android-artifacts.sh [--release] [--aab] [--jnilibs <dir> [--no-build]]"
release=0
aab=0
no_build=0
jnilibs_dir=""
# --release / --aab / --jnilibs / --no-build はどの順序で渡しても解釈できるよう単純な走査で処理する。
while [ "$#" -gt 0 ]; do
  case "$1" in
    --release) release=1 ;;
    --aab) aab=1 ;;
    --no-build) no_build=1 ;;
    --jnilibs)
      [ "$#" -ge 2 ] && [ -n "$2" ] || fail "--jnilibs にはディレクトリを指定してください（使い方: ${usage}）"
      jnilibs_dir="$2"
      shift
      ;;
    *) fail "不明な引数です: $1（使い方: ${usage}）" ;;
  esac
  shift
done

if [ -n "${jnilibs_dir}" ]; then
  [ "${release}" -eq 1 ] || fail "--jnilibs は --release と併用してください（jniLibs は build-aab.sh の release ビルドの出力です）"
  [ -d "${jnilibs_dir}" ] || fail "--jnilibs のディレクトリが見つかりません: ${jnilibs_dir}（先に bash scripts/android/build-aab.sh を実行してください）"
  jnilibs_dir="$(cd "${jnilibs_dir}" && pwd)"
fi
if [ "${no_build}" -eq 1 ] && [ -z "${jnilibs_dir}" ]; then
  fail "--no-build は --jnilibs と併用してください（検査する .so の置き場が要ります）"
fi
profile="debug"
if [ "${release}" -eq 1 ]; then
  profile="release"
fi

# android-env.sh が versions.env の読み込みと ANDROID_NDK_HOME 等の export を行う
# （cargo-ndk は ANDROID_NDK_HOME からしか NDK を発見できないため必須の前提）。
# shellcheck source=android-env.sh
# shellcheck disable=SC1091
. "${script_dir}/android-env.sh"
# FANDHE_ANDROID_ABIS の解決（build-aab.sh と共有）。
# shellcheck source=lib/abis.sh
. "${script_dir}/lib/abis.sh"

# --no-build は cargo を呼ばないため、cargo・cargo-ndk の有無を問わない（NDK の llvm-nm は下で必須）。
if [ "${no_build}" -eq 0 ]; then
  command -v cargo >/dev/null 2>&1 || fail "cargo が見つかりません"
  command -v cargo-ndk >/dev/null 2>&1 || fail "cargo-ndk が見つかりません（scripts/android/setup-android-env.sh を先に実行してください）"
fi
[ -d "${ANDROID_NDK_HOME}" ] \
  || fail "ANDROID_NDK_HOME（${ANDROID_NDK_HOME}）が見つかりません。scripts/android/setup-android-env.sh を先に実行してください"

# 検証対象パッケージ・ABI・成果物名。
# fandhe-core: 共通コア（#![forbid(unsafe_code)]・プラットフォーム非依存）の rlib のみ。
# fandhe-gallery: crate-type = ["cdylib", "rlib"]。cdylib（libfandhe_gallery.so）を生成する。
# 本スクリプトは cdylib/rlib の生成確認だけが責務のため、`[[bin]] fandhe-gallery-desktop`
# （src/main.rs。Android では no-op）をビルド対象から除外する --lib を cargo ndk 呼び出しで明示する。
# package を追加する場合は package_artifact_suffixes にも同名キーで成果物種別
# （rlib / so、スペース区切りで複数可）を追加する。
packages="fandhe-core fandhe-gallery"
# --jnilibs 指定時は fandhe-gallery を作り直さず、build-aab.sh の jniLibs の実物を下で検査する。
if [ -n "${jnilibs_dir}" ]; then
  packages="fandhe-core"
fi
declare -A package_artifact_suffixes=(
  [fandhe-core]="rlib"
  [fandhe-gallery]="so"
)
# 対象 ABI（cargo-ndk -t 引数）と rustup/cargo の triple。
# ABI は FANDHE_ANDROID_ABIS を lib/abis.sh で解決したもの（build-aab.sh と同じ集合）。
# ABI 表記（arm64-v8a 等）は cargo-ndk 固有であり versions.env には対応表現が
# 存在しないため、ABI から triple への対応は lib/abis.sh に置き、各 triple が versions.env の
# RUST_ANDROID_TARGETS（単一の SSOT。android-env.sh が set -a 付きで source 済み）に
# 含まれることをここで確かめる。
: "${RUST_ANDROID_TARGETS:?RUST_ANDROID_TARGETS が未設定です（android-env.sh の source に失敗している可能性）}"
abis="$(fandhe_resolve_android_abis "${FANDHE_ANDROID_ABIS-}")"
[ -n "${abis}" ] || fail "対象 ABI を解決できません"
triples=""
for abi in ${abis}; do
  triple="$(fandhe_android_abi_triple "${abi}")" || fail "ABI ${abi} の triple が分かりません"
  case " ${RUST_ANDROID_TARGETS} " in
    *" ${triple} "*) ;;
    *) fail "ABI ${abi} の triple ${triple} が RUST_ANDROID_TARGETS（${RUST_ANDROID_TARGETS}）にありません" ;;
  esac
  triples="${triples:+${triples} }${triple}"
done
log "対象 ABI: ${abis}"
# Android 最小 API レベル（versions.env の ANDROID_MIN_API が SSOT。build-android.sh と同じ参照方法）。
: "${ANDROID_MIN_API:?ANDROID_MIN_API が未設定です（android-env.sh の source に失敗している可能性）}"
android_min_api="${ANDROID_MIN_API}"

cd "${repo_root}"

# release 検証ビルドはメインの `target/` を共有せず、`--target-dir` で専用ディレクトリ
# （`target/android-verify`）に隔離する。CI で `target/<triple>/release/libfandhe_core.rlib` が見つからない
# 事象があり（fandhe-core は fandhe-gallery の依存でもあり、直前の build-aab.sh の呼び出しが `target/` に
# 行った処理の影響と推測されるが、CI でしか再現せず原因は未特定）、他ステップの cargo 呼び出しが触れない
# ディレクトリなら本スクリプトが要求した `-p` 対象のビルド結果だけが確実に uplift されるため。
# 初回は実コンパイルで数分かかるが（fandhe-gallery は eframe/egui 等の重い依存を含む）、
# 2 回目以降は `target/android-verify` がキャッシュとして機能し、冪等性は保たれる。
verify_target_dir="${repo_root}/target/android-verify"

# --- cargo-ndk 呼び出し（全 package を単一呼び出しで --lib ビルド） ---
# 対象 ABI を一括ビルド（-t 複数指定）し、その後 triple ごとに成果物の存在を検証する。
# `fandhe-core` と `fandhe-gallery` を同一 cargo 呼び出しの `-p` root unit として一緒にビルドする
# （cargo-ndk の呼び出し回数を減らすため）。
# --no-build のときはビルドも成果物の存在検証も行わない（ABI 別の CI ジョブが行う。冒頭コメント参照）。
if [ "${no_build}" -eq 0 ]; then
  declare -a cargo_ndk_args=()
  for abi in ${abis}; do
    cargo_ndk_args+=(-t "${abi}")
  done
  cargo_ndk_args+=(--platform "${android_min_api}" build)
  for package in ${packages}; do
    cargo_ndk_args+=(-p "${package}")
  done
  cargo_ndk_args+=(--lib --target-dir "${verify_target_dir}")
  if [ "${release}" -eq 1 ]; then
    cargo_ndk_args+=(--release)
  fi

  log "cargo ndk ${cargo_ndk_args[*]}"
  cargo ndk "${cargo_ndk_args[@]}"

  # --- 成果物検証（存在のみ） ---
  # ここに到達した時点で、set -euo pipefail 下の `cargo ndk ... build` が成功しており成果物は有効。
  # 鮮度（mtime）は再検証しない: cargo-ndk がリンクのみの実質 no-op で既存 .rlib の mtime を更新しない
  # とき、-nt 比較が偽陽性で失敗し、ウォームなローカル再実行や CI リトライが落ちる（冪等性に反する）。
  # 検証は「期待するパスに成果物が存在するか」だけに絞る。
  for package in ${packages}; do
    lib_name="lib${package//-/_}"
    artifact_suffixes="${package_artifact_suffixes[${package}]}"
    for triple in ${triples}; do
      for suffix in ${artifact_suffixes}; do
        artifact="${verify_target_dir}/${triple}/${profile}/${lib_name}.${suffix}"
        if [[ ! -f "${artifact}" ]]; then
          fail "期待したビルド成果物が見つからない: ${artifact}"
        fi
        log "成果物確認 OK: ${artifact}"
      done
    done
  done
else
  log "--no-build: cargo を呼ばず、${jnilibs_dir} の .so だけを検査します"
fi

# --- 固定シンボルの書き出し検証 ---
# `android_main`（android-activity が探す）と `Java_com_fandhe_platform_*`（JNI）は、cdylib を作る
# fandhe-gallery の依存 rlib（機能 crate・fandhe-platform-android）が持つ。rlib のシンボルが
# cdylib へ書き出されないと、起動時に UnsatisfiedLinkError / android_main 未解決で落ちるため、
# ビルドが通ってもここで定義の有無を確かめる。
# --jnilibs 指定時は、build-aab.sh が jniLibs へ書き出した ABI 別の .so（.aab に収載されるのと
# 同じ実物）を検査する。省略時は上で作り直した target-dir の .so を検査する。
llvm_nm="$(ls "${ANDROID_NDK_HOME}"/toolchains/llvm/prebuilt/*/bin/llvm-nm 2>/dev/null | head -n 1)"
[ -n "${llvm_nm}" ] || fail "NDK の llvm-nm が見つかりません: ${ANDROID_NDK_HOME}"
declare -a so_paths=()
if [ -n "${jnilibs_dir}" ]; then
  # build-aab.sh は jniLibs を毎回作り直すため、対象外の ABI のディレクトリがあれば
  # 検証の ABI がビルドより狭い（FANDHE_ANDROID_ABIS の食い違い）とみて失敗する。
  for present_dir in "${jnilibs_dir}"/*/; do
    [ -d "${present_dir}" ] || continue
    present_abi="$(basename "${present_dir}")"
    case " ${abis} " in
      *" ${present_abi} "*) ;;
      *) fail "${jnilibs_dir} に対象外の ABI（${present_abi}）があります（対象 ABI: ${abis}。FANDHE_ANDROID_ABIS を build-aab.sh と揃えてください）" ;;
    esac
  done
  for abi in ${abis}; do
    so_paths+=("${jnilibs_dir}/${abi}/libfandhe_gallery.so")
  done
else
  for triple in ${triples}; do
    so_paths+=("${verify_target_dir}/${triple}/${profile}/libfandhe_gallery.so")
  done
fi
for so in "${so_paths[@]}"; do
  [[ -f "${so}" ]] || fail "期待した .so が見つからない: ${so}"
  symbols="$("${llvm_nm}" -D --defined-only "${so}")"
  grep -q ' android_main$' <<<"${symbols}" || fail "${so} に android_main の定義がありません"
  grep -q ' Java_com_fandhe_platform_' <<<"${symbols}" || fail "${so} に Java_com_fandhe_platform_* の定義がありません"
  # 機能 crate（fandhe-cap-share-receive）の JNI 実体。ShareReceiveHelper が無条件に呼ぶ。
  grep -q ' Java_com_fandhe_platform_ShareReceiveHelper_nativeOnShareReceived$' <<<"${symbols}" || fail "${so} に nativeOnShareReceived の定義がありません"
  grep -q ' Java_com_fandhe_platform_CameraCaptureHelper_nativeOnCameraResult$' <<<"${symbols}" || fail "${so} に CameraCaptureHelper の nativeOnCameraResult の定義がありません"
  grep -q ' Java_com_fandhe_platform_DocumentScanHelper_nativeOnDocumentScanResult$' <<<"${symbols}" || fail "${so} に DocumentScanHelper の nativeOnDocumentScanResult の定義がありません"
  log "シンボル確認 OK: ${so}"
done

log "完了: ${triples}"

# --- .aab 検証（--aab 指定時のみ） -------------------------------------------
# build-aab.sh が生成した .aab に対する独立した事後検証。上記の cargo-ndk ループとは別プロセス
# （Gradle）が生成した成果物が対象のため、rlib/so 検証とは節を分ける。
if [ "${aab}" -eq 1 ]; then
  gradle_project_dir="${repo_root}/platforms/android"
  aab_path="${gradle_project_dir}/app/build/outputs/bundle/release/app-release.aab"
  lib_name="fandhe_gallery"

  if [ ! -f "${aab_path}" ]; then
    fail ".aab が見つかりません: ${aab_path}（先に bash scripts/android/build-aab.sh を実行してください）"
  fi
  log ".aab 存在確認 OK: ${aab_path}"

  # build-aab.sh と同じ SIGPIPE 対策。`unzip -l | grep` は pipefail 下で grep が先に終了すると
  # unzip が SIGPIPE で終了しうるため、一覧をいったん変数へ capture してから照合する。capture 後も
  # `printf '%s\n' "${var}" | grep -q` のパイプは、grep -q の早期終了で上流の printf が SIGPIPE を受けて
  # 非 0 終了し、pipefail で偽陰性になる（詳細は build-aab.sh）。here-string（`<<<`）で変数を
  # 直接渡し、パイプを経由させない。
  if command -v unzip >/dev/null 2>&1; then
    aab_listing="$(unzip -l "${aab_path}")"
  elif command -v python3 >/dev/null 2>&1; then
    aab_listing="$(python3 -m zipfile -l "${aab_path}")"
  else
    fail "unzip も python3 も見つからないため .aab の構造検証ができません"
  fi

  # zip 構造妥当性: AndroidManifest.xml がベースモジュールに収載されていること。
  if ! grep -q "base/manifest/AndroidManifest.xml" <<<"${aab_listing}"; then
    fail ".aab 内に base/manifest/AndroidManifest.xml が見つかりません（zip 構造が不正、または Gradle 生成物ではない可能性）"
  fi
  log "  - base/manifest/AndroidManifest.xml 収載確認 OK"

  # 対象 ABI 分の .so が収載されていること（abis は上の cargo-ndk 検証と同じ解決結果を使う）。
  for abi in ${abis}; do
    if ! grep -q "base/lib/${abi}/lib${lib_name}\.so" <<<"${aab_listing}"; then
      fail ".aab 内に base/lib/${abi}/lib${lib_name}.so が見つかりません"
    fi
    log "  - base/lib/${abi}/lib${lib_name}.so 収載確認 OK"
  done

  # 対象外の ABI が収載されていないこと（検証の ABI がビルドより狭い食い違いを見つける）。
  # 上で対象 ABI の .so が 1 つ以上あることを確かめているため grep は必ず一致する（失敗は握りつぶさない）。
  present_abis="$(grep -oE 'base/lib/[^/]+/' <<<"${aab_listing}" | sed -E 's#base/lib/([^/]+)/#\1#' | sort -u)"
  while IFS= read -r present_abi; do
    [ -n "${present_abi}" ] || continue
    case " ${abis} " in
      *" ${present_abi} "*) ;;
      *) fail ".aab 内に対象外の ABI（${present_abi}）が収載されています（対象 ABI: ${abis}。FANDHE_ANDROID_ABIS を build-aab.sh と揃えてください）" ;;
    esac
  done <<<"${present_abis}"
  log "  - 対象外の ABI の収載なしを確認 OK"

  # dex に Log.d・Log.v の呼び出しが無いこと。GameTextInput は入力欄の文字列をこの 2 つで出すため、
  # release の R8 が消す（platforms/android/app/proguard-rules.pro）。
  dexdump="${ANDROID_HOME}/build-tools/${BUILD_TOOLS_PACKAGE#build-tools;}/dexdump"
  [ -x "${dexdump}" ] || fail "dexdump が見つかりません: ${dexdump}（scripts/android/setup-android-env.sh を先に実行してください）"
  dex_dir="$(mktemp -d)"
  # 取り出しも一覧と同じく unzip を先に使い、無ければ python3（どちらも無い場合は一覧の段で失敗済み）。
  if command -v unzip >/dev/null 2>&1; then
    unzip -q "${aab_path}" 'base/dex/*.dex' -d "${dex_dir}"
  else
    python3 -c 'import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
z.extractall(sys.argv[2], [n for n in z.namelist() if n.startswith("base/dex/") and n.endswith(".dex")])' \
      "${aab_path}" "${dex_dir}"
  fi || { rm -rf "${dex_dir}"; fail ".aab から dex を取り出せません"; }
  dex_files=("${dex_dir}"/base/dex/*.dex)
  [ -f "${dex_files[0]}" ] || { rm -rf "${dex_dir}"; fail ".aab 内に base/dex/*.dex が見つかりません"; }
  dex_dump="$("${dexdump}" -d "${dex_files[@]}")" || { rm -rf "${dex_dir}"; fail "dexdump が失敗しました"; }
  rm -rf "${dex_dir}"
  if log_calls="$(grep -E 'Landroid/util/Log;\.(d|v):' <<<"${dex_dump}")"; then
    fail "dex に Log.d・Log.v の呼び出しが残っています（入力欄の文字列が logcat に出る。R8 の設定を確かめてください）:
${log_calls}"
  fi
  log "  - dex に Log.d・Log.v の呼び出しなしを確認 OK"

  log ".aab 検証完了: ${aab_path}"
fi

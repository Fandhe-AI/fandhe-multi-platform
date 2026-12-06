#!/usr/bin/env bash
# build-aab.sh: cargo-ndk で作る cdylib（libfandhe_gallery.so。android_main は
# crates/fandhe/src/entry/android.rs、Activity 方式は
# docs/architecture/android-activity-method.md）を platforms/android/ の Gradle
# プロジェクトへ統合し、`.aab` を生成する（TASK-11.2）。
# 署名の手順・秘密情報の扱いは docs/operations/android-aab-signing.md。
# エミュレータへのインストール・起動確認は本スクリプトの範囲外。
#
# 環境変数（scripts/ios/build-simulator-app.sh の FANDHE_IOS_* と同じ方針）:
#   FANDHE_ANDROID_PROFILE   既定: release。release のみ対応し、それ以外は成果物パス導出規約が
#                            崩れるため拒否する（デバッグ署名鍵付きの bundleDebug を既定経路に
#                            しないための制限。security.md A05）。
#   FANDHE_ANDROID_ABIS      既定: "arm64-v8a armeabi-v7a x86_64"（空白区切り）。
#                            scripts/android/lib/abis.sh の許可集合に照らして解決し、未設定・空・
#                            集合外を含むときは 3 ABI に倒す（verify-android-artifacts.sh と同じ。
#                            CI の ABI 別ジョブは 1 ABI ずつ渡す）。cargo-ndk の -t に渡し、同じ
#                            一覧を -PfandheAndroidAbis=<カンマ区切り> で Gradle の
#                            ndk.abiFilters へも渡す（stale ABI 混入対策）。
#   FANDHE_ANDROID_AAB_STAGE 既定: all。all = フェーズ 2・3 / so = フェーズ 2 だけ（jniLibs を作り直し
#                            .so の存在を確かめる。CI の android-so-<abi> が使う）/ package = フェーズ 3
#                            だけ（jniLibs を消さず既存を使う。ABI ディレクトリが対象 ABI と
#                            ちょうど一致し各 .so があることを先に確かめる）。それ以外は拒否する。
#   FANDHE_ANDROID_KEYSTORE  既定: 空（未署名 .aab）。開発署名鍵（.jks / PKCS12）のパス。非空のときだけ署名する。
#   FANDHE_ANDROID_KEYSTORE_PASSWORD  既定: 空。環境変数でだけ受け取り、ログ・エラーへ出さない
#                            （security.md）。KEYSTORE 非空時は必須（部分設定は fail-closed）。
#   FANDHE_ANDROID_KEY_ALIAS     既定: "fandhe-dev"。
#   FANDHE_ANDROID_KEY_PASSWORD  既定: KEYSTORE_PASSWORD と同値（PKCS12 では同一が多いため）。
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P)"
repo_root="$(cd -- "${script_dir}/../.." >/dev/null 2>&1 && pwd -P)"

# android-env.sh が versions.env の読み込みと JAVA_HOME / ANDROID_HOME / ANDROID_NDK_HOME /
# GRADLE_HOME の export を行う（cargo-ndk は ANDROID_NDK_HOME からしか NDK を発見できず、
# Gradle 呼び出しも GRADLE_HOME の Gradle 本体を使うため必須）。
# shellcheck source=android-env.sh
# shellcheck disable=SC1091
. "${script_dir}/android-env.sh"
# FANDHE_ANDROID_ABIS の解決（verify-android-artifacts.sh と共有）。
# shellcheck source=lib/abis.sh
. "${script_dir}/lib/abis.sh"

package="fandhe-gallery"
lib_name="fandhe_gallery"
gradle_project_dir="${repo_root}/platforms/android"
jnilibs_out_dir="${repo_root}/target/android/jniLibs"
aab_path="${gradle_project_dir}/app/build/outputs/bundle/release/app-release.aab"

profile="${FANDHE_ANDROID_PROFILE:-release}"
stage="${FANDHE_ANDROID_AAB_STAGE:-all}"
abis="$(fandhe_resolve_android_abis "${FANDHE_ANDROID_ABIS-}")"
# 開発署名鍵。値そのものは fail() / log() へ渡さない（security.md。ログ・エラーへ出さない）。
keystore_path="${FANDHE_ANDROID_KEYSTORE:-}"
keystore_password="${FANDHE_ANDROID_KEYSTORE_PASSWORD:-}"

log() {
  echo "[build-aab] $*"
}

fail() {
  echo "[build-aab] ERROR: $*" >&2
  exit 1
}

# FANDHE_ANDROID_PROFILE は release のみ受け付ける。未クォート展開・eval は行わない（security.md A03）。
case "${profile}" in
  release) ;;
  *)
    fail "FANDHE_ANDROID_PROFILE は release のみ対応: ${profile}"
    ;;
esac
case "${stage}" in
  all | so | package) ;;
  *)
    fail "FANDHE_ANDROID_AAB_STAGE は all・so・package のいずれか: ${stage}"
    ;;
esac

# --- フェーズ 1: 前提検査 ---------------------------------------------------
command -v cargo >/dev/null 2>&1 || fail "cargo が見つかりません（rustup 導入後に再実行してください）"
command -v cargo-ndk >/dev/null 2>&1 || fail "cargo-ndk が見つかりません（scripts/android/setup-android-env.sh を先に実行してください）"
[ -d "${ANDROID_NDK_HOME}" ] \
  || fail "ANDROID_NDK_HOME（${ANDROID_NDK_HOME}）が見つかりません。scripts/android/setup-android-env.sh を先に実行してください"
[ -d "${GRADLE_HOME}" ] \
  || fail "GRADLE_HOME（${GRADLE_HOME}）が見つかりません。scripts/android/setup-android-env.sh を先に実行してください"
[ -d "${JAVA_HOME}" ] \
  || fail "JAVA_HOME（${JAVA_HOME}）が見つかりません。scripts/android/setup-android-env.sh を先に実行してください"
command -v gradle >/dev/null 2>&1 || fail "gradle が見つかりません（PATH に GRADLE_HOME/bin が含まれているか確認してください）"

# 開発署名鍵の前提検査。cargo-ndk の長時間ビルドに入る前に fail-fast する。部分設定
# （keystore のみ／パスワードのみ）は「署名したつもりで未署名」を防ぐため即エラー
# （fail-closed。security.md A05）。
if [ -n "${keystore_path}" ] && [ -z "${keystore_password}" ]; then
  fail "FANDHE_ANDROID_KEYSTORE を設定する場合は FANDHE_ANDROID_KEYSTORE_PASSWORD も必須です"
fi
if [ -z "${keystore_path}" ] && [ -n "${keystore_password}" ]; then
  fail "FANDHE_ANDROID_KEYSTORE_PASSWORD を設定する場合は FANDHE_ANDROID_KEYSTORE も必須です"
fi
if [ -n "${keystore_path}" ]; then
  [ -f "${keystore_path}" ] || fail "FANDHE_ANDROID_KEYSTORE で指定された keystore が見つかりません: ${keystore_path}"
  # build.gradle.kts の file() はプロジェクトディレクトリ（platforms/android/）基準で
  # 相対パスを解決するため、呼び出し元の作業ディレクトリに依存しないよう
  # 絶対パスへ正規化してから Gradle 側（signingConfigs.storeFile）へ引き継ぐ。
  keystore_path="$(cd -- "$(dirname -- "${keystore_path}")" >/dev/null 2>&1 && pwd -P)/$(basename -- "${keystore_path}")"
  export FANDHE_ANDROID_KEYSTORE="${keystore_path}"
  log "開発署名鍵を使用します（署名済み .aab を生成）"
else
  log "FANDHE_ANDROID_KEYSTORE 未設定のため未署名の .aab を生成します"
fi

# --- フェーズ 2: cargo-ndk によるクロスビルド（cdylib、jniLibs レイアウト出力） ---
# rust-toolchain.toml（rustc 固定）を確実に効かせるため、リポジトリルートで実行する
# （build-android.sh と同じ理由。rustup target はカレントディレクトリの
# active toolchain に紐づく）。
cd "${repo_root}"

# jniLibs_out_dir を実行のたびにクリアする。`cargo ndk -o` は今回の対象 ABI 分の .so しか
# コピーしないため、過去により広い集合で実行した際の残置 ABI ディレクトリが残ると
# build.gradle.kts の jniLibs.srcDirs 経由で .aab に混入する。
if [ "${stage}" != "package" ]; then
  log "jniLibs 出力先をクリア: ${jnilibs_out_dir}"
  rm -rf "${jnilibs_out_dir}"
fi

declare -a cargo_ndk_args=()
# 解決済みの値（許可する ABI の語だけ）を glob 展開なしで分割する。
declare -a abi_list=()
read -r -a abi_list <<<"${abis}"
[ "${#abi_list[@]}" -gt 0 ] || fail "FANDHE_ANDROID_ABIS が空です。少なくとも 1 つ ABI を指定してください"
for abi in "${abi_list[@]}"; do
  cargo_ndk_args+=(-t "${abi}")
done
cargo_ndk_args+=(
  --platform "${ANDROID_MIN_API}"
  -o "${jnilibs_out_dir}"
  build
  -p "${package}"
  --release
)

if [ "${stage}" != "package" ]; then
  log "cargo ndk ${cargo_ndk_args[*]}"
  cargo ndk "${cargo_ndk_args[@]}"
else
  # package: 受け取った jniLibs で組み立てる。対象外の ABI のディレクトリが残っていれば
  # （受け渡しの食い違い）、abiFilters に頼らずここで止める。
  [ -d "${jnilibs_out_dir}" ] || fail "jniLibs が見つかりません: ${jnilibs_out_dir}（FANDHE_ANDROID_AAB_STAGE=package は既にある jniLibs を使います）"
  for present_dir in "${jnilibs_out_dir}"/*/; do
    [ -d "${present_dir}" ] || continue
    present_abi="$(basename "${present_dir}")"
    case " ${abi_list[*]} " in
      *" ${present_abi} "*) ;;
      *) fail "${jnilibs_out_dir} に対象外の ABI（${present_abi}）があります（対象 ABI: ${abi_list[*]}）" ;;
    esac
  done
  log "FANDHE_ANDROID_AAB_STAGE=package: cargo-ndk を呼ばず、既にある jniLibs（${jnilibs_out_dir}）を使います"
fi

# --- フェーズ 2 検証: 各 ABI で .so が生成されていること ---------------------
# package のときは、受け取った jniLibs に対象 ABI がすべて揃っていることの確認を兼ねる。
for abi in "${abi_list[@]}"; do
  so_path="${jnilibs_out_dir}/${abi}/lib${lib_name}.so"
  [ -f "${so_path}" ] || fail ".so が見つかりません: ${so_path}"
  log "  - ${so_path} 存在確認 OK"
done

if [ "${stage}" = "so" ]; then
  log "FANDHE_ANDROID_AAB_STAGE=so: .so の作成までで終えます（.aab は作りません）"
  exit 0
fi

# --- フェーズ 3: Gradle による .aab 生成（未署名） --------------------------
# 本フェーズの成果物は、FANDHE_ANDROID_KEYSTORE 未設定なら未署名、設定済みなら開発署名済み
# （signingConfigs は platforms/android/app/build.gradle.kts）。
# fandheAndroidAbis プロジェクトプロパティで要求 ABI 一覧を Gradle へ渡す。build.gradle.kts は
# defaultConfig.ndk.abiFilters に反映し、jniLibs.srcDirs 経由で余分な ABI ディレクトリが
# 残っていても .aab へは要求 ABI のみ収載する（フェーズ 2 の rm -rf と二重の防御）。
abi_csv="$(IFS=,; echo "${abi_list[*]}")"
fandhe_gen_gallery
log "gradle -p ${gradle_project_dir} :app:bundleRelease -PfandheAndroidAbis=${abi_csv}"
gradle -p "${gradle_project_dir}" :app:bundleRelease --console=plain \
  "-PfandheAndroidAbis=${abi_csv}"

[ -f "${aab_path}" ] || fail ".aab の生成に失敗しました: ${aab_path}"
log ".aab 生成 OK: ${aab_path}"

# --- フェーズ 3 検証: .aab 内に要求 ABI（abi_list）分の .so が収載されていること ---
# `unzip -l | grep` は set -o pipefail 下で grep が先に終了すると unzip が SIGPIPE で終了しうる
# （scripts/ios/build-simulator-app.sh と同じ）ため、一覧をいったん変数へ capture してから照合する。
# 変数へ capture した後も `printf '%s\n' "${var}" | grep -q` のパイプは同じ問題を再発させる
# （grep -q が最初の一致で読み取りを止め、上流の printf が SIGPIPE で非 0 終了し、pipefail で
# 一致していても偽陰性になる）。一致判定の grep -q には here-string（`<<<`）で変数を渡す。
#
# `unzip -l` はファイル名が行末、`python3 -m zipfile -l`（unzip が無い環境のフォールバック）は
# 先頭で列順が異なる。署名ブロック検出（`\.(RSA|DSA|EC)$` の末尾アンカー）は行末のファイル名が前提で、
# python3 経路では常に不一致になり検証が silent pass する（A08）ため、使用ツールに応じた列から
# 抽出した「1 行 1 エントリ」の aab_entry_names に対して行う。ABI 検出の grep は
# 非アンカーの部分一致で列順に依存しないため aab_listing のままでよい。
if command -v unzip >/dev/null 2>&1; then
  aab_listing="$(unzip -l "${aab_path}")"
  # unzip -l はファイル名が各行の最終フィールド（末尾）。
  aab_entry_names="$(printf '%s\n' "${aab_listing}" | awk '{print $NF}')"
elif command -v python3 >/dev/null 2>&1; then
  aab_listing="$(python3 -m zipfile -l "${aab_path}")"
  # python3 -m zipfile -l はファイル名が各行の第 1 フィールド（先頭）。
  # 1 行目はヘッダー（"File Name Modified Size"）のため除外する。
  aab_entry_names="$(printf '%s\n' "${aab_listing}" | tail -n +2 | awk '{print $1}')"
else
  fail "unzip も python3 も見つからないため .aab の構造検証ができません"
fi

for abi in "${abi_list[@]}"; do
  if ! grep -q "base/lib/${abi}/lib${lib_name}\.so" <<<"${aab_listing}"; then
    fail ".aab 内に base/lib/${abi}/lib${lib_name}.so が見つかりません"
  fi
  log "  - base/lib/${abi}/lib${lib_name}.so 収載確認 OK"
done

# --- フェーズ 3 検証: 要求外 ABI が混入していないこと -------------------------
# 上記は「要求した ABI が存在すること」だけの確認で、フェーズ 2 の rm -rf や
# ndk.abiFilters が効かなかったときに余分な ABI が含まれる退行を検知できない。
# base/lib/<ABI>/ 配下の ABI ディレクトリ名を列挙し、要求 ABI 一覧の部分集合であることを確かめる。
present_abis="$(printf '%s\n' "${aab_listing}" | grep -oE 'base/lib/[^/]+/' | sed -E 's#base/lib/([^/]+)/#\1#' | sort -u)"
while IFS= read -r present_abi; do
  [ -z "${present_abi}" ] && continue
  is_requested=0
  for abi in "${abi_list[@]}"; do
    if [ "${abi}" = "${present_abi}" ]; then
      is_requested=1
      break
    fi
  done
  if [ "${is_requested}" -ne 1 ]; then
    fail ".aab 内に要求外の ABI（${present_abi}）が混入しています（stale ABI 残置の疑い）"
  fi
done <<< "${present_abis}"
present_abis_display="$(printf '%s\n' "${present_abis}" | tr '\n' ' ')"
log "  - 要求外 ABI の混入なしを確認 OK（収載 ABI: ${present_abis_display}）"

# --- フェーズ 3 検証: 署名有無の分岐検証 --------------------------------------
# 署名済み .aab/.apk は META-INF/ 配下に .RSA/.DSA/.EC 等の署名ブロックファイルを
# 持つ。FANDHE_ANDROID_KEYSTORE の有無に応じて「署名されていること」
# 「署名されていないこと」のどちらかを機械的に検証する（A08「整合性の不備」対応。
# 「署名したつもりで未署名」「未署名のつもりで署名情報混入」の両方を検知する）。
if [ -n "${keystore_path}" ]; then
  if ! grep -qE '\.(RSA|DSA|EC)$' <<<"${aab_entry_names}"; then
    fail "開発署名鍵を指定しましたが .aab 内に署名ブロックが見つかりません（signingConfigs が適用されていない可能性）"
  fi
  log "  - 署名ブロック（META-INF/*.RSA 等）の存在を確認 OK"

  # jarsigner -verify は署名の実在・整合性を検証するのみで、署名自体は Gradle の
  # signingConfigs が行う（S1 設計 §7 の方針）。パスワードは jarsigner -verify の
  # 引数として不要なため、ここでもコマンドラインへ渡していない。
  # mktemp で衝突しない一時ファイルを都度払い出す（並列実行・残置対策）。
  jarsigner_log="$(mktemp)"
  if ! "${JAVA_HOME}/bin/jarsigner" -verify "${aab_path}" >"${jarsigner_log}" 2>&1; then
    cat "${jarsigner_log}" >&2
    rm -f "${jarsigner_log}"
    fail "jarsigner -verify が失敗しました: ${aab_path}"
  fi
  rm -f "${jarsigner_log}"
  log "  - jarsigner -verify OK（署名検証成功）"
else
  if grep -qE '\.(RSA|DSA|EC)$' <<<"${aab_entry_names}"; then
    fail "想定外の署名ブロックが .aab 内に存在します（FANDHE_ANDROID_KEYSTORE 未設定時は未署名のはず）"
  fi
  log "  - 未署名であることを確認 OK（開発署名は FANDHE_ANDROID_KEYSTORE 設定で有効化されます）"
fi

log "完了: ${aab_path}"
if [ -n "${keystore_path}" ]; then
  log "本成果物は開発署名鍵（TASK-11.2-S3 / #227）で署名済みです。"
else
  log "注意: 本成果物は未署名です。開発署名は FANDHE_ANDROID_KEYSTORE 等の環境変数で"
  log "      有効化できます（docs/operations/android-aab-signing.md 参照）。"
fi
log "エミュレータでのインストール確認（TASK-11.3 / #246）は本スクリプトの範囲外です。"

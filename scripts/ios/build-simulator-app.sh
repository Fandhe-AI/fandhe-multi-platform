#!/usr/bin/env bash
# `fandhe-gallery`（iOS の bin。入口は `#[fandhe::main]`）を iOS シミュレータターゲットへビルドし、アプリバンドル（.app）へ
# ad-hoc 署名を施したうえで `Payload/` 構造の .ipa（zip）を組み立てる（TASK-11.1-S2/S3 / REQ-11）。
# - 由来: docs/spec/03-poc/store-submission/pipeline/build-and-sign.sh（PoC-3）で実証済みの手順
#   （cargo build → .app 組み立て → codesign → Payload zip）を、実クレート・実 Info.plist 向けにしたもの。
# - フェーズ: build → bundle → sign → ipa → verify（署名は .app 組み立て後・.ipa 化前）。
# - 範囲外: macOS 実機での cargo build・codesign 実実行・`simctl install/launch` による起動確認は
#   TASK-11.1-S4（#223）・人間担当の実機検証タスク。
# - 冪等・set -euo pipefail（scripts/ios/build-cross-targets.sh・scripts/apple/build-bridge-xcframework.sh と同様）。
#
# 環境変数（scripts/build/build-and-sign.sh〔CLI〕から呼ぶ契約）:
#   FANDHE_IOS_SIM_TARGET  既定: aarch64-apple-ios-sim
#   FANDHE_IOS_PROFILE     既定: release。release / debug のみ（debug は cargo の組み込みプロファイル "dev" へ変換して渡す）。
#                          他は成果物パスの導出規約が崩れるため拒否する
#   FANDHE_IOS_APP_BINARY  既定: 空（cargo build の成果物を使う）。非空ならビルドをスキップし、そのバイナリを実行体にする
#                          （Apple SDK リンカの無い Linux 上で、バンドル組み立て・.ipa 化をスタブバイナリで構造検証する注入点）
#   FANDHE_IOS_SKIP_SIGN   既定: 空（署名する）。"1" のみ許容し署名フェーズをスキップする（未署名・構造検証専用で実配布不可。
#                          codesign の無い Linux 向けの明示 opt-in）。他の非空値は署名の有無が曖昧になるため拒否する（A03/A05）。
#                          署名要求時に codesign が無ければ、未署名の成果物を黙って成功扱いにしないため exit 1 とする
#   FANDHE_IOS_OUT_DIR     既定: target/ios-sim。build-and-sign.sh が `--output-dir` で解決した出力先の注入点
#
# 使い方: scripts/ios/build-simulator-app.sh [<phase>]   # <phase>: build | bundle | sign | ipa | verify（省略時は全フェーズ）
#   フェーズ単体実行は build-and-sign.sh の終了コード体系（4: ビルド / 5: 署名 / 6: パッケージング）へ失敗フェーズを
#   対応付けるため。フェーズ間の状態は決定的なファイルパス（.app / .ipa の固定パス）で受け渡すので、個別実行しても整合する。
set -euo pipefail

# CDPATH 設定下では相対パスの `cd` が意図しないディレクトリへ解決されうる（`>/dev/null` でも探索は止まらない）。
# 本スクリプトは CDPATH に依存しないため、起点で無効化する（A05）。
unset CDPATH

# scripts/build/build-and-sign.sh と同じ CDPATH-safe パターン（`cd --`・`>/dev/null`・`pwd -P` で正規パスを取得）。
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P)"
repo_root="$(cd -- "${script_dir}/../.." >/dev/null 2>&1 && pwd -P)"

package="fandhe-gallery"
bin_name="fandhe-gallery-desktop"
app_name="FandheIosApp"
target="${FANDHE_IOS_SIM_TARGET:-aarch64-apple-ios-sim}"
profile="${FANDHE_IOS_PROFILE:-release}"
injected_binary="${FANDHE_IOS_APP_BINARY:-}"
skip_sign="${FANDHE_IOS_SKIP_SIGN:-}"
# `scripts/ios/measure-frame-rate.sh` が `--features frame-metrics` を透過させるための注入点。
# 既定（空）では feature 未指定で cargo build する。
cargo_features="${FANDHE_IOS_CARGO_FEATURES:-}"

# 英数・ハイフン・カンマのみを許容する（cargo の feature 名規約に合わせたホワイトリスト）。
# 任意文字列をそのまま `cargo build --features` へ展開しない（A03 対策、security.md 準拠）。
if [[ -n "${cargo_features}" ]] && [[ ! "${cargo_features}" =~ ^[A-Za-z0-9,-]+$ ]]; then
  echo "[build-simulator-app] エラー: FANDHE_IOS_CARGO_FEATURES に許容されない文字が含まれています: ${cargo_features}" >&2
  exit 1
fi

# FANDHE_IOS_SKIP_SIGN は空（署名する）または "1"（明示 opt-in でスキップ）のみを
# 許容する。それ以外の非空値（"0"/"false"/"yes" 等）は「署名したのかどうか」が
# 呼び出し側の意図と一致しない状態で成果物が生成されるのを防ぐため拒否する
# （A03 対策: 外部入力を無検証で分岐条件へ使わない）。
case "${skip_sign}" in
  "" | "1") ;;
  *)
    echo "[build-simulator-app] エラー: FANDHE_IOS_SKIP_SIGN は空または 1 のみ対応: ${skip_sign}" >&2
    exit 1
    ;;
esac

# Info.plist は機能 crate の宣言とアプリ設定から生成する（手書きを持たない。
# バンドルへの配置は scripts/ios/stage-info-plist.sh）。拡張の Info.plist・entitlements も同じ生成物。
"${repo_root}/scripts/build/gen-gallery.sh"
info_plist_src="${repo_root}/crates/fandhe-gallery/gen/ios/Info.plist"
# FANDHE_IOS_OUT_DIR は build-and-sign.sh（CLI）からの委譲時に --output-dir を一致させるための注入点。
out_dir="${FANDHE_IOS_OUT_DIR:-${repo_root}/target/ios-sim}"
# out_dir を絶対パスへ正規化する。build-and-sign.sh の --output-dir は相対パスを許すため、正規化しないと
# phase_ipa で ipa_staging_dir へ `cd` した後に ipa_path が再解決され、意図しない場所へ .ipa が生成される
# （zip コマンド使用時。A05）。
mkdir -p "${out_dir}"
# `cd` は CDPATH に依存せず、build-and-sign.sh と同じ CDPATH-safe パターンに揃える。
out_dir="$(cd -- "${out_dir}" >/dev/null 2>&1 && pwd -P)"
app_dir="${out_dir}/${app_name}.app"
ipa_staging_dir="${out_dir}/ipa"
ipa_path="${out_dir}/${app_name}-simulator.ipa"

if [[ ! -f "${info_plist_src}" ]]; then
  echo "[build-simulator-app] エラー: Info.plist が見つからない: ${info_plist_src}" >&2
  exit 1
fi

# --- 位置引数によるフェーズ選択 ---------------------------------------------
# 未知のフェーズ名は case による許可リスト検証で拒否する（A03 対策・eval 不使用）。
# 引数なしは全フェーズ実行。
requested_phase="${1:-all}"
case "${requested_phase}" in
  all | build | bundle | sign | ipa | verify) ;;
  *)
    echo "[build-simulator-app] エラー: 未知のフェーズです: ${requested_phase}（対応: build/bundle/sign/ipa/verify、省略時は全フェーズ）" >&2
    exit 1
    ;;
esac

# build フェーズの成果物パスは target/profile から決定的に導出できるため、
# フェーズを分割実行しても bundle 側は build を再実行せず同じパスを参照できる
# （FANDHE_IOS_APP_BINARY 注入時はそのパスをそのまま使う）。
resolve_built_binary_path() {
  if [[ -n "${injected_binary}" ]]; then
    echo "${injected_binary}"
    return 0
  fi

  case "${profile}" in
    release) echo "${repo_root}/target/${target}/release/${bin_name}" ;;
    debug) echo "${repo_root}/target/${target}/debug/${bin_name}" ;;
    *)
      echo "[build-simulator-app] エラー: FANDHE_IOS_PROFILE は release または debug のみ対応: ${profile}" >&2
      exit 1
      ;;
  esac
}

# --- フェーズ 1: build ---------------------------------------------------
# Apple SDK リンカが必要なため cargo build は macOS 上でのみ成功する。
# FANDHE_IOS_APP_BINARY 指定時はビルドをスキップし、Linux 上でも
# バンドル組み立て・.ipa 化ロジック（フェーズ 2 以降）を検証できるようにする。
# 拡張（ライブアクティビティの Widget Extension・共有の受け取りの Share Extension）を XcodeGen + xcodebuild でビルドする。
# 拡張なしで黙って進めると実行時に Unsupported になるだけで気づきにくいため、道具が無ければ失敗させる。
extensions=(FandheLiveActivity FandheShareExtension)
extensions_build_dir="${repo_root}/target/ios-extensions"
appex_path() { echo "${extensions_build_dir}/build/Release-iphonesimulator/$1.appex"; }

# 本体の実行体に埋める entitlements（gen の App.entitlements の App Group だけ。拡張と共有コンテナを使うため）。
# シミュレータは実行体の __TEXT,__entitlements を読む（拡張は xcodebuild が同じ形で埋める）。他のキーは埋めず従来どおり。
# cargo はリンク引数が指すファイルの中身を見ないため、名前に中身のハッシュを入れて中身が変われば再リンクさせる。
app_group_entitlements() {
  local dir="${repo_root}/target/ios-sim-entitlements" tmp hash
  mkdir -p "${dir}"
  tmp="${dir}/next.entitlements"
  python3 - "${repo_root}/crates/fandhe-gallery/gen/ios/App.entitlements" "${tmp}" <<'PYEOF'
import plistlib
import sys

key = "com.apple.security.application-groups"
with open(sys.argv[1], "rb") as f:
    ent = plistlib.load(f)
with open(sys.argv[2], "wb") as f:
    plistlib.dump({key: ent[key]} if key in ent else {}, f)
PYEOF
  hash="$(shasum -a 256 "${tmp}" | cut -c1-16)"
  mv "${tmp}" "${dir}/${hash}.entitlements"
  echo "${dir}/${hash}.entitlements"
}

build_extensions() {
  local archs
  case "${target}" in
    aarch64-apple-ios-sim) archs="arm64" ;;
    x86_64-apple-ios) archs="x86_64" ;;
    *)
      echo "[build-simulator-app] エラー: 拡張はシミュレータ向けターゲットのみ対応: ${target}" >&2
      exit 1
      ;;
  esac
  local tool
  for tool in xcodegen xcodebuild; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
      echo "[build-simulator-app] エラー: ${tool} が見つからない（拡張のビルドに必要）" >&2
      exit 1
    fi
  done

  echo "[build-simulator-app] 拡張をビルド（${extensions[*]}、ARCHS=${archs}）"
  xcodegen generate --spec "${repo_root}/platforms/apple/project.yml" --project "${repo_root}/platforms/apple" >/dev/null
  rm -rf "${extensions_build_dir}"
  # 埋め込む拡張の版（CFBundleShortVersionString・CFBundleVersion）は本体と一致させる（Apple のバンドル要件）。
  # 本体の Info.plist は gen が crate の version から作るため、その値を xcodebuild のビルド設定で拡張へ渡す。
  local versions marketing_version build_version
  versions="$(python3 - "${info_plist_src}" <<'PYEOF'
import plistlib
import sys

with open(sys.argv[1], "rb") as f:
    p = plistlib.load(f)
print(p["CFBundleShortVersionString"], p["CFBundleVersion"])
PYEOF
  )"
  read -r marketing_version build_version <<<"${versions}"
  # ad-hoc（`-`）で署名させると、xcodebuild が entitlements（App Group）を実行体の __entitlements に埋める。
  # 署名しない（CODE_SIGNING_ALLOWED=NO）と埋めないため、シミュレータで共有コンテナが取れない。
  local name target_args=()
  for name in "${extensions[@]}"; do target_args+=(-target "${name}"); done
  xcodebuild -project "${repo_root}/platforms/apple/Fandhe.xcodeproj" "${target_args[@]}" \
    -sdk iphonesimulator -configuration Release CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- "ARCHS=${archs}" \
    "MARKETING_VERSION=${marketing_version}" "CURRENT_PROJECT_VERSION=${build_version}" \
    "SYMROOT=${extensions_build_dir}/build" "OBJROOT=${extensions_build_dir}/obj" build >/dev/null
  for name in "${extensions[@]}"; do
    if [[ ! -d "$(appex_path "${name}")" ]]; then
      echo "[build-simulator-app] エラー: 拡張の成果物が見つからない: $(appex_path "${name}")" >&2
      exit 1
    fi
  done
}

phase_build() {
  if [[ -n "${injected_binary}" ]]; then
    if [[ ! -f "${injected_binary}" ]]; then
      echo "[build-simulator-app] エラー: FANDHE_IOS_APP_BINARY で指定されたバイナリが見つからない: ${injected_binary}" >&2
      exit 1
    fi
    echo "[build-simulator-app] FANDHE_IOS_APP_BINARY 指定によりビルドをスキップ: ${injected_binary}"
    echo "[build-simulator-app] 拡張なし（構造検証のみ。拡張を要る機能は実行時に Unsupported）"
    return 0
  fi

  echo "[build-simulator-app] rustup target add ${target}"
  rustup target add "${target}" >/dev/null

  # FANDHE_IOS_PROFILE は release/debug のみ受け付ける。cargo の組み込みプロファイル名は debug 相当が "dev"
  # （出力ディレクトリのみ `target/<target>/debug/`）という非対称があるため、cargo へ渡す名前と成果物
  # ディレクトリ名を個別に導出する。それ以外の値は成果物パスの導出規約が崩れるため拒否する（A03 兼）。
  local cargo_profile
  case "${profile}" in
    release) cargo_profile="release" ;;
    debug) cargo_profile="dev" ;;
    *)
      echo "[build-simulator-app] エラー: FANDHE_IOS_PROFILE は release または debug のみ対応: ${profile}" >&2
      exit 1
      ;;
  esac

  # macOS 標準の bash 3.2 は `set -u` 下で空配列の `"${arr[@]}"` 展開が unbound variable になる
  # （scripts/build/build-and-sign.sh の同種コメント参照）。`feature_args` は空になりうるため、
  # 配列展開を避け、features 指定の有無で cargo build 呼び出しを分岐させる。
  # `cargo rustc` の追加引数は最終の bin のリンクにだけ渡り、依存を作り直さない。
  local link_arg
  link_arg="link-arg=-Wl,-sectcreate,__TEXT,__entitlements,$(app_group_entitlements)"
  if [[ -n "${cargo_features}" ]]; then
    echo "[build-simulator-app] cargo rustc -p ${package} --bin ${bin_name} --target ${target} --profile ${cargo_profile} --features ${cargo_features}"
    cargo rustc --manifest-path "${repo_root}/Cargo.toml" -p "${package}" --bin "${bin_name}" \
      --target "${target}" --profile "${cargo_profile}" --features "${cargo_features}" -- -C "${link_arg}"
  else
    echo "[build-simulator-app] cargo rustc -p ${package} --bin ${bin_name} --target ${target} --profile ${cargo_profile}"
    cargo rustc --manifest-path "${repo_root}/Cargo.toml" -p "${package}" --bin "${bin_name}" \
      --target "${target}" --profile "${cargo_profile}" -- -C "${link_arg}"
  fi

  local built_binary
  built_binary="$(resolve_built_binary_path)"
  if [[ ! -f "${built_binary}" ]]; then
    echo "[build-simulator-app] エラー: 期待したビルド成果物が見つからない: ${built_binary}" >&2
    exit 1
  fi

  build_extensions
}

# --- フェーズ 2: bundle ----------------------------------------------------
# `.app/` を毎回作り直し（冪等）、バイナリを CFBundleExecutable と同名で配置する。
# 分割実行時は build フェーズが別呼び出しで完了している前提のため、ここでは
# ビルドを再実行せず、決定的パスの成果物が存在することのみを検査する。
phase_bundle() {
  local built_binary
  built_binary="$(resolve_built_binary_path)"
  if [[ ! -f "${built_binary}" ]]; then
    echo "[build-simulator-app] エラー: ビルド成果物が見つからない: ${built_binary}（先に build フェーズを実行してください）" >&2
    exit 1
  fi

  echo "[build-simulator-app] アプリバンドル組み立て: ${app_dir}"
  rm -rf "${app_dir}"
  mkdir -p "${app_dir}"
  cp "${built_binary}" "${app_dir}/${app_name}"
  "${repo_root}/scripts/ios/stage-info-plist.sh" "${app_dir}" "${app_name}"

  if [[ -z "${injected_binary}" ]]; then
    local name
    mkdir -p "${app_dir}/PlugIns"
    for name in "${extensions[@]}"; do
      if [[ ! -d "$(appex_path "${name}")" ]]; then
        echo "[build-simulator-app] エラー: 拡張が見つからない: $(appex_path "${name}")（先に build フェーズを実行してください）" >&2
        exit 1
      fi
      cp -R "$(appex_path "${name}")" "${app_dir}/PlugIns/${name}.appex"
    done
  fi

  # CFBundleExecutable（Info.plist）とバンドル直下の実行体名が一致していることを検証する。
  # 不一致のまま .ipa 化すると、シミュレータが起動時に実行体を解決できず
  # インストール/起動に失敗する（PoC-3 の Info.plist 契約を参照）。
  local plist_executable
  plist_executable="$(python3 - "${app_dir}/Info.plist" <<'PYEOF'
import plistlib
import sys

with open(sys.argv[1], "rb") as f:
    print(plistlib.load(f)["CFBundleExecutable"])
PYEOF
  )"
  if [[ "${plist_executable}" != "${app_name}" ]]; then
    echo "[build-simulator-app] エラー: Info.plist の CFBundleExecutable（${plist_executable}）とバンドル実行体名（${app_name}）が不一致" >&2
    exit 1
  fi
  echo "[build-simulator-app] バンドル組み立て OK: ${app_dir}"
}

# --- フェーズ 3: sign --------------------------------------------------------
# ad-hoc 署名（`codesign --sign - --force` → `--verify`。PoC-3 で実証済み）。証明書・署名鍵・Apple ID を
# 使わないため認証情報は扱わない（security.md A02 参照）。分割実行時は .app の存在を前提検査する。
phase_sign() {
  if [[ ! -d "${app_dir}" ]]; then
    echo "[build-simulator-app] エラー: アプリバンドルが見つからない: ${app_dir}（先に bundle フェーズを実行してください）" >&2
    exit 1
  fi

  if [[ "${skip_sign}" == "1" ]]; then
    echo "[build-simulator-app] FANDHE_IOS_SKIP_SIGN=1 のため署名フェーズをスキップ（未署名・構造検証専用）"
    return 0
  fi

  if ! command -v codesign >/dev/null 2>&1; then
    echo "[build-simulator-app] エラー: codesign が見つからない（署名は macOS 専用ツールが必要）。" >&2
    echo "[build-simulator-app]       Linux 上で構造検証のみ行う場合は FANDHE_IOS_SKIP_SIGN=1 を指定すること。" >&2
    exit 1
  fi

  # --deep を使わないため、拡張 → アプリの順に署名する。entitlements は実行体の __entitlements に埋めてあり、署名には入れない。
  local appex
  for appex in "${app_dir}"/PlugIns/*.appex; do
    [[ -d "${appex}" ]] || continue
    echo "[build-simulator-app] ad-hoc 署名: codesign --sign - --force $(basename "${appex}")"
    codesign --sign - --force "${appex}"
    codesign --verify --verbose=2 "${appex}"
  done

  echo "[build-simulator-app] ad-hoc 署名: codesign --sign - --force ${app_dir}"
  codesign --sign - --force "${app_dir}"

  # 署名の成否を明示的に検証する。未検証のまま .ipa 化すると、署名が壊れた
  # 成果物を「成功」扱いにしてしまう（security.md A08 対策）。
  echo "[build-simulator-app] 署名検証: codesign --verify --verbose=2 ${app_dir}"
  codesign --verify --verbose=2 "${app_dir}"

  # 署名情報の表示はデバッグ用途であり、失敗しても致命的ではないため
  # 非致命（|| true）で扱う（PoC-3 と同方針）。
  codesign -dv "${app_dir}" || true

  echo "[build-simulator-app] ad-hoc 署名 OK: ${app_dir}"
}

# --- フェーズ 4: ipa -------------------------------------------------------
# `Payload/<app>.app` 構造を組み立てて zip 化する（.ipa の実体は zip アーカイブ）。
# 分割実行時は bundle（・必要なら sign）フェーズが別呼び出しで完了している
# 前提のため、.app の存在を前提検査として行う。
phase_ipa() {
  if [[ ! -d "${app_dir}" ]]; then
    echo "[build-simulator-app] エラー: アプリバンドルが見つからない: ${app_dir}（先に bundle フェーズを実行してください）" >&2
    exit 1
  fi

  echo "[build-simulator-app] .ipa 組み立て: ${ipa_path}"
  rm -rf "${ipa_staging_dir}"
  mkdir -p "${ipa_staging_dir}/Payload"
  cp -R "${app_dir}" "${ipa_staging_dir}/Payload/"
  rm -f "${ipa_path}"

  # macOS では zip コマンドが標準搭載だが、本 Linux 開発環境には存在しないため、
  # 標準ライブラリのみで完結する python3 の zipfile モジュールへフォールバックする
  # （A03 対策: 外部入力を経由しない固定パス・固定引数のみを扱う）。
  if command -v zip >/dev/null 2>&1; then
    (cd "${ipa_staging_dir}" && zip -qr "${ipa_path}" Payload)
  elif command -v python3 >/dev/null 2>&1; then
    python3 - "${ipa_staging_dir}" "${ipa_path}" <<'PYEOF'
import os
import sys
import zipfile

staging_dir, ipa_path = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(ipa_path, "w", zipfile.ZIP_DEFLATED) as zf:
    for root, _dirs, files in os.walk(os.path.join(staging_dir, "Payload")):
        for name in files:
            full_path = os.path.join(root, name)
            arcname = os.path.relpath(full_path, staging_dir)
            zf.write(full_path, arcname)
PYEOF
  else
    echo "[build-simulator-app] エラー: zip も python3 も見つからないため .ipa を生成できない" >&2
    exit 1
  fi

  if [[ ! -f "${ipa_path}" ]]; then
    echo "[build-simulator-app] エラー: .ipa の生成に失敗した: ${ipa_path}" >&2
    exit 1
  fi
  echo "[build-simulator-app] .ipa 生成 OK: ${ipa_path}"
}

# --- フェーズ 5: verify（構造検証） -----------------------------------------
# バンドル・.ipa のファイル配置を検査する。署名が要求されていた場合（skip_sign != "1"）は
# `_CodeSignature/CodeResources` の存在も必須とし、フェーズ 3 の `codesign --verify` に加えて成果物側の
# 構造からも署名の痕跡を確認する。署名済みかは成果物の状態でなく呼び出し側の意図（FANDHE_IOS_SKIP_SIGN）
# から導出する（A08）。状態から逆算すると、CodeResources が生成されなかった壊れた成果物を
# 「未署名として黙って成功」させてしまうため。分割実行時は .ipa の存在を前提検査する。
phase_verify() {
  if [[ ! -f "${ipa_path}" ]]; then
    echo "[build-simulator-app] エラー: .ipa が見つからない: ${ipa_path}（先に ipa フェーズを実行してください）" >&2
    exit 1
  fi

  echo "[build-simulator-app] 構造検証:"
  if [[ ! -f "${app_dir}/${app_name}" ]]; then
    echo "[build-simulator-app] エラー: バンドル直下に実行体が存在しない: ${app_dir}/${app_name}" >&2
    exit 1
  fi
  if [[ ! -f "${app_dir}/Info.plist" ]]; then
    echo "[build-simulator-app] エラー: バンドル直下に Info.plist が存在しない: ${app_dir}/Info.plist" >&2
    exit 1
  fi
  # `unzip -l | grep -q` は pipefail 下で grep が先に終了すると unzip が SIGPIPE（141）で終わり、
  # 構造が正しくても「見つからない」と誤判定しうる。一覧をいったん変数へ capture してから照合して避ける。
  # unzip が無い環境向けに、phase 4 と同じく python3 の zipfile へフォールバックする（unzip を必須にしない）。
  local ipa_listing
  if command -v unzip >/dev/null 2>&1; then
    ipa_listing="$(unzip -l "${ipa_path}")"
  elif command -v python3 >/dev/null 2>&1; then
    ipa_listing="$(python3 -m zipfile -l "${ipa_path}")"
  else
    echo "[build-simulator-app] エラー: unzip も python3 も見つからないため .ipa の構造検証ができない" >&2
    exit 1
  fi
  if ! printf '%s\n' "${ipa_listing}" | grep -q "Payload/${app_name}\.app/${app_name}"; then
    echo "[build-simulator-app] エラー: .ipa 内に Payload/${app_name}.app/${app_name} が見つからない" >&2
    exit 1
  fi
  echo "[build-simulator-app]   - ${app_dir}/${app_name} 存在確認 OK"
  echo "[build-simulator-app]   - ${app_dir}/Info.plist 存在確認 OK"
  echo "[build-simulator-app]   - ${ipa_path} 内 Payload/${app_name}.app 構造確認 OK"

  # 署名が要求されていた場合（skip_sign != "1"）のみ、_CodeSignature/CodeResources の存在をバンドル直下・
  # .ipa 内の両方で必須検査する。フェーズ 3 の `codesign --verify` とは別に、.ipa 化の過程で署名済み
  # バンドルが壊れずに取り込まれたかを成果物側から確認する。痕跡が無ければ exit 1（A08。security.md 参照）。
  local name appex_rel
  if [[ -z "${injected_binary}" ]]; then
    for name in "${extensions[@]}"; do
      appex_rel="PlugIns/${name}.appex"
      if [[ ! -f "${app_dir}/${appex_rel}/Info.plist" ]]; then
        echo "[build-simulator-app] エラー: 拡張の Info.plist が存在しない: ${app_dir}/${appex_rel}/Info.plist" >&2
        exit 1
      fi
      if ! printf '%s\n' "${ipa_listing}" | grep -q "Payload/${app_name}\.app/${appex_rel}/Info\.plist"; then
        echo "[build-simulator-app] エラー: .ipa 内に ${appex_rel}/Info.plist が見つからない" >&2
        exit 1
      fi
      echo "[build-simulator-app]   - ${appex_rel} 同梱確認 OK"
    done
  fi

  local signed=0
  if [[ "${skip_sign}" != "1" ]]; then
    signed=1
    if [[ -z "${injected_binary}" ]]; then
      for name in "${extensions[@]}"; do
        appex_rel="PlugIns/${name}.appex"
        if [[ ! -f "${app_dir}/${appex_rel}/_CodeSignature/CodeResources" ]]; then
          echo "[build-simulator-app] エラー: 拡張の署名が見つからない: ${app_dir}/${appex_rel}/_CodeSignature/CodeResources" >&2
          exit 1
        fi
      done
    fi
    if [[ ! -f "${app_dir}/_CodeSignature/CodeResources" ]]; then
      echo "[build-simulator-app] エラー: 署名済みのはずが _CodeSignature/CodeResources が見つからない: ${app_dir}/_CodeSignature/CodeResources" >&2
      exit 1
    fi
    if ! printf '%s\n' "${ipa_listing}" | grep -q "Payload/${app_name}\.app/_CodeSignature/CodeResources"; then
      echo "[build-simulator-app] エラー: .ipa 内に Payload/${app_name}.app/_CodeSignature/CodeResources が見つからない" >&2
      exit 1
    fi
    echo "[build-simulator-app]   - ${app_dir}/_CodeSignature/CodeResources 存在確認 OK"
    echo "[build-simulator-app]   - ${ipa_path} 内 _CodeSignature/CodeResources 構造確認 OK"
  fi

  echo "[build-simulator-app] 完了: ${app_dir} / ${ipa_path}"
  if [[ "${signed}" -eq 1 ]]; then
    echo "[build-simulator-app] 本成果物は ad-hoc 署名済み（codesign --sign - --force）。"
    echo "[build-simulator-app]       実配布署名・notarization は REQ-12（別スコープ）で扱う。"
  else
    echo "[build-simulator-app] 注意: FANDHE_IOS_SKIP_SIGN=1 指定により本成果物は未署名であり、"
    echo "[build-simulator-app]       構造検証専用（シミュレータ実インストール・実配布不可）。"
  fi
}

# --- ディスパッチ -----------------------------------------------------------
# 引数なし（all）は 5 フェーズを順に実行する。
case "${requested_phase}" in
  all)
    phase_build
    phase_bundle
    phase_sign
    phase_ipa
    phase_verify
    ;;
  build) phase_build ;;
  bundle) phase_bundle ;;
  sign) phase_sign ;;
  ipa) phase_ipa ;;
  verify) phase_verify ;;
esac

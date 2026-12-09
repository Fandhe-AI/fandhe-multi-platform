#!/usr/bin/env bash
# iOS 実機での fandhe / ネイティブ SDK 比較コールドスタート計測スクリプト（TASK-5.1 / REQ-5）。
#
# - 規約: scripts/ios/verify-simulator-render.sh・build-simulator-app.sh と同じく macOS 限定・冪等・
#   進捗ログは stderr / 結果は stdout 末尾に整形出力。対象はシミュレータでなく実機で、`xcrun devicectl`
#   経由でインストール・起動・ログ取得を行う。計測本体（フェーズ 5）は `--console`（Xcode 16 で追加）を
#   使うため Xcode 16+ が必須（`--terminate-existing` は Xcode 15 から。フェーズ 1 は両者を区別して検査する）。
# - 前提: TASK-18.2（Issue #12、Apple Developer Program の開発署名）が未完了なら、署名フェーズ
#   （フェーズ 2）で fail-fast する。
# - fandhe 側の計測: `crates/fandhe-gallery/src/demo/cold_start.rs` の `ColdStartProbe` が、計測の起点
#   （`crates/fandhe-gallery/src/main.rs` の iOS 版 `main`）から初回フレーム描画完了までの経過時間を
#   `COLD_START_MS=<value>` 形式で stderr へ出す契約。本スクリプトは devicectl のコンソール出力から抽出する。
# - ネイティブ比較側: `benchmarks/coldstart/ios-native/` の SwiftUI アプリが `main.swift` 冒頭を `t0` として
#   同形式で出力する。両者の t0 はプロセス内の最初期の地点で、dyld・プロセス起動時間は含まれない近似。
# - 実行環境: `xcodebuild` / `devicectl` は macOS + Xcode 限定のため、Linux では手順を案内して失敗する
#   （ci.md 準拠で Xcode 等は自動インストールしない）。
#
# 環境変数:
#   FANDHE_IOS_DEVICE_UDID   必須（macOS 実行時）。対象実機の UDID（Finder・Xcode の UDID でも、
#                            `xcrun devicectl list devices` の Identifier でもよい）。
#                            値はログへ出力しない（個体識別子の記載禁止・security.md）。
#   FANDHE_IOS_TEAM_ID       必須（macOS 実行時）。Apple Developer Team ID。環境変数経由でのみ受け取り、
#                            リポジトリ・ログには書かない（security.md）。
#   FANDHE_COLD_START_TRIALS 既定: 5（各実装の試行回数。中央値を採用する）。
# 使い方: scripts/ios/measure-cold-start.sh
set -euo pipefail

unset CDPATH

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P)"
repo_root="$(cd -- "${script_dir}/../.." >/dev/null 2>&1 && pwd -P)"

# devicectl の console 出力の一時退避先（target/ 配下に置き、リポジトリ管理下を汚さない）。
launch_console_tmp_dir="${repo_root}/target/ios-cold-start"
mkdir -p "${launch_console_tmp_dir}"
trials="${FANDHE_COLD_START_TRIALS:-5}"

log() {
  echo "[measure-cold-start-ios] $*" >&2
}

fail() {
  echo "[measure-cold-start-ios] エラー: $*" >&2
  exit 1
}

case "${trials}" in
  ''|*[!0-9]*)
    fail "FANDHE_COLD_START_TRIALS は正の整数のみ対応: ${trials}"
    ;;
esac
[ "${trials}" -ge 1 ] || fail "FANDHE_COLD_START_TRIALS は 1 以上を指定してください"

# --- フェーズ 1: 環境検査（macOS 限定） -------------------------------------
if [[ "$(uname -s)" != "Darwin" ]]; then
  fail "本スクリプトは macOS 上でのみ実行できます（Xcode ツールチェーン・
  xcrun devicectl 必須）。手順:
  1. macOS + Xcode 16+ 環境で本スクリプトを実行する（フェーズ 5 の計測本体が
     devicectl device process launch --console（Xcode 16 以降で追加）を使うため）
  2. TASK-18.2（Apple Developer 証明書、Issue #12）が完了していることを確認する
  3. FANDHE_IOS_DEVICE_UDID / FANDHE_IOS_TEAM_ID を設定して再実行する"
fi

for tool in xcrun xcodebuild rustup cargo xcodegen python3; do
  command -v "${tool}" >/dev/null 2>&1 || fail "${tool} が見つかりません（Xcode / xcodegen 導入を確認してください）"
done
# `script`（BSD 版、疑似 TTY 割り当て用。フェーズ 5 の devicectl console 出力取得で使用）は
# macOS 標準搭載のため、上記ツール群とは別に単独で検査する。
command -v script >/dev/null 2>&1 || fail "script コマンドが見つかりません（macOS 標準搭載のはずです。PATH を確認してください）"

# `devicectl device process launch` の `--terminate-existing`（Xcode 15+）と `--console`（Xcode 16+。
# 起動したプロセスの出力を中継し、COLD_START_MS= 行の抽出元になる）が使えることを事前に検査する。
# 非対応のまま進むと、フェーズ 5 の抽出失敗で「アプリの出力を確認してください」という見当違いの
# メッセージになり、真因（devicectl のバージョン）に気付きにくい。Xcode 15 は `--terminate-existing` だけ
# 通るため、両オプションを個別に検査して Xcode 16+ を要求する。

# `set -o pipefail` 下で `devicectl ... --help | grep -q ...` を直接パイプすると、grep が早期に終了した際に
# devicectl が SIGPIPE で非ゼロ終了し、フラグがあっても fail 分岐に入る（false-fail）。
# 先に出力をキャプチャしてから grep し、devicectl の終了コードがパイプラインに影響されないようにする。
devicectl_help="$(xcrun devicectl device process launch --help 2>&1 || true)"
printf '%s\n' "${devicectl_help}" | grep -q -- "--terminate-existing" \
  || fail "お使いの devicectl は --terminate-existing に対応していません
  （Xcode 16 以上が必要です）。Xcode のバージョンを確認してください。"
printf '%s\n' "${devicectl_help}" | grep -q -- "--console" \
  || fail "お使いの devicectl は --console に対応していません
  （本スクリプトの計測本体（フェーズ 5）はこのオプションで COLD_START_MS=
  出力を取得するため、Xcode 16 以上が必要です）。Xcode のバージョンを
  確認してください。"

device_udid="${FANDHE_IOS_DEVICE_UDID:-}"
team_id="${FANDHE_IOS_TEAM_ID:-}"
[ -n "${device_udid}" ] || fail "FANDHE_IOS_DEVICE_UDID が未設定です（対象実機の UDID を指定してください。値はログへ出力されません）。"
[ -n "${team_id}" ] || fail "FANDHE_IOS_TEAM_ID が未設定です（Apple Developer Team ID。TASK-18.2 完了後に人間担当が設定します）。"

# --- フェーズ 2: 実機の接続確認（devicectl） --------------------------------
# 指定値（Finder・Xcode の UDID か devicectl の Identifier）から実機を引き、2 つの値を別々に持つ。
# - device_udid: devicectl の Identifier（devicectl 用）
# - xcodebuild_udid: UDID（xcodebuild -destination 用。-showdestinations の id と同じ値。空なら Identifier）
# シミュレーターは対象外（scripts/ios/lib/devicectl-devices.py）。A03 対策: 形を検査してから渡す。
if [[ ! "${device_udid}" =~ ^[0-9A-Fa-f-]{8,64}$ ]]; then
  fail "FANDHE_IOS_DEVICE_UDID の形式が不正です（16 進数とハイフンのみ）。"
fi

devices_json="$(mktemp)"
xcrun devicectl list devices --json-output "${devices_json}" >/dev/null 2>&1 || true
device_row="$(python3 "${script_dir}/lib/devicectl-devices.py" "${devices_json}" "${device_udid}" 2>/dev/null | head -n 1 || true)"
rm -f "${devices_json}"
device_udid="$(cut -f2 <<<"${device_row}")"
xcodebuild_udid="$(cut -f3 <<<"${device_row}")"
xcodebuild_udid="${xcodebuild_udid:-${device_udid}}"
if [[ -z "${device_udid}" ]]; then
  fail "指定された UDID の実機が devicectl から見つかりません（シミュレーターは対象外）。USB/Wi-Fi 接続・
  デバイスの信頼済み状態を確認してください（人間担当手順）。"
fi
log "実機接続確認 OK"

# --- フェーズ 3: fandhe 側ビルド・バンドル・実機署名 ------------------------
# 実機向けは scripts/ios/build-simulator-app.sh（aarch64-apple-ios-sim 固定・ad-hoc 署名専用）と同じ
# 「cargo build → .app 手組み → codesign」を、実機ターゲット（aarch64-apple-ios）・実署名（Team ID・
# プロビジョニングプロファイル）向けに本スクリプト内で行う。シミュレータ検証と実機計測は目的も署名要件
# （ad-hoc / 実署名）も異なるため共通化せず、build-simulator-app.sh は改修しない。
fandhe_target="aarch64-apple-ios"
fandhe_bin_name="fandhe-gallery-desktop"
fandhe_app_name="FandheIosApp"
# Info.plist は機能 crate の宣言とアプリ設定から生成する（配置は scripts/ios/stage-info-plist.sh）。
"${repo_root}/scripts/build/gen-gallery.sh" || fail "cargo fandhe gen に失敗しました"

fandhe_out_dir="${repo_root}/target/ios-device"
mkdir -p "${fandhe_out_dir}"
fandhe_app_dir="${fandhe_out_dir}/${fandhe_app_name}.app"

provisioning_profile="${FANDHE_IOS_PROVISIONING_PROFILE:-}"
codesign_identity="${FANDHE_IOS_CODESIGN_IDENTITY:-}"
[ -n "${provisioning_profile}" ] || fail "FANDHE_IOS_PROVISIONING_PROFILE が未設定です
（TASK-18.2 完了後に人間担当が .mobileprovision のパスを指定してください。値・
ファイル内容はリポジトリ・ログに一切含めません）。"
[ -n "${codesign_identity}" ] || fail "FANDHE_IOS_CODESIGN_IDENTITY が未設定です
（例: \"Apple Development: <氏名> (<TEAMID>)\"。security find-identity -p codesigning
-v で確認できます）。"
[ -f "${provisioning_profile}" ] || fail "FANDHE_IOS_PROVISIONING_PROFILE で指定されたファイルが見つかりません（値はログへ出力しません）。"

log "rustup target add ${fandhe_target}"
rustup target add "${fandhe_target}" >/dev/null

# `cold-start-probe` feature（既定 off、`crates/fandhe-gallery/Cargo.toml` 参照）を明示的に有効化する。
# 無効だと iOS 版 `main` は `ColdStartProbe` を経由せず `COLD_START_MS=` を出力しないため、計測時のみ opt-in する。
log "cargo build -p fandhe-gallery --bin ${fandhe_bin_name} --target ${fandhe_target} --profile release --features fandhe-gallery/cold-start-probe"
cargo build --manifest-path "${repo_root}/Cargo.toml" -p fandhe-gallery --bin "${fandhe_bin_name}" \
  --target "${fandhe_target}" --profile release --features fandhe-gallery/cold-start-probe

fandhe_built_binary="${repo_root}/target/${fandhe_target}/release/${fandhe_bin_name}"
[ -f "${fandhe_built_binary}" ] || fail "ビルド成果物が見つかりません: ${fandhe_built_binary}"

log "アプリバンドル組み立て: ${fandhe_app_dir}"
rm -rf "${fandhe_app_dir}"
mkdir -p "${fandhe_app_dir}"
cp "${fandhe_built_binary}" "${fandhe_app_dir}/${fandhe_app_name}"
"${repo_root}/scripts/ios/stage-info-plist.sh" "${fandhe_app_dir}" "${fandhe_app_name}" \
  || fail "Info.plist の配置に失敗しました"
# 実機インストールにはプロビジョニングプロファイルの同梱が必須（TeamID・
# entitlements の解決に使われる。中身（証明書チェーン）はリポジトリに書き出さず、
# バンドル内へコピーするのみ）。
cp "${provisioning_profile}" "${fandhe_app_dir}/embedded.mobileprovision"

# 手組みバンドルの codesign は、Xcode 経由と異なり provisioning profile から entitlements
# （application-identifier・Team ID 等）を自動継承せず、付けないと実機へのインストール・起動が
# entitlement 不一致で失敗し得る。provisioning profile から entitlements plist を抽出して明示的に渡す。
# 抽出結果は gitignore 済みの target/ 配下（fandhe_out_dir）にのみ書き、codesign 完了後に削除する。
entitlements_plist="${fandhe_out_dir}/entitlements.plist"
security cms -D -i "${provisioning_profile}" > "${fandhe_out_dir}/embedded-profile.plist"
/usr/libexec/PlistBuddy -x -c "Print :Entitlements" "${fandhe_out_dir}/embedded-profile.plist" > "${entitlements_plist}"
rm -f "${fandhe_out_dir}/embedded-profile.plist"

log "実署名: codesign --sign \"<identity>\" --entitlements <profile 抽出分> --force ${fandhe_app_dir}"
codesign --sign "${codesign_identity}" --entitlements "${entitlements_plist}" --force "${fandhe_app_dir}"
codesign --verify --verbose=2 "${fandhe_app_dir}"
rm -f "${entitlements_plist}"
log "fandhe 側ビルド・署名 OK: ${fandhe_app_dir}"

# --- フェーズ 4: ネイティブ比較アプリ（SwiftUI）のビルド・実機署名 ----------
native_apple_dir="${repo_root}/benchmarks/coldstart/ios-native"
native_project_yml="${native_apple_dir}/project.yml"
native_xcodeproj="${native_apple_dir}/FandheColdStartNative.xcodeproj"
[ -f "${native_project_yml}" ] || fail "比較アプリの project.yml が見つかりません: ${native_project_yml}"

log "xcodegen generate --spec ${native_project_yml}"
xcodegen generate --spec "${native_project_yml}" --project "${native_apple_dir}"
[ -d "${native_xcodeproj}" ] || fail "比較アプリの xcodeproj 生成に失敗しました: ${native_xcodeproj}"

native_build_dir="${repo_root}/target/ios-device-native"
mkdir -p "${native_build_dir}"
# DerivedData の既定パス（~/Library/Developer/Xcode/DerivedData/...）は非決定的な
# ハッシュ付きサブディレクトリを含み後段の成果物探索が脆くなるため、
# `CONFIGURATION_BUILD_DIR` でリポジトリ内の決定的パスへ出力先を固定する。
log "xcodebuild build -project ${native_xcodeproj} -scheme FandheColdStartNative -configuration Release -destination id=<UDID>"
# scheme ベースビルドは `-configuration` 省略で Debug になる。fandhe 側は cargo の `--profile release` の
# ため、明示的に Release を指定して両実装のビルド構成を揃える（揃えないとネイティブ側が最適化なしに
# なり、コールドスタート計測が非対称になる）。
xcodebuild build \
  -project "${native_xcodeproj}" \
  -scheme "FandheColdStartNative" \
  -configuration Release \
  -destination "id=${xcodebuild_udid}" \
  -allowProvisioningUpdates \
  -derivedDataPath "${native_build_dir}/DerivedData" \
  CONFIGURATION_BUILD_DIR="${native_build_dir}/build" \
  DEVELOPMENT_TEAM="${team_id}" \
  CODE_SIGN_IDENTITY="${codesign_identity}"

# --- フェーズ 5: インストール・計測本体（devicectl） ------------------------
# `devicectl device process launch --console` は起動したプロセスの標準出力/
# 標準エラー出力を呼び出し元の端末へ中継する（Xcode 16+。冒頭コメント・
# フェーズ 1 の前提条件チェック参照）。fandhe/ネイティブとも
# `COLD_START_MS=<value>` 行を出力する契約（本ファイル冒頭コメント参照）のため、
# この出力から抽出する。
median() {
  local sorted
  sorted="$(printf '%s\n' "$@" | sort -n)"
  local count="$#"
  local mid_index=$(( (count + 1) / 2 ))
  printf '%s\n' "${sorted}" | sed -n "${mid_index}p"
}

extract_cold_start_ms() {
  # `--console` の出力から `COLD_START_MS=<数値>;` の数値部分だけを抽出する。`script`（疑似 TTY 経由の記録。
  # 下記 run_trials 参照）は CR を挟むことがあるため先に取り除く。末尾の `;`（fandhe 側
  # `crates/fandhe-gallery/src/demo/cold_start.rs`・ネイティブ側 `ContentView.swift` が出す行終端マーカー）を
  # 正規表現に必須で含めるのは、pty の折り返しで数値が途中改行されたとき断片（例: `COLD_START_MS=12`）を
  # 正しい値として抽出せず、抽出失敗として fail-fast させるため。
  tr -d '\r' | grep -oE "COLD_START_MS=[0-9]+;" | tail -n1 | sed -E 's/^COLD_START_MS=([0-9]+);$/\1/'
}

run_trials() {
  local label="$1"
  local bundle_id="$2"
  local app_path="$3"
  local -a values=()
  local i
  log "adb 相当（devicectl）install: ${app_path}"
  # `run_trials` は戻り値（中央値）を `$( ... )` で受け取るため、devicectl の進捗出力が標準出力に漏れると
  # 戻り値へ混入して数値判定が壊れる（scripts/android/measure-cold-start.sh と同じ理由）。
  # 進捗は案内しないため /dev/null へ捨てる（失敗時は非 0 終了で set -e により停止するので情報は失われない）。
  xcrun devicectl device install app --device "${device_udid}" "${app_path}" >/dev/null
  for ((i = 1; i <= trials; i++)); do
    log "  [${label}] 試行 ${i}/${trials}"
    # `devicectl device process terminate` は `--bundle-id` を受け付けず `--pid` のみを受理し、`--pid` を使うには
    # `devicectl device info processes` から毎回 PID を検索する必要があり出力形式に依存して脆い。そのため事前
    # terminate には頼らず、起動コマンドの `--terminate-existing` で「起動直前に同一 bundle-id の実行中
    # インスタンスを終了する」ことを devicectl に保証させる（2 回目以降の試行を確実にコールドスタートにする）。
    # 下記ウォッチドッグが kill するのはローカルの `--console` ホストプロセスだけで、実機上のアプリは終了させない。
    sleep 1
    local value
    # `--console` はプロセス終了まで出力を中継し続ける。fandhe / ネイティブ比較アプリは `COLD_START_MS=` 出力後も
    # 起動状態を維持する（GUI アプリ）ため、放置すると devicectl が終了せずハングする。バックグラウンド実行 +
    # ウォッチドッグで一定時間後に強制終了する（macOS には GNU coreutils の `timeout` が既定で無いため自前）。
    local launch_pid
    # `devicectl device process launch --console` は呼び出し元の標準出力が TTY かどうかで挙動を変える。
    # バックグラウンド実行 + リダイレクトのみ（TTY 無し）では `COLD_START_MS=` 行がストリームされず抽出が
    # 毎回失敗し得るため、`script -q` で疑似 TTY を割り当てて devicectl を起動し、その出力をファイルへ記録する。
    script -q "${launch_console_tmp_dir}/.launch-console.tmp" \
      xcrun devicectl device process launch --console --terminate-existing --device "${device_udid}" "${bundle_id}" \
      >/dev/null 2>&1 &
    launch_pid=$!
    # `script` は子プロセス（xcrun 経由の devicectl）へ SIGTERM を転送しないため、`launch_pid` だけを kill すると
    # 下位（script → xcrun → devicectl）が孤児として残り、pty のスレーブ側を握ったまま次回試行の `--console` と
    # 競合しうる。`pgrep -P` でプロセスツリーを辿り、末端（devicectl）から順に TERM を送る。
    ( sleep 15
      local descendant child
      for descendant in $(pgrep -P "${launch_pid}" 2>/dev/null || true); do
        for child in $(pgrep -P "${descendant}" 2>/dev/null || true); do
          kill -TERM "${child}" >/dev/null 2>&1 || true
        done
        kill -TERM "${descendant}" >/dev/null 2>&1 || true
      done
      kill -TERM "${launch_pid}" >/dev/null 2>&1 || true
    ) &
    local watchdog_pid=$!
    wait "${launch_pid}" 2>/dev/null || true
    kill "${watchdog_pid}" >/dev/null 2>&1 || true
    value="$(extract_cold_start_ms < "${launch_console_tmp_dir}/.launch-console.tmp" || true)"
    rm -f "${launch_console_tmp_dir}/.launch-console.tmp"
    [ -n "${value}" ] || fail "${label} の COLD_START_MS 抽出に失敗しました（試行 ${i}）。
    アプリが COLD_START_MS= 行を出力しているか確認してください。"
    log "    COLD_START_MS=${value}"
    values+=("${value}")
    sleep 2
  done
  median "${values[@]}"
}

fandhe_bundle_id="com.fandhe.iosapp"
native_bundle_id="com.fandhe.coldstart.native"
native_app_build_dir="${native_build_dir}/build/FandheColdStartNative.app"

log "fandhe 実装の計測を開始します（${trials} 回）"
fandhe_median="$(run_trials "fandhe" "${fandhe_bundle_id}" "${fandhe_app_dir}")"

log "ネイティブ比較実装の計測を開始します（${trials} 回）"
[ -d "${native_app_build_dir}" ] || fail "ネイティブ比較アプリの .app が見つかりません: ${native_app_build_dir}"
native_median="$(run_trials "native" "${native_bundle_id}" "${native_app_build_dir}")"

# --- フェーズ 6: 後片付け ------------------------------------------------------
xcrun devicectl device uninstall app --device "${device_udid}" "${fandhe_bundle_id}" >/dev/null 2>&1 || true
xcrun devicectl device uninstall app --device "${device_udid}" "${native_bundle_id}" >/dev/null 2>&1 || true

# --- フェーズ 7: 判定・整形出力 -----------------------------------------------

absolute_gate_ms=400
absolute_verdict="NG"
if [ "${fandhe_median}" -le "${absolute_gate_ms}" ]; then
  absolute_verdict="OK"
fi

relative_pct="N/A"
relative_verdict="参考（絶対値主判定）"
if [ "${native_median}" -gt 0 ]; then
  relative_pct=$(( (fandhe_median - native_median) * 100 / native_median ))
  if [ "${relative_pct}" -le 30 ]; then
    relative_verdict="OK（参考）"
  else
    relative_verdict="NG（参考、絶対値主判定を優先）"
  fi
fi

log "=== 計測結果（中央値、${trials} 回試行） ==="
log "fandhe 実装      : ${fandhe_median} ms"
log "ネイティブ比較実装: ${native_median} ms"
log "絶対値判定（400ms 以内）: ${absolute_verdict}"
log "相対値（ネイティブ比、参考指標）: ${relative_pct}% -> ${relative_verdict}"
log ""
log "結果記録テンプレートへの転記値:"
log "  | iOS | ${fandhe_median} | ${native_median} | ${relative_pct} | ${absolute_verdict} |"

log "完了。上記の結果を控えてください。"

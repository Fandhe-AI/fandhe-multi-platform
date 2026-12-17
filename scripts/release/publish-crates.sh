#!/usr/bin/env bash
# 公開する workspace の crate を、依存の下から順に crates.io へ `cargo publish` する。止まっても同じコマンドで続きから流せる。
#
# 対応: REQ-21 / TASK-21.6、Issue #1217。公開する crate（`publish = false` でないもの）の判定は verify-package.sh と同じ。
# 呼び出し元: 公開する人の手元（`cargo login` 済み）。CI からは呼ばない。トークンは読まず、cargo の設定に任せる。
#
# 処理:
#   1. `cargo metadata` で公開する crate と、その間の依存（dev・build を含む）を集め、tsort で依存の下から並べる。
#      dev 依存も版付きで公開物の manifest に残り、crates.io が依存先の存在を確かめるため含める
#   2. crate ごとに crates.io の sparse index を読み、同じ版があれば飛ばす。`cargo publish --workspace` は
#      公開済みの crate が 1 つでもあると何も送らずに止まるため、続きから流せるよう自前で並べる
#   3. 無ければ `cargo publish -p <crate> --locked --registry crates-io` を実行する。公開先は確認先の index と
#      同じ crates.io に固定する（`CARGO_REGISTRY_DEFAULT` で別の registry を既定にしていても）。429（新しい crate の
#      公開上限。crates.io の既定は 5 個の後 10 分に 1 個）なら待って同じ crate をやり直し、ほかの失敗はその場で止める
#
# 使い方: publish-crates.sh [--dry-run]
#   --dry-run  送らずに「順番 版 公開済みか」を 1 行ずつ出す
# 環境変数:
#   FANDHE_PUBLISH_WAIT_SECS  429 の後に待つ秒数（既定 600）
#   FANDHE_PUBLISH_INDEX_URL  sparse index の URL（既定 https://index.crates.io。試験で差し替える）
set -euo pipefail

cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."

# 引数の誤り（2 個以上・空文字・知らない引数）は、--dry-run のつもりで本番に進まないよう公開の前に止める。
dry_run=0
if [[ $# -eq 1 && "$1" == --dry-run ]]; then
  dry_run=1
elif [[ $# -ne 0 ]]; then
  echo "エラー: 不明な引数: $*（使い方: publish-crates.sh [--dry-run]）" >&2
  exit 2
fi
wait_secs="${FANDHE_PUBLISH_WAIT_SECS:-600}"
[[ "${wait_secs}" =~ ^[0-9]+$ ]] || { echo "エラー: FANDHE_PUBLISH_WAIT_SECS は 0 以上の整数" >&2; exit 2; }
index_url="${FANDHE_PUBLISH_INDEX_URL:-https://index.crates.io}"
command -v jq >/dev/null 2>&1 || { echo "エラー: jq が見つかりません" >&2; exit 1; }

# 公開する crate を「名前 版」で、依存の下から並べる（自分自身との組で依存の無い crate も tsort に載せる）。
metadata="$(cargo metadata --format-version 1 --no-deps --locked)"
versions="$(jq -r '.packages[] | select(.publish != []) | "\(.name) \(.version)"' <<<"${metadata}")"
order="$(jq -r '[.packages[] | select(.publish != []) | .name] as $pub
  | .packages[] | select(.publish != []) | .name as $n
  | "\($n) \($n)", (.dependencies[] | select(.name as $d | $pub | index($d)) | "\(.name) \($n)")' <<<"${metadata}" | tsort)"

# sparse index のパス（https://doc.rust-lang.org/cargo/reference/registry-index.html#index-files）。
index_path() {
  local n
  n="$(tr '[:upper:]' '[:lower:]' <<<"$1")"
  case "${#n}" in
    1) echo "1/${n}" ;;
    2) echo "2/${n}" ;;
    3) echo "3/${n:0:1}/${n}" ;;
    *) echo "${n:0:2}/${n:2:2}/${n}" ;;
  esac
}

# $1 の版 $2 が crates.io にあれば真。index が 404 なら未公開。ほかの失敗は止める（公開済みの取り違えを防ぐ）。
published() {
  local out code
  out="$(curl -sS --retry 3 --max-time 30 -w '\n%{http_code}' "${index_url}/$(index_path "$1")")" || { echo "エラー: index を読めない: $1" >&2; exit 1; }
  code="${out##*$'\n'}"
  case "${code}" in
    200) grep -qF "\"vers\":\"$2\"" <<<"${out%$'\n'*}" ;;
    404) return 1 ;;
    *) echo "エラー: index の応答が HTTP ${code}: $1" >&2; exit 1 ;;
  esac
}

log="$(mktemp)"
trap 'rm -f "${log}"' EXIT

while read -r name <&3; do
  version="$(awk -v n="${name}" '$1 == n { print $2 }' <<<"${versions}")"
  if published "${name}" "${version}"; then
    echo "公開済み ${name} ${version}"
    continue
  fi
  if [[ "${dry_run}" -eq 1 ]]; then
    echo "公開する ${name} ${version}"
    continue
  fi
  until cargo publish -p "${name}" --locked --registry crates-io 2>&1 | tee "${log}"; [[ "${PIPESTATUS[0]}" -eq 0 ]]; do
    grep -q 'status 429' "${log}" || { echo "エラー: ${name} の公開に失敗（429 以外）。直してから同じコマンドで続きから流す" >&2; exit 1; }
    echo "429: ${wait_secs} 秒待って ${name} をやり直す" >&2
    sleep "${wait_secs}"
  done
done 3<<<"${order}"

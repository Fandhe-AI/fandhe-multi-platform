#!/usr/bin/env bash
# scripts/release/publish-crates.sh の自己チェック。crates.io へは何も送らない。
#
# curl と `cargo publish` を偽物に差し替え（PATH の先頭）、index の中身と publish の結果を作って確かめる。
# - 並びが依存の下からで、公開する crate がすべて Cargo.toml の版で 1 回ずつ出る
# - index に同じ版があれば飛ばし、違う版だけなら公開する
# - 429 なら同じ crate をやり直し、429 以外の失敗はその場で止める
set -uo pipefail

root="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
target="${root}/scripts/release/publish-crates.sh"
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

real_cargo="$(command -v cargo)"
mkdir -p "${work}/bin" "${work}/index"
# 偽の curl: 最後の引数の URL の index 以降を ${work}/index から返す。無ければ 404。FAKE_500 の crate は 500。
cat >"${work}/bin/curl" <<EOF
#!/usr/bin/env bash
f="${work}/index/\${@: -1}"
f="\${f/\$FANDHE_PUBLISH_INDEX_URL\//}"
[[ "\${f##*/}" == "\${FAKE_500:-}" ]] && { printf '\n500'; exit 0; }
if [[ -f "\${f}" ]]; then cat "\${f}"; printf '\n200'; else printf '\n404'; fi
EOF
# 偽の cargo: publish だけを差し替え、呼ばれた crate を記録する。FAKE_429 の crate は 1 回目だけ 429、FAKE_FAIL の crate は常に失敗。
cat >"${work}/bin/cargo" <<EOF
#!/usr/bin/env bash
[[ "\$1" == publish ]] || exec "${real_cargo}" "\$@"
echo "\$3" >>"${work}/calls"
echo "\$*" >>"${work}/args"
if [[ "\$3" == "\${FAKE_429:-}" && ! -f "${work}/429-done" ]]; then
  touch "${work}/429-done"; echo 'error: the remote server responded with an error (status 429 Too Many Requests)'; exit 101
fi
[[ "\$3" == "\${FAKE_FAIL:-}" ]] && { echo 'error: something else'; exit 101; }
exit 0
EOF
chmod +x "${work}/bin/curl" "${work}/bin/cargo"
export PATH="${work}/bin:${PATH}"
export FANDHE_PUBLISH_INDEX_URL="https://index.test" FANDHE_PUBLISH_WAIT_SECS=0

fail=0
check() { # check <説明> <コマンド...>: コマンドが成功すれば OK
  local desc="$1"
  shift
  if "$@"; then echo "[publish-crates-test] OK: ${desc}"; else echo "[publish-crates-test] NG: ${desc}" >&2; fail=$((fail + 1)); fi
}
not() { ! "$@"; }

metadata="$("${real_cargo}" metadata --format-version 1 --no-deps --locked --manifest-path "${root}/Cargo.toml")"
expected="$(jq -r '.packages[] | select(.publish != []) | "公開する \(.name) \(.version)"' <<<"${metadata}" | sort)"
core_version="$(jq -r '.packages[] | select(.name == "fandhe-core") | .version' <<<"${metadata}")"

# 1. index が空なら全部を Cargo.toml の版で 1 回ずつ、依存の下から出す。
out="$(bash "${target}" --dry-run)"
check '公開する crate がすべて Cargo.toml の版で 1 回ずつ出る' test "$(sort <<<"${out}")" == "${expected}"
bad="$(jq -r '[.packages[] | select(.publish != []) | .name] as $pub | .packages[] | select(.publish != []) | .name as $n
  | .dependencies[] | select(.name as $d | $pub | index($d)) | "\(.name) \($n)"' <<<"${metadata}" \
  | awk 'NR == FNR { pos[$2] = FNR; next } pos[$1] >= pos[$2]' <(cat <<<"${out}") -)"
check "依存（dev・build を含む）が依存元より先に出る ${bad}" test -z "${bad}"

# 2. 同じ版は飛ばし、違う版だけなら公開する。
mkdir -p "${work}/index/fa/nd"
printf '{"name":"fandhe-core","vers":"%s"}\n' "${core_version}" >"${work}/index/fa/nd/fandhe-core"
printf '{"name":"fandhe-device","vers":"0.0.1"}\n{"name":"fandhe-device","vers":"%s-rc.1"}\n' "${core_version}" \
  >"${work}/index/fa/nd/fandhe-device"
out="$(bash "${target}" --dry-run)"
check '同じ版が index にあれば飛ばす' grep -qx "公開済み fandhe-core ${core_version}" <<<"${out}"
check '違う版（同じ版の pre-release を含む）だけなら公開する' grep -q '^公開する fandhe-device ' <<<"${out}"

# 3. 429 は待って同じ crate をやり直し、最後まで流す。公開済みは cargo を呼ばない。
FAKE_429=fandhe-runtime bash "${target}" >/dev/null 2>&1 && rc=0 || rc=$?
check '429 の後も最後まで流れて終了コード 0' test "${rc}" -eq 0
check '429 の crate を 2 回呼ぶ' test "$(grep -cx fandhe-runtime "${work}/calls")" -eq 2
check '公開済みの crate は cargo publish を呼ばない' not grep -qx fandhe-core "${work}/calls"
check "cargo publish に毎回 --registry crates-io を付ける（確認先の index と公開先を合わせる）" \
  not grep -qv -- "--registry crates-io" "${work}/args"

# 4. 429 以外の失敗はその場で止める（後の crate を呼ばない）。
rm -f "${work}/calls"
FAKE_FAIL=fandhe-device bash "${target}" >/dev/null 2>&1 && rc=0 || rc=$?
check '429 以外の失敗で終了コード 1' test "${rc}" -eq 1
check '失敗の後の crate（fandhe）を呼ばない' not grep -qx fandhe "${work}/calls"

# 5. index が 200・404 以外を返したら、公開済みとも未公開とも決めずに止める。
rm -f "${work}/calls"
FAKE_500=fandhe-runtime bash "${target}" >/dev/null 2>&1 && rc=0 || rc=$?
check 'index が 500 なら終了コード 1' test "${rc}" -eq 1
check 'index が 500 の crate を公開しない' not grep -qx fandhe-runtime "${work}/calls"

# 6. 待ち秒数の誤りと不明な引数は始める前に止める。
FANDHE_PUBLISH_WAIT_SECS=abc bash "${target}" --dry-run >/dev/null 2>&1 && rc=0 || rc=$?
check '待ち秒数が整数でなければ終了コード 2' test "${rc}" -eq 2
bash "${target}" --bogus >/dev/null 2>&1 && rc=0 || rc=$?
check '不明な引数で終了コード 2' test "${rc}" -eq 2
# 2 個以上・空文字の引数も止める（`"" --dry-run` で --dry-run を読み落として本番に進まない）。
rm -f "${work}/calls"
bash "${target}" --dry-run --extra >/dev/null 2>&1 && rc=0 || rc=$?
check '引数が 2 個（--dry-run --extra）なら終了コード 2' test "${rc}" -eq 2
bash "${target}" '' --dry-run >/dev/null 2>&1 && rc=0 || rc=$?
check '引数が 2 個（"" --dry-run）なら終了コード 2' test "${rc}" -eq 2
bash "${target}" '' >/dev/null 2>&1 && rc=0 || rc=$?
check '空文字の引数なら終了コード 2' test "${rc}" -eq 2
check '引数の誤りでは cargo publish を呼ばない' test ! -e "${work}/calls"

[[ "${fail}" -eq 0 ]] || { echo "[publish-crates-test] ${fail} 件失敗" >&2; exit 1; }
echo '[publish-crates-test] すべて OK'

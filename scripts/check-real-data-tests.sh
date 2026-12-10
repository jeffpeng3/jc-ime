#!/usr/bin/env bash
# 確認「真實資料測試」真的執行，而不是全部被過濾或跳過。
#
# 用法：
#   scripts/check-real-data-tests.sh [nextest 參數…]
#
# 只跑檔名含 `_data`／`real_` 的測試 binary（nextest 的 binary id），要求
# 清單與執行數都大於 0；測試失敗同樣讓腳本失敗。CI 的 linux job 會在
# `HT_REQUIRE_DATA=1` 與解開後的 `HT_TESTDATA` 下呼叫這支腳本，缺資料時
# 測試自己 panic，這裡再補上「0 條執行也算失敗」的檢查。
#
# 需要的工具：cargo、cargo-nextest、python3。
set -euo pipefail

usage() {
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
    usage
    exit 0
fi

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
filter='binary(/_data/) + binary(/real_/)'

list_json=$(mktemp)
run_log=$(mktemp)
cleanup() {
    rm -f "${list_json}" "${run_log}"
}
trap cleanup EXIT

cd "${repo_root}"

echo "列出真實資料測試：-E ${filter}"
if ! cargo nextest list --workspace --message-format json -E "${filter}" >"${list_json}"; then
    echo "::error::列出真實資料測試失敗" >&2
    exit 1
fi
listed=$(python3 - "${list_json}" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    data = json.load(handle)
print(data.get("test-count", 0))
PY
)
if [[ -z ${listed} || ${listed} -eq 0 ]]; then
    echo "::error::找不到任何真實資料測試（檔名含 _data／real_）" >&2
    exit 1
fi
echo "真實資料測試清單：${listed} 條"

# nextest 的 human 輸出留給 CI log；同時保存一份用來讀 Summary。
set +e
cargo nextest run --workspace --no-fail-fast --color never -E "${filter}" "$@" 2>&1 | tee "${run_log}"
status=${PIPESTATUS[0]}
set -e

if [[ ${status} -ne 0 ]]; then
    echo "::error::真實資料測試失敗（nextest 結束碼 ${status}）" >&2
    exit "${status}"
fi

run=$(grep -oE '[0-9]+ tests? run' "${run_log}" | tail -n 1 | grep -oE '^[0-9]+' || true)
if [[ -z ${run} ]]; then
    echo "::error::nextest 輸出找不到 Summary「N tests run」，無法確認執行數" >&2
    exit 1
fi
if [[ ${run} -eq 0 ]]; then
    echo "::error::真實資料測試執行數是 0；缺資料或過濾條件把測試全部跳過" >&2
    exit 1
fi

echo "真實資料測試執行數：${run}（清單 ${listed} 條）"

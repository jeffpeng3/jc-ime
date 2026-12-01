#!/usr/bin/env bash
# 用同一份 compose 語料跑兩顆引擎，逐鍵比對 replay 的五個欄位。
#
#   scripts/behavior-diff.sh [選項] <base-engine-bin> <head-engine-bin>
#
# 選項：
#   --data <dir>       引擎資料目錄；預設 JC_TESTDATA，其次 JC_DATA。
#   --corpus <file>    語料；預設 crates/jc-engine/tests/corpus/compose.txt。
#   --expect <file>    「預期修正」白名單，一行一項：name || key-index。
#                      key-index 是該案例的第幾個事件（0 起算）；`*` 表示全部。
#   --mode <mode>      mixed、zh 或 ja；預設 mixed。
#
# 環境變數：
#   JC_REPLAY_BIN      已建好的 replay 執行檔；沒給時用 cargo run 建置並執行。
#   CARGO              cargo 執行檔；預設 cargo。
#   JC_DIFF_TIMEOUT    單次 replay 的秒數上限；預設 1800，0 表示不限。
#
# 輸出：
#   SAME       五個欄位完全一致（只計數）
#   FIXED      有差異，且在 --expect 白名單內（印舊值、新值）
#   REGRESSED  有差異且不在白名單（印舊值、新值），腳本以 1 結束
#
# replay 的每一行只含 key、preedit、cursor、segments、committed，因此逐行
# 字串相等就等於五個欄位相等；`{"case":"..."}` 只是分段標記，不列入統計。
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CORPUS="$ROOT/crates/jc-engine/tests/corpus/compose.txt"
DATA=${JC_TESTDATA:-${JC_DATA:-}}
MODE=mixed
EXPECT=
BASE=
HEAD=

usage() {
  sed -n '2,30p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

fail() {
  printf 'behavior-diff: %s\n' "$*" >&2
  exit 2
}

trim() {
  local value=$1
  value=${value#"${value%%[![:space:]]*}"}
  value=${value%"${value##*[![:space:]]}"}
  printf '%s' "$value"
}

resolve_file() {
  local value=$1
  local dir
  dir=$(dirname -- "$value")
  local base
  base=$(basename -- "$value")
  (cd "$dir" && printf '%s/%s\n' "$PWD" "$base")
}

resolve_engine() {
  local value=$1
  if [[ $value != */* ]]; then
    local found
    found=$(command -v -- "$value" || true)
    [[ -n $found ]] || fail "找不到引擎執行檔：$value"
    value=$found
  fi
  resolve_file "$value"
}

while (($#)); do
  case $1 in
    --data)
      [[ $# -ge 2 ]] || fail "--data 需要目錄"
      DATA=$2
      shift 2
      ;;
    --corpus)
      [[ $# -ge 2 ]] || fail "--corpus 需要檔案"
      CORPUS=$2
      shift 2
      ;;
    --expect)
      [[ $# -ge 2 ]] || fail "--expect 需要檔案"
      EXPECT=$2
      shift 2
      ;;
    --mode)
      [[ $# -ge 2 ]] || fail "--mode 需要 mixed、zh 或 ja"
      MODE=$2
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      while (($#)); do
        if [[ -z $BASE ]]; then BASE=$1; elif [[ -z $HEAD ]]; then HEAD=$1; else fail "多餘的參數：$1"; fi
        shift
      done
      ;;
    -*)
      fail "未知選項：$1"
      ;;
    *)
      if [[ -z $BASE ]]; then
        BASE=$1
      elif [[ -z $HEAD ]]; then
        HEAD=$1
      else
        fail "多餘的參數：$1"
      fi
      shift
      ;;
  esac
done

[[ -n $BASE && -n $HEAD ]] || { usage >&2; exit 2; }
[[ $MODE == mixed || $MODE == zh || $MODE == ja ]] || fail "--mode 只接受 mixed、zh、ja"
[[ -n $DATA ]] || fail "缺少資料目錄：設 JC_TESTDATA／JC_DATA 或給 --data"
[[ -d $DATA ]] || fail "資料目錄不存在：$DATA"
[[ -f $CORPUS ]] || fail "語料不存在：$CORPUS"

BASE=$(resolve_engine "$BASE")
HEAD=$(resolve_engine "$HEAD")
[[ -x $BASE ]] || fail "base 引擎不可執行：$BASE"
[[ -x $HEAD ]] || fail "head 引擎不可執行：$HEAD"
DATA=$(resolve_file "$DATA")
CORPUS=$(resolve_file "$CORPUS")

if [[ -n $EXPECT ]]; then
  [[ -f $EXPECT ]] || fail "expect 檔不存在：$EXPECT"
  EXPECT=$(resolve_file "$EXPECT")
  line_no=0
  while IFS= read -r line || [[ -n $line ]]; do
    line_no=$((line_no + 1))
    line=$(trim "$line")
    [[ -z $line || $line == \#* ]] && continue
    [[ $line == *'||'* ]] || fail "expect 第 $line_no 行缺少 '||'：$line"
    name=$(trim "${line%%||*}")
    [[ -n $name ]] || fail "expect 第 $line_no 行缺少案例名稱"
    index=$(trim "${line#*||}")
    case $index in
      '*' ) ;;
      '' ) fail "expect 第 $line_no 行缺少 key-index" ;;
      *[!0-9]* ) fail "expect 第 $line_no 行的 key-index 不是整數或 '*'：$index" ;;
    esac
  done < "$EXPECT"
fi

CARGO_BIN=${CARGO:-cargo}
REPLAY=${JC_REPLAY_BIN:-}
if [[ -n $REPLAY ]]; then
  REPLAY=$(resolve_engine "$REPLAY")
  [[ -x $REPLAY ]] || fail "JC_REPLAY_BIN 不可執行：$REPLAY"
else
  command -v "$CARGO_BIN" >/dev/null 2>&1 || fail "找不到 cargo：$CARGO_BIN"
fi

TMP=$(mktemp -d "${TMPDIR:-/tmp}/jc-behavior-diff.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

run_side() {
  local engine=$1
  local output=$2
  local seconds=${JC_DIFF_TIMEOUT:-1800}
  local -a command
  if [[ -n $REPLAY ]]; then
    command=("$REPLAY" --data "$DATA" --mode "$MODE" --script "$CORPUS")
  else
    command=("$CARGO_BIN" run --quiet -p jc-engine --example replay -- \
      --data "$DATA" --mode "$MODE" --script "$CORPUS")
  fi
  if [[ $seconds != 0 ]] && command -v timeout >/dev/null 2>&1; then
    # timeout 放在 cargo 前面：它會對整個 process group 送訊號，子引擎不會留著。
    if ! (cd "$ROOT" && JC_ENGINE_BIN="$engine" timeout "$seconds" "${command[@]}" > "$output"); then
      fail "replay 失敗（引擎 $engine）；見上方 replay／引擎錯誤"
    fi
  else
    if ! (cd "$ROOT" && JC_ENGINE_BIN="$engine" "${command[@]}" > "$output"); then
      fail "replay 失敗（引擎 $engine）；見上方 replay／引擎錯誤"
    fi
  fi
}

run_side "$BASE" "$TMP/base.jsonl"
run_side "$HEAD" "$TMP/head.jsonl"

# 白名單查詢：檔案不大，逐行掃描即可，避免依賴 Bash 4 的關聯陣列。
is_expected() {
  local want_name=$1
  local want_index=$2
  [[ -n $EXPECT ]] || return 1
  local line name index
  while IFS= read -r line || [[ -n $line ]]; do
    line=$(trim "$line")
    [[ -z $line || $line == \#* ]] && continue
    name=$(trim "${line%%||*}")
    index=$(trim "${line#*||}")
    if [[ $name == "$want_name" && ($index == "$want_index" || $index == '*') ]]; then
      return 0
    fi
  done < "$EXPECT"
  return 1
}

case_of_line() {
  local line=$1
  if [[ $line =~ ^\{\"case\":\"(.*)\"\}$ ]]; then
    printf '%s' "${BASH_REMATCH[1]}"
    return 0
  fi
  return 1
}

exec 3< "$TMP/base.jsonl"
exec 4< "$TMP/head.jsonl"

same=0
fixed=0
regressed=0
cases=0
done_seen=0
case_name=''
key_index=0

while true; do
  base_line=
  head_line=
  base_ok=1
  head_ok=1
  IFS= read -r base_line <&3 || base_ok=0
  IFS= read -r head_line <&4 || head_ok=0

  if [[ $base_ok == 0 && $head_ok == 0 ]]; then
    break
  fi
  if [[ $base_ok == 0 || $head_ok == 0 ]]; then
    fail "兩邊輸出行數不同（base=$base_ok head=$head_ok，案例 ${case_name:-<未開始>} 第 $key_index 個事件）"
  fi

  base_case=$(case_of_line "$base_line" || true)
  head_case=$(case_of_line "$head_line" || true)
  if [[ -n $base_case || -n $head_case ]]; then
    if [[ -z $base_case || -z $head_case || $base_case != "$head_case" ]]; then
      fail "案例標記不同：base=${base_case:-<無>} head=${head_case:-<無>}"
    fi
    case_name=$base_case
    key_index=0
    cases=$((cases + 1))
    continue
  fi

  if [[ $base_line == '{"done":true}' || $head_line == '{"done":true}' ]]; then
    [[ $base_line == '{"done":true}' && $head_line == '{"done":true}' ]] \
      || fail "done 標記不同：base=$base_line head=$head_line"
    done_seen=1
    continue
  fi

  if [[ -z $case_name ]]; then
    fail "key 行出現在任何案例標記之前：$base_line"
  fi

  if [[ $base_line == "$head_line" ]]; then
    same=$((same + 1))
  elif is_expected "$case_name" "$key_index"; then
    fixed=$((fixed + 1))
    printf 'FIXED %s || %s\n' "$case_name" "$key_index"
    printf '  base: %s\n' "$base_line"
    printf '  head: %s\n' "$head_line"
  else
    regressed=$((regressed + 1))
    printf 'REGRESSED %s || %s\n' "$case_name" "$key_index"
    printf '  base: %s\n' "$base_line"
    printf '  head: %s\n' "$head_line"
  fi
  key_index=$((key_index + 1))
done

[[ $done_seen == 1 ]] || fail "replay 輸出沒有 {\"done\":true}"
[[ $cases -gt 0 ]] || fail "語料沒有任何案例"

printf 'cases: %d\n' "$cases"
printf 'keys: %d\n' "$((same + fixed + regressed))"
printf 'SAME: %d\n' "$same"
printf 'FIXED: %d\n' "$fixed"
printf 'REGRESSED: %d\n' "$regressed"

if [[ $regressed -gt 0 ]]; then
  exit 1
fi
exit 0

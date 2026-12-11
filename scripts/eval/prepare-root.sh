#!/bin/sh
# 建立 worktree 外的 BopoMola 評測資料根（可重複跑、冪等）。
#
# 為什麼要共用根：baseline 的 1151 題需要 `generated/*.readings`、
# `sw/sensitive-reading.txt`、`probe/colloq-probe-words.tsv` 三份本機快取。它們
# 不進版控（授權見 scripts/eval/README.md），只存在於當初那個 worktree；換一個
# worktree 跑就會掉集（n=731），分母漂移讓「有沒有退步」不可比。共用根讓所有
# worktree 都能用同一份資料跑 `ht-cli bopomola --root <root>`。
#
# 用法：
#   scripts/eval/prepare-root.sh [--out <repo 上一層>/eval/bopomola]
#
# 行為（重跑會覆寫成同樣內容）：
#   1 把 repo 內 tracked 的 testdata/eval/bopomola/ 複製到 out（rsync）
#   2 複製版控內的切分清單 split/holdout.txt 到 out；out 若已有本機的
#     split/holdout-nd.txt 就保留、不覆寫（BY-ND 只在本機）
#   3 用 scripts/eval/bopomola-readings.py 產生 generated/*.readings 到 out
#   4 從 BopoMola 參考 repo 複製 sw/sensitive-reading.txt 與
#     probe/colloq-probe-words.tsv（已 gitignore 的上游檔）
#   5 印出每個集合的題數與總計；總計必須等於 1151，否則以非 0 結束
#   6 寫 MANIFEST（題數、產生時間、來源 commit）
#
# 參考 repo／小麥詞庫不存在時直接報錯，不靜默跳過（跳過正是分母漂移的來源）。
# 路徑可用 HT_BOPOMOLA_REF 覆寫參考 repo（預設是 repo 上一層的 ref/bopomola，
# 由 git 共同目錄推出）。
set -eu

REPO=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
GIT_DIR=$(git -C "$REPO" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
SHARED=
if [ -n "$GIT_DIR" ]; then
    SHARED=$(dirname "$(dirname "$GIT_DIR")")
fi
DEFAULT_OUT=$SHARED/eval/bopomola
REF=${HT_BOPOMOLA_REF:-$SHARED/ref/bopomola}
EXPECTED_TOTAL=1151

usage() {
	sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^用法：/,/^行為/p'
}

OUT=$DEFAULT_OUT
while [ $# -gt 0 ]; do
	case $1 in
	--out)
		[ $# -ge 2 ] || {
			echo "prepare-root: --out 需要一個目錄參數" >&2
			exit 2
		}
		OUT=$2
		shift 2
		;;
	--out=*)
		OUT=${1#--out=}
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		echo "prepare-root: 不認得的參數：$1" >&2
		echo "用法：scripts/eval/prepare-root.sh [--out DIR]" >&2
		exit 2
		;;
	esac
done

fail() {
	echo "prepare-root: $*" >&2
	exit 1
}

# 參考 repo 的必要檔案；缺哪個就講清楚怎麼取得。
need_ref_file() {
	[ -f "$1" ] || fail "缺少 $1
  参考 repo／本機資料不完整，請先準備：
    git clone <bopomola> $REF
    git -C $REF checkout b310201
    # 需要 reference/proto/ime.py、data/lexicon/mcbpmf-data.txt（產生讀音）
    # 以及 eval/sets/moedict.txt、eval/sw/sensitive-reading.txt、
    # eval/probe/colloq-probe-words.tsv（上游檔，不進 ht 版控）
  取得方式見 scripts/eval/README.md；路徑可用 HT_BOPOMOLA_REF 覆寫。"
}

[ -d "$REF" ] || fail "找不到 BopoMola 参考 repo：$REF
  請先取得（本機參考，不進 ht 版控）：
    git clone <bopomola> $REF
    git -C $REF checkout b310201
  或設 HT_BOPOMOLA_REF 指到既有 checkout；取得方式見 scripts/eval/README.md。"

need_ref_file "$REF/reference/proto/ime.py"
need_ref_file "$REF/data/lexicon/mcbpmf-data.txt"
need_ref_file "$REF/eval/sets/moedict.txt"
need_ref_file "$REF/eval/sw/sensitive-reading.txt"
need_ref_file "$REF/eval/probe/colloq-probe-words.tsv"

if [ -d "$REF/.git" ]; then
	REF_COMMIT=$(git -C "$REF" rev-parse --short HEAD 2>/dev/null || echo unknown)
	if [ "$REF_COMMIT" != b310201 ]; then
		echo "警告：参考 repo HEAD 是 $REF_COMMIT（README 固定 b310201）；讀音可能不同。" >&2
	fi
else
	REF_COMMIT=unknown
fi
HT_COMMIT=$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)

echo "prepare-root: repo=$REPO"
echo "prepare-root: ref=$REF（$REF_COMMIT）"
echo "prepare-root: out=$OUT"

# 1 tracked 部分：列出此 repo 的 tracked 檔（路徑相對於 testdata/eval/bopomola）。
mkdir -p "$OUT"
(
	cd "$REPO/testdata/eval/bopomola"
	git ls-files -z -- . | rsync -a --from0 --files-from=- . "$OUT/"
) || fail "複製 tracked 評測檔到 $OUT 失敗"

# 2 切分清單：CC0 清單（tracked）明示複製；BY-ND 清單只在本機，存在就保留。
SPLIT_PUBLIC=$REPO/testdata/eval/bopomola/split/holdout.txt
[ -f "$SPLIT_PUBLIC" ] || fail "缺少版控內的切分清單 $SPLIT_PUBLIC"
mkdir -p "$OUT/split"
cp "$SPLIT_PUBLIC" "$OUT/split/holdout.txt" ||
	fail "複製 $SPLIT_PUBLIC 到 $OUT/split/holdout.txt 失敗"
echo "prepare-root: split/holdout.txt：已複製（CC0，進版控）"
if [ -f "$OUT/split/holdout-nd.txt" ]; then
	echo "prepare-root: split/holdout-nd.txt：已存在，保留（本機 BY-ND，不覆寫）"
else
	echo "prepare-root: split/holdout-nd.txt：不存在（本機 BY-ND 清單，未建立；需要時跑 scripts/eval/split.sh）"
fi

# 2 產生 generated/*.readings（trap／daily 讀 repo 的 sets，moedict 讀 ref）。
python3 "$REPO/scripts/eval/bopomola-readings.py" \
	--ref "$REF" --out "$OUT/generated" ||
	fail "產生讀音到 $OUT/generated 失敗（見上方訊息）"

# 3 上游檔（gitignore，本機取得）。
mkdir -p "$OUT/sw" "$OUT/probe"
cp "$REF/eval/sw/sensitive-reading.txt" "$OUT/sw/sensitive-reading.txt" ||
	fail "複製 sw/sensitive-reading.txt 失敗"
cp "$REF/eval/probe/colloq-probe-words.tsv" "$OUT/probe/colloq-probe-words.tsv" ||
	fail "複製 probe/colloq-probe-words.tsv 失敗"

# 4 數題：規則與 ht-eval 的 load_pipe／load_learn 一致（略過空行、`#` 註解、
#   壞列；只算有讀音、可評分的列）。輸出每集表、驗證總計，並寫 MANIFEST（5）。
if ! python3 - "$OUT" "$EXPECTED_TOTAL" "$REPO" "$HT_COMMIT" "$REF" "$REF_COMMIT" <<'PY'
import sys
from datetime import datetime, timezone
from pathlib import Path

root = Path(sys.argv[1])
expected = int(sys.argv[2])
repo, ht_commit, ref, ref_commit = sys.argv[3:7]

# (顯示名稱, 相對路徑, 載入方式)。順序與 ht-cli 的 SETS 一致。
SETS = [
    ("dev/user-typing", "dev/user-typing.txt", "pipe"),
    ("dev/user-reported", "dev/user-reported.txt", "pipe"),
    ("dev/existing", "dev/existing.txt", "pipe"),
    ("dev/homophones", "dev/homophones.txt", "pipe"),
    ("dev/oov", "dev/oov.txt", "pipe"),
    ("sw/sensitive-reading", "sw/sensitive-reading.txt", "pipe"),
    ("probe/s2r-probe", "probe/s2r-probe.txt", "pipe"),
    ("learn/cases", "learn/cases.tsv", "learn"),
    ("trap", "generated/trap.readings", "pipe"),
    ("daily", "generated/daily.readings", "pipe"),
    ("moedict", "generated/moedict.readings", "plain"),
]


def pipe_rows(path):
    """鏡射 BopomolaRow::parse_pipe：1~3 欄、非空、非 #；回傳可評分列數。"""
    rows = evaluable = 0
    for raw in open(path, encoding="utf-8"):
        line = raw.rstrip("\n").rstrip()
        if not line or line.startswith("#"):
            continue
        parts = line.split("|")
        if len(parts) < 2 or len(parts) > 3:
            continue
        rows += 1
        if len(parts) == 3 and parts[2].strip():
            evaluable += 1
    return rows, evaluable


def plain_rows(path):
    """鏡射 BopomolaRow::parse_plain：一行一句；本腳本產生的讀音都在第三欄前補齊。"""
    return pipe_rows(path)


def learn_rows(path):
    """鏡射 BopomolaRow::parse_learn：Tab 5 欄、略過 `group` 檔頭與 #。"""
    rows = evaluable = 0
    for raw in open(path, encoding="utf-8"):
        line = raw.rstrip("\n").rstrip()
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if parts[0] == "group" or len(parts) < 5:
            continue
        rows += 1
        if parts[2].strip() and parts[4].strip():
            evaluable += 1
    return rows, evaluable


missing = []
counts = []
total = 0
for name, rel, kind in SETS:
    path = root / rel
    if not path.is_file():
        missing.append(f"{name}（{path}）")
        continue
    reader = {"pipe": pipe_rows, "plain": plain_rows, "learn": learn_rows}[kind]
    rows, evaluable = reader(path)
    total += evaluable
    counts.append((name, rel, rows, evaluable))
    suffix = "" if rows == evaluable else f"（{rows} 列，{rows - evaluable} 列無讀音）"
    print(f"  {name:<22} {evaluable:>4}{suffix}")

if missing:
    print("prepare-root: 缺少集合檔：" + "、".join(missing), file=sys.stderr)
    sys.exit(1)

print(f"  {'total':<22} {total:>4}")
if total != expected:
    print(
        f"prepare-root: 總題數 {total} 與預期 {expected} 不符；共用根不完整，"
        f"請檢查 参考 repo 與 generated/。",
        file=sys.stderr,
    )
    sys.exit(1)
print(f"prepare-root: 總題數 {total}（預期 {expected}）符合")

manifest = root / "MANIFEST"
with open(manifest, "w", encoding="utf-8", newline="\n") as out:
    out.write("# BopoMola 評測資料根 manifest（scripts/eval/prepare-root.sh 產生）\n")
    out.write(f"generated_at: {datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}\n")
    out.write(f"root: {root}\n")
    out.write(f"ht_repo: {repo}\n")
    out.write(f"ht_commit: {ht_commit}\n")
    out.write(f"ref_repo: {ref}\n")
    out.write(f"ref_commit: {ref_commit}\n")
    out.write(f"total: {total}\n")
    out.write("sets:\n")
    for name, rel, _rows, evaluable in counts:
        out.write(f"  {name}: {evaluable}\n")
print(f"prepare-root: 已寫入 MANIFEST：{manifest}")
PY
then
	fail "題數不符或寫 MANIFEST 失敗（見上方）"
fi

echo "prepare-root: 跑 baseline："
echo "  cargo run --release -p ht-cli -- bopomola --root $OUT --data <build-zh-merged-b> --top 32"
echo "prepare-root: 產生／核對 tune／holdout 切分："
echo "  scripts/eval/split.sh --root $OUT"

#!/bin/sh
# 一次跑完 tune 與 holdout，輸出 rowstats，並（有基準時）呼叫 stats.py compare。
#
# 流程（見 scripts/eval/README.md）：
#   * 調參時只看 --split tune；holdout 不看、不挑參數。
#   * 要宣稱改善時，用同一份程式與資料跑 --split holdout，附 McNemar p 值與
#     Δtop1／ΔCER 區間；區間用 scripts/eval/stats.py compare 算。
#
# 用法：
#   scripts/eval/holdout.sh --root <評測根> [--data <資料包>] [--top 32]
#       [--out <輸出目錄>] [--before <上次輸出的目錄>] [--label <標籤>]
#       [--cli <ht-cli 路徑>] [--exact]
#
# 預設輸出到 ${TMPDIR:-/tmp}/ht-holdout。--before 指到「同一 root、同一 split」
# 上一次（改動前）的輸出目錄；裡面要有 tune.rowstats 與 holdout.rowstats，
# 這樣兩邊列數一致，stats.py compare 才是配對比較。沒有 --before 時只跑
# 兩邊並印表格，不假造比較。
#
# CI 不跑這支腳本，也不跑 holdout：CI 沒有 CC BY-ND 題庫，也沒有必要。
set -eu

REPO=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
GIT_DIR=$(git -C "$REPO" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
SHARED=
if [ -n "$GIT_DIR" ]; then
	SHARED=$(dirname "$(dirname "$GIT_DIR")")
fi

ROOT=$SHARED/eval/bopomola
DATA=
TOP=32
OUT=${TMPDIR:-/tmp}/ht-holdout
BEFORE=
LABEL=
CLI=
EXACT=0

usage() {
	sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^用法：/,/^CI 不跑/p'
}

need_value() {
	[ $# -ge 2 ] || {
		echo "holdout: $1 需要一個值" >&2
		exit 2
	}
}

while [ $# -gt 0 ]; do
	case $1 in
	--root)
		need_value "$@"
		ROOT=$2
		shift 2
		;;
	--root=*)
		ROOT=${1#--root=}
		shift
		;;
	--data)
		need_value "$@"
		DATA=$2
		shift 2
		;;
	--data=*)
		DATA=${1#--data=}
		shift
		;;
	--top)
		need_value "$@"
		TOP=$2
		shift 2
		;;
	--top=*)
		TOP=${1#--top=}
		shift
		;;
	--out)
		need_value "$@"
		OUT=$2
		shift 2
		;;
	--out=*)
		OUT=${1#--out=}
		shift
		;;
	--before)
		need_value "$@"
		BEFORE=$2
		shift 2
		;;
	--before=*)
		BEFORE=${1#--before=}
		shift
		;;
	--label)
		need_value "$@"
		LABEL=$2
		shift 2
		;;
	--label=*)
		LABEL=${1#--label=}
		shift
		;;
	--cli)
		need_value "$@"
		CLI=$2
		shift 2
		;;
	--cli=*)
		CLI=${1#--cli=}
		shift
		;;
	--exact)
		EXACT=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		echo "holdout: 不認得的參數：$1" >&2
		echo "用法：scripts/eval/holdout.sh --root DIR [--data DIR] [--top N] [--out DIR] [--before DIR]" >&2
		exit 2
		;;
	esac
done

fail() {
	echo "holdout: $*" >&2
	exit 1
}

[ -d "$ROOT" ] || fail "找不到評測根：$ROOT"
[ -f "$ROOT/split/holdout.txt" ] ||
	fail "缺少 $ROOT/split/holdout.txt；先跑 scripts/eval/split.sh --root $ROOT"

mkdir -p "$OUT"

run_cli() {
	if [ -n "$CLI" ]; then
		"$CLI" bopomola "$@"
	else
		cargo run --quiet --manifest-path "$REPO/Cargo.toml" -p ht-cli -- bopomola "$@"
	fi
}

run_split() {
	split=$1
	echo "holdout: 跑 --split $split（rowstats -> $OUT/$split.rowstats）"
	if [ -n "$DATA" ]; then
		if [ "$EXACT" = 1 ]; then
			run_cli --root "$ROOT" --data "$DATA" --split "$split" --top "$TOP" \
				--json --cases "$OUT/$split.cases.json" \
				--rowstats "$OUT/$split.rowstats" --exact >"$OUT/$split.json"
		else
			run_cli --root "$ROOT" --data "$DATA" --split "$split" --top "$TOP" \
				--json --cases "$OUT/$split.cases.json" \
				--rowstats "$OUT/$split.rowstats" >"$OUT/$split.json"
		fi
	elif [ "$EXACT" = 1 ]; then
		run_cli --root "$ROOT" --split "$split" --top "$TOP" \
			--json --cases "$OUT/$split.cases.json" \
			--rowstats "$OUT/$split.rowstats" --exact >"$OUT/$split.json"
	else
		run_cli --root "$ROOT" --split "$split" --top "$TOP" \
			--json --cases "$OUT/$split.cases.json" \
			--rowstats "$OUT/$split.rowstats" >"$OUT/$split.json"
	fi
}

run_split tune
run_split holdout

echo
echo "holdout: 輸出在 $OUT"
echo "  tune.json / holdout.json       完整的每集指標（含 split 欄位）"
echo "  tune.rowstats / holdout.rowstats  逐列統計（stats.py compare 的輸入）"
echo "  tune.cases.json / holdout.cases.json  逐題 id 與候選（核對切分用）"

if [ -n "$BEFORE" ]; then
	[ -d "$BEFORE" ] || fail "--before 不是目錄：$BEFORE"
	for split in tune holdout; do
		[ -f "$BEFORE/$split.rowstats" ] ||
			fail "--before 缺少 $BEFORE/$split.rowstats（兩邊必須同一 root、同一 split）"
	done
	echo
	echo "holdout: stats.py compare（新 − 基準；p 值與區間）"
	for split in tune holdout; do
		python3 "$REPO/scripts/eval/stats.py" compare \
			"$BEFORE/$split.rowstats" "$OUT/$split.rowstats" \
			--label "${LABEL:-eval}-$split" --net
	done
else
	echo
	echo "holdout: 沒有 --before，只輸出本次數字；要宣稱改善請用改動前同一 split"
	echo "holdout: 的 rowstats 目錄加 --before，取得 McNemar p 值與 Δ 區間。"
fi

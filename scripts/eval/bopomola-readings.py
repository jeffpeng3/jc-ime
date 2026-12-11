#!/usr/bin/env python3
"""替 ht-eval 產生 BopoMola 評測集的注音讀音。

BopoMola 的 `eval/sets/trap.txt`、`eval/sets/daily.txt`、`eval/sets/moedict.txt`
沒有讀音欄；他們用 `to_syllables`（S0 詞庫最佳讀音）產生。本腳本用同一個方法，
把這三集的讀音產生到 ht repo 的本機快取，供 `ht-cli eval bopomola` 使用。

為什麼讀音不進版控：
- `moedict.txt` 是 CC BY-ND 3.0 TW（教育部例句抽樣），只評測、不進 repo。
- trap／daily 的讀音由小麥注音詞庫（MIT）的 `to_syllables` 產生；產生的讀音檔
  是詞庫的衍生工作，放本機快取，不進版控（與「BY-ND 只留本機」一致）。
- 產生是確定性的：同一份詞庫 + 同一組句子，輸出固定。重現方式見
  `scripts/eval/README.md`。

輸入格式：
- trap／daily：`前文|句子`（兩欄，`#` 與空行略過）。已收進 ht repo。
- moedict：一行一句（無 `|`）。只在 参考 repo，不進 ht repo。

用法：
    python3 scripts/eval/bopomola-readings.py            # 產生到本機快取
    python3 scripts/eval/bopomola-readings.py --check    # 只驗證可讀性，不寫檔

依賴：
- BopoMola 参考 repo（本機參考，不進 ht repo）：
  `git clone <bopomola> <repo 上一層>/ref/bopomola`，Checkout 到 commit b310201。
  需要其中的 `reference/proto/ime.py` 與 `data/lexicon/mcbpmf-data.txt`（MIT）。
- 路徑可用環境變數覆寫：`HT_BOPOMOLA_REF`（参考 repo 根目錄）。
"""

import argparse
import os
import subprocess
import sys
from pathlib import Path

# repo 上一層的共用目錄：由 git 共同目錄推出（worktree 也指到主 repo）。
def _shared_root():
    out = subprocess.run(
        ["git", "-C", str(Path(__file__).resolve().parents[2]), "rev-parse",
         "--path-format=absolute", "--git-common-dir"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    return Path(out).parent.parent


# 参考 repo 根目錄（repo 外，不進版控；可用 HT_BOPOMOLA_REF 覆寫）。
DEFAULT_REF = str(_shared_root() / "ref/bopomola")
# ht repo 根目錄（本腳本所在 repo）。
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def fail(message):
    print(f"bopomola-readings: {message}", file=sys.stderr)
    sys.exit(1)


def load_lexicon(ref):
    """載入 参考 repo 的 S0 詞庫，回傳 ime.Lexicon。"""
    proto = os.path.join(ref, "reference", "proto")
    lexicon_path = os.path.join(ref, "data", "lexicon", "mcbpmf-data.txt")
    if not os.path.isdir(proto):
        fail(f"找不到 参考 repo 的 reference/proto：{proto}\n"
             f"  取得方式見 scripts/eval/README.md（HT_BOPOMOLA_REF 可覆寫路徑）")
    if not os.path.isfile(lexicon_path):
        fail(f"找不到 S0 詞庫：{lexicon_path}")
    sys.path.insert(0, proto)
    import ime  # noqa: E402
    return ime.Lexicon(lexicon_path)


def read_pipe_rows(path):
    """讀 `前文|句子[|讀音]`；回傳 (ctx, sent, reading_or_None)。# 與空行略過。"""
    rows = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("|")
            if len(parts) == 3:
                rows.append((parts[0], parts[1], parts[2]))
            elif len(parts) == 2:
                rows.append((parts[0], parts[1], None))
            else:
                fail(f"{path}：無法解析的列：{line!r}")
    return rows


def read_plain_sentences(path):
    """讀一行一句（無 `|`）；回傳 ("", sent, None)，前文固定空。# 與空行略過。"""
    rows = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            rows.append(("", line, None))
    return rows


def generate(rows, lex, source_label):
    """對每列產生讀音；回傳 (輸出列, 讀不出列數)。已有讀音欄的原樣保留。"""
    out_lines = []
    unreadable = 0
    for ctx, sent, reading in rows:
        if reading is not None:
            out_lines.append(f"{ctx}|{sent}|{reading}")
            continue
        syls = lex.to_syllables(sent)
        if syls is None:
            unreadable += 1
            print(f"UNREADABLE\t{source_label}\t{sent}", file=sys.stderr)
            continue
        prefix = f"{ctx}|" if ctx is not None else ""
        out_lines.append(f"{prefix}{sent}|{' '.join(syls)}")
    return out_lines, unreadable


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="只驗證可讀性，不寫檔")
    parser.add_argument("--ref", default=os.environ.get("HT_BOPOMOLA_REF", DEFAULT_REF),
                        help="BopoMola 参考 repo 根目錄（預設 HT_BOPOMOLA_REF 或 %s）" % DEFAULT_REF)
    parser.add_argument("--out", default=os.path.join(REPO, "testdata", "eval", "bopomola", "generated"),
                        help="輸出目錄（預設 testdata/eval/bopomola/generated，已 gitignore）")
    args = parser.parse_args()

    ref = os.path.abspath(args.ref)
    lex = load_lexicon(ref)

    # (來源路徑, 輸出檔名, 格式)。trap／daily 已收進 ht repo（CC0），讀 ht repo 內的檔；
    # moedict（BY-ND）只在 参考 repo，讀 参考 repo 的檔。
    targets = [
        (os.path.join(REPO, "testdata", "eval", "bopomola", "sets", "trap.txt"),
         "trap.readings", "pipe"),
        (os.path.join(REPO, "testdata", "eval", "bopomola", "sets", "daily.txt"),
         "daily.readings", "pipe"),
        (os.path.join(ref, "eval", "sets", "moedict.txt"),
         "moedict.readings", "plain"),
    ]

    os.makedirs(args.out, exist_ok=True)
    total_written = 0
    for src, out_name, fmt in targets:
        if not os.path.isfile(src):
            fail(f"找不到來源檔：{src}")
        rows = read_pipe_rows(src) if fmt == "pipe" else read_plain_sentences(src)
        out_lines, unreadable = generate(rows, lex, os.path.basename(src))
        if not args.check:
            out_path = os.path.join(args.out, out_name)
            with open(out_path, "w", encoding="utf-8", newline="\n") as handle:
                handle.write("\n".join(out_lines) + "\n")
            total_written += len(out_lines)
        print(f"{out_name}: {len(rows)} 列，{len(out_lines)} 列可讀，{unreadable} 列讀不出")

    if args.check:
        print("--check：未寫入檔案")
    else:
        print(f"已寫入 {total_written} 列到 {args.out}")


if __name__ == "__main__":
    main()
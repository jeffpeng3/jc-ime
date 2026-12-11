#!/usr/bin/env python3
"""兩份 rowstats 的配對統計（compare）與最小可偵測淨值（mde）。

rowstats 檔每列一行 `列號\t對錯\t錯字數\t正解字數`：列號從 1 起、對錯是
0 或 1、錯字數是錯列的 Levenshtein 距離（對的列是 0）、正解字數是正解句子的
Unicode 純量值個數。格式由 `eval-lenient` 產生。

    python3 scripts/eval/stats.py compare BASE CAND [--label N] [--seed S]
        [--resamples N] [--net] [--ci L] [--cluster FILE]
    python3 scripts/eval/stats.py mde (--discordant D | --base BASE --cand CAND)
        --alpha A [--power 0.8]

compare 印 Markdown 表頭加一行：n、兩邊 top1、改對／改壞、精確 McNemar p、
兩邊 CER，以及配對 bootstrap 的 Δtop1 與 ΔCER 區間。`--net` 多三欄（淨值、
改壞率、改壞數的 95% 精確 Poisson 單尾上界）；`--ci L` 改區間水準（0.5–0.999）；
`--cluster FILE` 以叢集為單位重抽（每列一個代號，依第一次出現的順序編號），
標籤加 `(clustered, M clusters)`，McNemar 不變。

mde 印不一致 D 列時、雙尾精確 McNemar 在 alpha 下檢定力達到 power 的最小
淨值（與 D 同奇偶）；沒有淨值達得到時印 `no net reaches the power`。

統計定義與程式結構衍生自 BopoMola 的 `tools/evalstats.py`（Apache-2.0，commit
`b310201`，規格 `docs/spec/evaluation.md` §2.3–2.5）。本檔已修改：改名為
`scripts/eval/stats.py`、`mde` 拆成 `mde`／`mde_power`／`_mcnemar_rejects`、
`main` 改成 `stats:` 的 ValueError 錯誤路徑、docstring 與註解改寫成中文。
依 Apache-2.0，散布時保留出處、授權全文與變更說明：見
`legal/THIRD-PARTY-NOTICES.md`（L-35）與 `legal/licenses/Apache-2.0.txt`。

測試時以上游（本檔的衍生來源）的 `evalstats.py` 當對照 oracle（同輸入、同參數的
compare 輸出逐位元組相同），不匯入。

只用 Python 標準函式庫。`mcnemar_exact`、`garwood_upper`、`mde`、
`paired_bootstrap` 可給其他工具 import。
"""

import argparse
import math
import random
import re
import sys

DIGITS = re.compile(r"[0-9]+\Z")  # 只收 ASCII 數字；str.isdigit() 也收全形數字


def mcnemar_exact(b, c):
    """精確 McNemar：只看改對 b 與改壞 c，二項分布 1/2 的雙尾機率。"""
    n = b + c
    if n == 0:
        return 1.0
    tail = sum(math.comb(n, k) for k in range(min(b, c) + 1))
    return min(1.0, 2 * tail / 2 ** n)


def garwood_upper(k):
    """Poisson 均值在觀察到 k 次事件時的單尾 95% 精確上界（Garwood）。

    回傳滿足 P(X <= k | λ) = 0.05 的 λ；k = 0 時是 -ln 0.05 = 2.9957。
    用精確累積分布二分求根，機率在對數空間算，避免大 λ 下溢。
    """
    def cdf(lam):
        log_lam = math.log(lam)
        return sum(
            math.exp(i * log_lam - lam - math.lgamma(i + 1)) for i in range(k + 1)
        )

    lo, hi = 0.0, k + 10 + 10 * math.sqrt(k + 1)
    for _ in range(100):
        mid = (lo + hi) / 2
        if cdf(mid) > 0.05:
            lo = mid
        else:
            hi = mid
    return (lo + hi) / 2


def _mcnemar_rejects(d, alpha):
    """D 列裡改壞 c 列時，精確 McNemar 是否拒絕（p <= alpha）。"""
    return [mcnemar_exact(d - c, c) <= alpha for c in range(d + 1)]


def mde_power(d, net, alpha):
    """淨值 net 時檢定力：D 列按 Binomial(D, (D+net)/(2D)) 分兩邊。"""
    reject = _mcnemar_rejects(d, alpha)
    p = (d + net) / (2 * d)
    if p >= 1:
        return float(reject[d])
    if p <= 0:
        return float(reject[0])
    log_p, log_q = math.log(p), math.log1p(-p)
    return sum(
        math.exp(
            math.lgamma(d + 1) - math.lgamma(c + 1) - math.lgamma(d - c + 1)
            + c * log_p + (d - c) * log_q
        )
        for c in range(d + 1)
        if reject[c]
    )


def mde(d, alpha, power=0.8):
    """最小淨值：雙尾精確 McNemar 在 alpha 下拒絕、且檢定力 >= power。

    淨值與 D 同奇偶（b + c = D）；沒有淨值達得到時回傳 None。
    """
    if d == 0:
        return None
    for net in range(d % 2, d + 1, 2):
        if mde_power(d, net, alpha) >= power - 1e-12:
            return net
    return None


def read_rowstats(path):
    """讀 rowstats，回傳 [(對錯, 錯字數, 正解字數), ...]。"""
    rows = []
    with open(path, encoding="utf-8") as f:
        for i, line in enumerate(f, 1):
            fields = line.rstrip("\n").split("\t")
            if len(fields) != 4 or not all(DIGITS.match(x) for x in fields):
                raise ValueError(
                    f"{path}: line {i} is not a rowstats line aligned to row {i}"
                )
            if int(fields[0]) != i or fields[1] not in ("0", "1"):
                raise ValueError(
                    f"{path}: line {i} is not a rowstats line aligned to row {i}"
                )
            rows.append((int(fields[1]), int(fields[2]), int(fields[3])))
    return rows


def read_clusters(path, n):
    """讀叢集代號檔（每列一個）；數目必須等於列數。"""
    with open(path, encoding="utf-8") as f:
        ids = f.read().split("\n")
    if ids and ids[-1] == "":
        ids.pop()
    if len(ids) != n:
        raise ValueError(f"{path}: {len(ids)} cluster ids for {n} rows")
    return ids


def paired_bootstrap(base, cand, seed=20261008, resamples=10000, clusters=None,
                     level=0.95):
    """Δ(top1 列數)、ΔCER 的配對 bootstrap 區間（新 − 基準）。

    每次有放回抽 n 列；給 clusters（每列一個代號）時以叢集為單位重抽，
    叢集依第一次出現的順序編號。區間取排序後索引 int(q·N) 與
    int((1−q)·N)，q = (1 − level) / 2。
    """
    rng = random.Random(seed)
    d_ok = [c[0] - b[0] for b, c in zip(base, cand)]
    d_err = [c[1] - b[1] for b, c in zip(base, cand)]
    gold = [b[2] for b in base]
    if clusters is not None:
        index = {}
        for cid in clusters:
            index.setdefault(cid, len(index))
        ok_c = [0] * len(index)
        err_c = [0] * len(index)
        gold_c = [0] * len(index)
        for k, cid in enumerate(clusters):
            j = index[cid]
            ok_c[j] += d_ok[k]
            err_c[j] += d_err[k]
            gold_c[j] += gold[k]
        d_ok, d_err, gold = ok_c, err_c, gold_c
    n = len(d_ok)
    ok_draws = []
    err_draws = []
    for _ in range(resamples):
        idx = rng.choices(range(n), k=n)
        ok_draws.append(sum(d_ok[i] for i in idx))
        gold_sum = sum(gold[i] for i in idx)
        err_draws.append((sum(d_err[i] for i in idx) / gold_sum) if gold_sum else 0.0)

    q = round((1 - level) / 2, 10)  # 0.95 給 0.025／0.975（浮點誤差會少一列）

    def interval(values):
        values.sort()
        return values[int(q * resamples)], values[int((1 - q) * resamples)]

    return interval(ok_draws), interval(err_draws)


def compare(base_path, cand_path, label="", seed=20261008, resamples=10000,
            net=False, cluster_path=None, level=0.95):
    """印（回傳）compare 的 Markdown 表頭加一行。"""
    if not 0.5 <= level <= 0.999:
        raise ValueError("--ci must be between 0.5 and 0.999")
    base = read_rowstats(base_path)
    cand = read_rowstats(cand_path)
    if len(base) != len(cand):
        raise ValueError(f"row counts differ ({len(base)} vs {len(cand)})")
    if [r[2] for r in base] != [r[2] for r in cand]:
        raise ValueError("gold lengths differ: the files are not the same evaluation set")
    gold_total = sum(r[2] for r in base)
    if gold_total == 0:
        raise ValueError("no gold characters (empty files?): nothing to compare")

    fixed = sum(1 for b, c in zip(base, cand) if not b[0] and c[0])
    broken = sum(1 for b, c in zip(base, cand) if b[0] and not c[0])
    cer_base = 100 * sum(r[1] for r in base) / gold_total
    cer_cand = 100 * sum(r[1] for r in cand) / gold_total
    clusters = read_clusters(cluster_path, len(base)) if cluster_path else None
    (tlo, thi), (clo, chi) = paired_bootstrap(
        base, cand, seed, resamples, clusters, level
    )
    if clusters is not None:
        label += f" (clustered, {len(set(clusters))} clusters)"

    pct = f"{100 * level:g}"
    head = [
        f"| 集合 | n | top1 基準 | top1 新 | 改對 | 改壞 | p | CER 基準 | CER 新 "
        f"| Δtop1 {pct}%（列） | ΔCER {pct}%（百分點） |",
        "|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    if net:
        head[0] += " 淨值 | 改壞率 | 改壞數 95% 上界 |"
        head[1] += "---|---|---|"
    label = label.replace("|", "\\|")
    row = (
        f"| {label} | {len(base)} | {sum(r[0] for r in base)} "
        f"| {sum(r[0] for r in cand)} | {fixed} | {broken} "
        f"| {mcnemar_exact(fixed, broken):.4f} | {cer_base:.2f}% | {cer_cand:.2f}% "
        f"| [{tlo}, {thi}] | [{100 * clo:.2f}, {100 * chi:.2f}] |"
    )
    if net:
        row += (
            f" {fixed - broken} | {100 * broken / len(base):.2f}% "
            f"| {garwood_upper(broken):.1f} |"
        )
    return "\n".join(head + [row])


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)

    c = sub.add_parser("compare", help="兩份 rowstats 的配對比較（Markdown 一行）")
    c.add_argument("base")
    c.add_argument("cand")
    c.add_argument("--label", default="")
    c.add_argument("--seed", type=int, default=20261008)
    c.add_argument("--resamples", type=int, default=10000)
    c.add_argument("--net", action="store_true",
                   help="多三欄：淨值、改壞率、改壞數的 95%% 精確 Poisson 上界")
    c.add_argument("--ci", type=float, default=0.95,
                   help="bootstrap 區間水準，0.5 到 0.999（預設 0.95）")
    c.add_argument("--cluster", help="每列一個叢集代號的檔；bootstrap 以叢集重抽")

    m = sub.add_parser("mde", help="最小可偵測淨值")
    m.add_argument("--discordant", type=int)
    m.add_argument("--base")
    m.add_argument("--cand")
    m.add_argument("--alpha", type=float, required=True)
    m.add_argument("--power", type=float, default=0.8)

    args = parser.parse_args()
    try:
        if args.cmd == "mde":
            if args.discordant is None:
                if args.base is None or args.cand is None:
                    raise ValueError("give --discordant D, or --base and --cand")
                base = read_rowstats(args.base)
                cand = read_rowstats(args.cand)
                if len(base) != len(cand):
                    raise ValueError(f"row counts differ ({len(base)} vs {len(cand)})")
                args.discordant = sum(
                    1 for b, c in zip(base, cand) if b[0] != c[0]
                )
            elif args.base is not None or args.cand is not None:
                raise ValueError("give --discordant D, or --base and --cand")
            if args.discordant < 0:
                raise ValueError("--discordant must be >= 0")
            if not 0 < args.alpha < 1 or not 0 < args.power < 1:
                raise ValueError("--alpha and --power must be within (0, 1)")
            effect = mde(args.discordant, args.alpha, args.power)
            prefix = (
                f"D {args.discordant}, alpha {args.alpha:g}, power {args.power:g}: "
            )
            if effect is None:
                print(prefix + "no net reaches the power (D too small)")
            else:
                print(prefix + f"MDE net {effect:+d} rows")
            return
        print(compare(
            args.base, args.cand, args.label, args.seed, args.resamples,
            args.net, args.cluster, args.ci,
        ))
    except (ValueError, OSError) as err:
        print(f"stats: {err}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()

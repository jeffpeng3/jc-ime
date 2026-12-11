#!/usr/bin/env python3
"""scripts/eval/stats.py 的單元測試與 BopoMola 對照測試。

跑法：

    python3 -m unittest discover -s scripts/eval -p 'test_*.py'
    python3 scripts/eval/test_stats.py

對照測試需要本機的 BopoMola 參考 repo（預設 repo 上一層的 `ref/bopomola`，
可用 `HT_BOPOMOLA_REF` 覆寫）；找不到就跳過。參考實作只當 oracle 呼叫；
受測的 `stats.py` 是它的衍生作品，授權與變更見 `legal/THIRD-PARTY-NOTICES.md` L-35。
"""

import importlib.util
import math
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "stats.py"


def load_stats():
    spec = importlib.util.spec_from_file_location("ht_eval_stats", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


stats = load_stats()


def write_rowstats(path, rows):
    """rows: [(ok, errors, gold_len), ...]；列號從 1 起。"""
    with open(path, "w", encoding="utf-8", newline="") as f:
        for i, (ok, errors, gold_len) in enumerate(rows, 1):
            f.write(f"{i}\t{ok}\t{errors}\t{gold_len}\n")


def ref_repo():
    env = os.environ.get("HT_BOPOMOLA_REF")
    if env:
        return Path(env)
    root = subprocess.run(
        ["git", "-C", str(HERE), "rev-parse", "--path-format=absolute", "--git-common-dir"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    return Path(root).parent.parent / "ref" / "bopomola"


def run_stats(*args, cwd=None):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *map(str, args)],
        capture_output=True,
        text=True,
        cwd=cwd,
    )


def interval_columns(row):
    """把 compare 的一列取出 Δtop1 與 ΔCER 的兩個區間字串。"""
    cells = [c.strip() for c in row.strip().strip("|").split("|")]
    return cells[-2], cells[-1]


class StatsCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def fixture(self, name, rows):
        path = self.tmp / name
        write_rowstats(path, rows)
        return path


def sample_pair():
    """20 列：涵蓋改對（4）、改壞（1）、都對、都錯（5），正解字數兩邊相同。"""
    base = [
        (1, 0, 6), (1, 0, 7), (1, 0, 8), (1, 0, 9), (1, 0, 10), (1, 0, 11),
        (0, 2, 12), (0, 3, 13), (0, 4, 14), (0, 2, 15),
        (1, 0, 16),
        (0, 2, 17), (0, 3, 18), (0, 4, 19), (0, 5, 20), (0, 2, 21),
        (1, 0, 22), (1, 0, 23), (1, 0, 24), (1, 0, 25),
    ]
    cand = [
        (1, 0, 6), (1, 0, 7), (1, 0, 8), (1, 0, 9), (1, 0, 10), (1, 0, 11),
        (1, 0, 12), (1, 0, 13), (1, 0, 14), (1, 0, 15),
        (0, 5, 16),
        (0, 3, 17), (0, 4, 18), (0, 5, 19), (0, 6, 20), (0, 2, 21),
        (1, 0, 22), (1, 0, 23), (1, 0, 24), (1, 0, 25),
    ]
    return base, cand


class TestMcNemar(unittest.TestCase):
    def test_known_values(self):
        for (b, c), expected in {
            (10, 0): 0.001953125,
            (6, 0): 0.03125,
            (9, 1): 0.021484375,
            (0, 0): 1.0,
            (3, 3): 1.0,
        }.items():
            self.assertAlmostEqual(stats.mcnemar_exact(b, c), expected, places=12)

    def test_symmetric(self):
        for b, c in ((7, 2), (11, 4), (0, 5)):
            self.assertEqual(stats.mcnemar_exact(b, c), stats.mcnemar_exact(c, b))


class TestGarwood(unittest.TestCase):
    def test_known_limits(self):
        self.assertAlmostEqual(stats.garwood_upper(0), 2.9957, delta=1e-4)
        self.assertAlmostEqual(stats.garwood_upper(1), 4.7439, delta=1e-4)

    def test_is_cdf_root(self):
        def cdf(lam, k):
            return sum(
                math.exp(-lam) * lam ** i / math.factorial(i) for i in range(k + 1)
            )

        for k in (0, 1, 2, 5, 12):
            lam = stats.garwood_upper(k)
            self.assertAlmostEqual(cdf(lam, k), 0.05, delta=1e-6)


class TestMde(unittest.TestCase):
    @staticmethod
    def brute_mde(d, alpha, power):
        for net in range(d % 2, d + 1, 2):
            p = (d + net) / (2 * d)
            total = 0.0
            for c in range(d + 1):
                if stats.mcnemar_exact(d - c, c) <= alpha:
                    total += math.comb(d, c) * p ** c * (1 - p) ** (d - c)
            if total >= power - 1e-12:
                return net
        return None

    def test_matches_brute_force(self):
        for d in range(1, 41):
            for alpha in (0.05, 0.01):
                self.assertEqual(
                    stats.mde(d, alpha, 0.8),
                    self.brute_mde(d, alpha, 0.8),
                    msg=f"D={d} alpha={alpha}",
                )

    def test_power_parity(self):
        d = 38
        net = stats.mde(d, 0.05, 0.8)
        self.assertIsNotNone(net)
        self.assertEqual(net % 2, d % 2)
        self.assertGreaterEqual(stats.mde_power(d, net, 0.05), 0.8)
        self.assertLess(stats.mde_power(d, net - 2, 0.05), 0.8)

    def test_unreachable(self):
        self.assertIsNone(stats.mde(4, 0.001, 0.8))
        self.assertIsNone(stats.mde(0, 0.05, 0.8))

    def test_cli_unreachable_message(self):
        done = run_stats("mde", "--discordant", 4, "--alpha", 0.001)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("no net reaches the power", done.stdout)


class TestCli(StatsCase):
    def test_reproducible_bootstrap(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        first = run_stats("compare", b, c, "--label", "demo")
        second = run_stats("compare", b, c, "--label", "demo")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(first.stdout, second.stdout)

    def test_table_columns(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        done = run_stats("compare", b, c, "--label", "demo")
        self.assertEqual(done.returncode, 0, done.stderr)
        header, sep, row = done.stdout.splitlines()
        self.assertIn("| n | top1 基準 | top1 新 | 改對 | 改壞 | p |", header)
        self.assertIn("Δtop1 95%（列）", header)
        cells = [x.strip() for x in row.strip("|").split("|")]
        self.assertEqual(cells[0], "demo")
        self.assertEqual(cells[1], "20")
        self.assertEqual(cells[2], "11")
        self.assertEqual(cells[3], "14")
        self.assertEqual(cells[4], "4")
        self.assertEqual(cells[5], "1")
        self.assertEqual(cells[6], "0.3750")
        self.assertNotIn("淨值", done.stdout)

    def test_net_columns(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        done = run_stats("compare", b, c, "--net")
        self.assertEqual(done.returncode, 0, done.stderr)
        header, _sep, row = done.stdout.splitlines()
        self.assertIn("淨值 | 改壞率 | 改壞數 95% 上界", header)
        cells = [x.strip() for x in row.strip("|").split("|")]
        self.assertEqual(cells[-3:], ["3", "5.00%", "4.7"])

    def test_ci_changes_header_and_interval(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        default = run_stats("compare", b, c)
        narrow = run_stats("compare", b, c, "--ci", 0.9)
        self.assertEqual(default.returncode, 0, default.stderr)
        self.assertEqual(narrow.returncode, 0, narrow.stderr)
        self.assertIn("Δtop1 95%", default.stdout)
        self.assertIn("ΔCER 95%", default.stdout)
        self.assertIn("Δtop1 90%", narrow.stdout)
        self.assertIn("ΔCER 90%", narrow.stdout)
        self.assertNotEqual(
            interval_columns(default.stdout.splitlines()[-1]),
            interval_columns(narrow.stdout.splitlines()[-1]),
        )

    def test_cluster_bootstrap(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        clusters = self.fixture("clusters.txt", [])
        clusters.write_text(
            "\n".join(["msg-a", "msg-a", "msg-b", "msg-b", "msg-c", "msg-c", "msg-d"]
                      + [f"row-{i}" for i in range(8, 21)]) + "\n",
            encoding="utf-8",
        )
        row = run_stats("compare", b, c, "--label", "demo")
        clustered = run_stats("compare", b, c, "--label", "demo", "--cluster", clusters)
        self.assertEqual(row.returncode, 0, row.stderr)
        self.assertEqual(clustered.returncode, 0, clustered.stderr)
        self.assertIn("| demo (clustered, 17 clusters) |", clustered.stdout)
        self.assertNotIn("clustered", row.stdout)
        # McNemar 不變，抽樣單位改變。
        self.assertEqual(row.stdout.splitlines()[-1].split("|")[7],
                         clustered.stdout.splitlines()[-1].split("|")[7])
        self.assertNotEqual(
            interval_columns(row.stdout.splitlines()[-1]),
            interval_columns(clustered.stdout.splitlines()[-1]),
        )

    def test_one_cluster_per_row_equals_rows(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        clusters = self.fixture("clusters.txt", [])
        clusters.write_text("".join(f"c{i}\n" for i in range(20)), encoding="utf-8")
        row = run_stats("compare", b, c)
        clustered = run_stats("compare", b, c, "--cluster", clusters)
        self.assertEqual(
            interval_columns(row.stdout.splitlines()[-1]),
            interval_columns(clustered.stdout.splitlines()[-1]),
        )

    def test_label_pipe_escaped(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        done = run_stats("compare", b, c, "--label", "a|b")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("| a\\|b |", done.stdout)


class TestErrors(StatsCase):
    def assert_stats_error(self, *args):
        done = run_stats(*args)
        self.assertEqual(done.returncode, 1, f"stdout={done.stdout!r} stderr={done.stderr!r}")
        self.assertTrue(done.stderr.startswith("stats: "), done.stderr)
        return done

    def test_row_count_mismatch(self):
        b = self.fixture("base.rowstats", [(1, 0, 4), (1, 0, 4)])
        c = self.fixture("cand.rowstats", [(1, 0, 4)])
        self.assert_stats_error("compare", b, c)

    def test_row_numbers_not_aligned(self):
        b = self.fixture("base.rowstats", [(1, 0, 4), (1, 0, 4)])
        c = self.tmp / "cand.rowstats"
        c.write_text("1\t1\t0\t4\n3\t1\t0\t4\n", encoding="utf-8")
        self.assert_stats_error("compare", b, c)

    def test_non_ascii_digit(self):
        b = self.fixture("base.rowstats", [(1, 0, 4)])
        c = self.tmp / "cand.rowstats"
        c.write_text("1\t1\t０\t4\n", encoding="utf-8")
        self.assert_stats_error("compare", b, c)

    def test_ok_not_zero_or_one(self):
        b = self.fixture("base.rowstats", [(1, 0, 4)])
        c = self.tmp / "cand.rowstats"
        c.write_text("1\t2\t0\t4\n", encoding="utf-8")
        self.assert_stats_error("compare", b, c)

    def test_gold_lengths_differ(self):
        b = self.fixture("base.rowstats", [(1, 0, 4)])
        c = self.fixture("cand.rowstats", [(1, 0, 5)])
        self.assert_stats_error("compare", b, c)

    def test_zero_gold_total(self):
        b = self.fixture("base.rowstats", [(0, 1, 0)])
        c = self.fixture("cand.rowstats", [(1, 0, 0)])
        self.assert_stats_error("compare", b, c)

    def test_ci_out_of_range(self):
        b = self.fixture("base.rowstats", [(1, 0, 4)])
        c = self.fixture("cand.rowstats", [(1, 0, 4)])
        for level in (0.4, 0.499, 1.0):
            self.assert_stats_error("compare", b, c, "--ci", level)

    def test_cluster_count_mismatch(self):
        b = self.fixture("base.rowstats", [(1, 0, 4)])
        c = self.fixture("cand.rowstats", [(1, 0, 4)])
        clusters = self.fixture("clusters.txt", [])
        clusters.write_text("a\nb\n", encoding="utf-8")
        self.assert_stats_error("compare", b, c, "--cluster", clusters)

    def test_missing_file(self):
        b = self.fixture("base.rowstats", [(1, 0, 4)])
        self.assert_stats_error("compare", b, self.tmp / "absent.rowstats")


class TestAgainstReference(StatsCase):
    """以本機 BopoMola 的 evalstats.py（stats.py 的衍生來源）當 oracle。

    同輸入、同參數下 stdout 逐位元組相同。受測的 stats.py 是上游的衍生作品
    （見 legal/THIRD-PARTY-NOTICES.md L-35）；這裡只把上游腳本當子程序呼叫，不 import。
    """

    def setUp(self):
        super().setUp()
        # 上游 evalstats.py，stats.py 的衍生來源（見 legal/THIRD-PARTY-NOTICES.md L-35）。
        self.ref = ref_repo() / "tools" / "evalstats.py"
        if not self.ref.is_file():
            self.skipTest(f"沒有 BopoMola 對照實作：{self.ref}（設 HT_BOPOMOLA_REF）")

    def oracle(self, *args):
        done = subprocess.run(
            [sys.executable, str(self.ref), *map(str, args)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def compare_equal(self, *args):
        ours = run_stats(*args)
        self.assertEqual(ours.returncode, 0, ours.stderr)
        self.assertEqual(ours.stdout, self.oracle(*args))

    def test_compare_default(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        self.compare_equal("compare", b, c, "--label", "對照")

    def test_compare_net(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        self.compare_equal("compare", b, c, "--net")

    def test_compare_ci(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        for level in (0.9, 0.999, 0.5):
            self.compare_equal("compare", b, c, "--ci", level)

    def test_compare_cluster(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        clusters = self.fixture("clusters.txt", [])
        clusters.write_text(
            "\n".join(["m1"] * 5 + ["m2"] * 5 + ["m3"] * 5 + ["m4"] * 5) + "\n",
            encoding="utf-8",
        )
        self.compare_equal("compare", b, c, "--cluster", clusters, "--net")

    def test_compare_label_pipe(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        self.compare_equal("compare", b, c, "--label", "x|y")

    def test_compare_other_seed_and_resamples(self):
        base, cand = sample_pair()
        b = self.fixture("base.rowstats", base)
        c = self.fixture("cand.rowstats", cand)
        self.compare_equal(
            "compare", b, c, "--seed", 7, "--resamples", 2000, "--ci", 0.9
        )

    def test_mde_net_matches(self):
        for d in (1, 2, 5, 10, 38, 100):
            for alpha, power in ((0.05, 0.8), (0.01, 0.9)):
                ours = run_stats("mde", "--discordant", d, "--alpha", alpha, "--power", power)
                self.assertEqual(ours.returncode, 0, ours.stderr)
                with tempfile.TemporaryDirectory() as tmp:
                    b = Path(tmp) / "b"
                    c = Path(tmp) / "c"
                    write_rowstats(b, [(1, 0, 1)] * d)
                    write_rowstats(c, [(0, 1, 1)] * d)
                    oracle = self.oracle("mde", "--base", b, "--cand", c,
                                         "--alpha", alpha, "--power", power)
                expected = re.search(r"MDE net ([+-]\d+) rows", oracle)
                expected = int(expected.group(1)) if expected else None
                mine = re.search(r"(?:MDE net|net) ([+-]?\d+)", ours.stdout)
                mine = int(mine.group(1)) if mine else None
                self.assertEqual(mine, expected, f"D={d} alpha={alpha} power={power}")

    def test_mde_output_identical(self):
        for args in (
            ("--discordant", 38, "--alpha", 0.05),
            ("--discordant", 4, "--alpha", 0.001),
            ("--discordant", 0, "--alpha", 0.05),
            ("--discordant", 101, "--alpha", 0.01, "--power", 0.9),
        ):
            self.assertEqual(run_stats("mde", *args).stdout, self.oracle("mde", *args))


if __name__ == "__main__":
    unittest.main()

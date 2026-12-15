#!/usr/bin/env python3
"""Negative tests: faster numbers cannot rescue incomplete or incomparable traces."""

from copy import deepcopy
from runpy import run_path
from types import SimpleNamespace
from unittest import TestCase, main

from hash_bench import report, validate as v
from hash_bench.machine import ROOT


class Harness(TestCase):
    def setUp(self):
        self.args = SimpleNamespace(part="core", backend="swiss", size=1024, seeds=[1, 2, 3],
                                    quick=False, working_set="full", baseline="b", batch_ms=50,
                                    items=None, cycles=2)
        self.dataset = [dict(id=name, n=str(n), units=str(units), seed=str(seed),
                             signature=f"{seed:016x}", digest="0" * 16)
                        for name, (n, units) in v.manifest("core", "swiss", 1024).items()
                        for seed in self.args.seeds]
        self.one = self.dataset[0]
        self.samples = [dict(self.one, phase=phase, index=str(i), order=["AB", "BA"][i % 2],
                             a_ns="1024", b_ns="2048", ra="1", rb="2", retries="0")
                        for phase, pairs in (("AA", 2), ("XX", 2), ("AX", 4)) for i in range(pairs)]

    def test_frozen(self):
        v.check_plan(self.dataset, self.args)
        self.assertEqual(len(self.dataset), 3 * 26)
        for invalid in [self.dataset[:-1], self.dataset + [self.one],
                        [dict(self.one, seed="7"), *self.dataset[1:]],
                        [dict(self.one, n="100"), *self.dataset[1:]],
                        [dict(self.one, digest=""), *self.dataset[1:]]]:
            with self.assertRaises(ValueError):
                v.check_plan(invalid, self.args)

    def test_paired(self):
        def load(rows):
            return v.timing(rows, [self.one], 1, 1024)

        self.assertEqual(load(self.samples)[self.one["id"]]["AA", "1", 0], (1024 / 768,) * 2)
        for key, value in [("order", "BA"), ("seed", "3"), ("signature", "f" * 16),
                           ("a_ns", "1023"), ("ra", "0"), ("index", "1"), ("units", "2")]:
            with self.assertRaises(ValueError, msg=key):
                load([dict(self.samples[0], **{key: value}), *self.samples[1:]])
        for invalid in [self.samples[:-1], self.samples + [self.samples[0]]]:
            with self.assertRaises(ValueError):
                load(invalid)

    def test_space_requires_real_balanced_requests(self):
        request = dict(self.one, side="std", peak="2048", maximum="2048", initial_peak="0",
                       live="2048", clear_live="2048", capacity="900", calls="1", releases="1",
                       post_drop="0", slots="", control="", insert_events="")
        other = dict(request, side="allocx", slots="1024", control="1024")

        def check(row):
            v.space([row, other], [self.one])

        check(request)
        for key, value in [("peak", "2047"), ("releases", "0"), ("slots", "1024"),
                           ("insert_events", "1:1"), ("post_drop", "1"), ("capacity", "767")]:
            with self.assertRaises(ValueError, msg=key):
                check(dict(request, **{key: value}))

    def test_refusals_do_not_count_as_success(self):
        data = [dict(kind=kind, case=label, status=status, after="0",
                     prefix="4" if status == "ok" else "3", requests="3",
                     stage="1", metadata="2", overlap="3", peak="4")
                for kind in v.KINDS for label, status in v.FAILURES.items()]
        self.assertEqual(v.failures(data), dict(ok=4, denied=8, upstream=4))
        with self.assertRaises(ValueError):
            v.failures([dict(row, prefix="4") for row in data])
        with self.assertRaises(ValueError):
            v.failures(data[:-1])

    def test_controls_and_strict_interval(self):
        ok = dict(lo=.95, hi=1.05)
        self.assertEqual(report.classify(dict(lo=.8, hi=1.049), [ok]), "pass")
        self.assertEqual(report.classify(dict(lo=1, hi=1.05), [ok]), "open")
        self.assertEqual(report.classify(dict(lo=1.05, hi=2), [ok]), "slow")
        for dirty in [dict(lo=.949, hi=1), dict(lo=1, hi=1.051)]:
            self.assertEqual(report.classify(dict(lo=.9, hi=.9), [ok, dirty]), "noise")

    def test_block_pairing(self):
        base = v.timing(self.samples, [self.one], 1, 1024)
        runs = []
        for role in report.ORDER:
            group = deepcopy(base)
            for k, (a, b) in group[self.one["id"]].items():
                if role == "baseline" and k[0] == "AX":
                    group[self.one["id"]][k] = a, 2 * b
            runs.append(group)
        result = report.summarize(runs, report.ORDER)[self.one["id"]]
        self.assertEqual(result["ratio"]["mid"], 1)
        self.assertEqual(result["candidate_over_baseline"], dict(lo=.5, mid=.5, hi=.5, pairs=12))
        self.assertTrue(result["change_usable"])

    def test_non_promotable(self):
        gate = run_path(str(ROOT / "scripts/bench-hash.py"))["screen"]
        rows = {r["id"]: dict(state="pass", change_usable=True) for r in self.dataset}
        self.assertEqual(gate(self.args, rows), "not-applicable")
        self.args.part = "all"
        self.assertEqual(gate(self.args, rows), "unresolved")
        rows = {key: dict(state="pass", change_usable=True)
                for key in v.manifest("all", "swiss", self.args.size)}
        self.assertEqual(gate(self.args, rows), "pass")
        self.args.quick = True
        self.assertEqual(gate(self.args, rows), "not-applicable")
        self.args.quick = False
        rows.popitem()
        self.assertNotEqual(gate(self.args, rows), "pass")


if __name__ == "__main__":
    main()

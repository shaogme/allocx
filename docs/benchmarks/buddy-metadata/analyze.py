"""Paired round medians, 95% bootstrap intervals, and dedicated gate checks."""

import csv
import sys
from collections import defaultdict
from pathlib import Path

import numpy as np

SEED = 0x9EE71021
NBOOT = 2500
PAIRS = {"hot", "rand25", "rand75", "rand95", "low"}
GATES = {"hot", "rand25", "rand75", "rand95"}


def controls(name):
    if name.startswith(("vm-", "buf-")):
        return [name.split("-")[0] + "-a0-tuned"]
    if name.startswith("large-"):
        return ["large-borrow"]
    if name.startswith("a4-small"):
        return ["a3-in"]
    if name == "a0-tuned":
        return ["a0-default"]
    if name.startswith("a4-"):
        return ["a0-tuned", "a3-in"]
    if not name.startswith(("a1-", "a2-", "a3-")):
        return ["a0-tuned"]
    stage, policy = name.split("-")
    prior = ["a0-tuned"]
    if stage != "a1":
        prior.append(f"a{int(stage[1]) - 1}-{policy}")
    order = ["in", "borrow", "pool", "sys"]
    return prior + [f"{stage}-{p}" for p in order[:order.index(policy)]]


def paired(values, reference, draws):
    ratios = values / reference
    resamples = np.median(ratios[draws], axis=1)
    low, high = np.percentile(resamples, [2.5, 97.5])
    return [np.median(ratios), low, high]


def analyze(path):
    groups = defaultdict(lambda: defaultdict(list))
    with path.open() as source:
        for row in csv.DictReader(source):
            key = (int(row["roots"]), int(row["H"]), row["metric"])
            entries = groups[key][row["stage"]]
            if int(row["round"]) != len(entries):
                raise ValueError(f"missing or duplicate round: {row}")
            entries.append([float(row[k]) for k in ("ns", "a", "b", "c", "count")])
    rng = np.random.default_rng(SEED)
    drawings = {}
    decisions = []
    gate_rows = []
    with path.with_suffix(".summary.csv").open("w") as target:
        emit = csv.writer(target, lineterminator="\n").writerow
        emit(["N", "H", "metric", "stage", "rounds", "n", "median_ns", "a", "b", "c",
              "pairs_per_s", "control", "ratio", "lo", "hi", "decision"])
        for (roots, order, metric), stages in groups.items():
            kind = metric.split("-")[0]
            latency = metric.endswith(("-alloc", "-free"))
            # Each latency distribution belongs to one round. Compare the
            # p99 samples, not the mean time or the percentile of batch means.
            column = 3 if latency else 0
            for name, samples in stages.items():
                n = len(samples)
                if n not in drawings:
                    drawings[n] = rng.integers(0, n, (NBOOT, n))
                data = np.asarray(samples)
                ns, a, b, c, count = np.median(data, axis=0)
                rate = round(1e9 / ns) if metric in PAIRS or metric.startswith("tiny-") else ""
                fields = [roots, order, metric, name, n, int(count), ns, a, b, c, rate]
                refs = [p for p in controls(name) if p != name and p in stages]
                if not refs or ns == 0:
                    emit(fields + [""] * 5)
                    continue
                for ref in refs:
                    reference = np.asarray(stages[ref])[:, column]
                    if n != len(reference) or np.min(reference) <= 0:
                        raise ValueError(f"invalid reference for {fields}")
                    ratio = paired(data[:, column], reference, drawings[n])
                    verdict = ""
                    if name == "a3-in" and ref == "a0-tuned" and kind in GATES:
                        limit = 1.10 if latency else 1.05
                        verdict = "PASS" if ratio[2] <= limit else "FAIL" if ratio[1] > limit else "UNRESOLVED"
                        if n < 31 or (latency and data[:, 4].sum() < 100000):
                            verdict = "INSUFFICIENT"
                        decisions.append(verdict)
                        gate_rows.append([
                            roots, order, metric, n, int(data[:, 4].sum()),
                            "p99" if latency else "ns/pair",
                            np.median(reference), np.median(data[:, column]),
                            *ratio, limit, verdict,
                        ])
                        if verdict != "PASS":
                            print(path.name, roots, order, metric, list(map(float, ratio)), verdict)
                    emit(fields + [ref, *ratio, verdict])
    if decisions:
        with path.with_suffix(".checks.csv").open("w") as output:
            writer = csv.writer(output, lineterminator="\n")
            writer.writerow(["roots", "H", "metric", "rounds", "samples", "statistic",
                             "A0_ns", "A3_ns", "paired_ratio", "lo95", "hi95", "limit", "decision"])
            writer.writerows(sorted(gate_rows))
        print(path.name, "pass", decisions.count("PASS"), "/", len(decisions))
    return path.stem not in {"gates", "confirm"} or decisions == ["PASS"] * 60


if __name__ == "__main__":
    ok = [analyze(Path(filename)) for filename in sys.argv[1:]]
    if not ok or not all(ok):
        raise SystemExit("missing results or default-path performance not accepted")

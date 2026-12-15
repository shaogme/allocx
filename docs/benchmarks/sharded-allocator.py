"""Summarize sharding CSVs; one equally weighted observation per A/B pair."""

import csv
from collections import defaultdict
from functools import cache
from pathlib import Path
from random import Random
from statistics import median
import sys

KEY = ("engine", "n", "workers", "pattern", "baseline", "candidate")
METRICS = ("mpps", "time", "release99")
DRAWS = 5000


@cache
def ranks(n):
    """Bootstrap median ranks of an n-element sorted empirical distribution."""
    rng = Random(0x51A7D)
    for_draw = []
    for _ in range(DRAWS):
        positions = sorted(rng.choices(range(n), k=n))
        for_draw.append((positions[(n - 1) // 2], positions[n // 2]))
    return for_draw


def interval(values):
    values.sort()
    draws = sorted((values[i] + values[j]) / 2 for i, j in ranks(len(values)))
    return median(values), draws[DRAWS // 40 - 1], draws[39 * DRAWS // 40 - 1]


def calibrates(stat):
    center, lo, hi = stat
    return 0.90 <= center <= 1.10 and lo >= 0.80 and hi <= 1.25


def read(path):
    cases = defaultdict(lambda: defaultdict(lambda: defaultdict(dict)))
    with path.open(encoding="utf-8", newline="") as csvfile:
        for row in csv.DictReader(csvfile):
            key = tuple(row[k] for k in KEY)
            phase, arm = row["phase"], row["arm"]
            pair = cases[key][phase][int(row["round"])]
            if arm in pair:
                raise ValueError(f"duplicate arm in {key}")
            row["time"] = int(row["ns"]) / int(row["pairs"])
            row["mpps"] = 1000 / row["time"]
            row["min_worker_mpps"] = int(row["pairs"]) * 1000 / int(row["workers"]) / int(row["slow_ns"])
            pair[arm] = row
    return cases


def analyze(path):
    for key, phases in read(path).items():
        out = dict(zip(KEY, key))
        out["file"] = path.name
        checks = {}
        for phase in ("AA", "AB"):
            rounds = phases[phase]
            if not rounds or set(rounds) != set(range(len(rounds))):
                raise ValueError(f"missing rounds in {key}/{phase}")
            out[phase] = len(rounds)
            ratios = {metric: [] for metric in METRICS}
            for i, pair in rounds.items():
                if list(pair) != (["B", "A"] if i % 2 else ["A", "B"]):
                    raise ValueError(f"bad run order in {key}/{phase}/{i}")
                a, b = pair["A"], pair["B"]
                candidate = key[-1] if phase == "AB" else key[-2]
                if (a["path"], b["path"], a["pairs"]) != (key[-2], candidate, b["pairs"]):
                    raise ValueError(f"mismatched pair in {key}/{phase}/{i}")
                for metric in METRICS:
                    ratios[metric].append(float(b[metric]) / float(a[metric]))
            for metric, values in ratios.items():
                stat = interval(values)
                if phase == "AA":
                    checks[metric] = calibrates(stat)
                    out[f"stable_{metric}"] = checks[metric]
                for name, value in zip(("median", "lo", "hi"), stat):
                    out[f"{phase}_{metric}_{name}"] = f"{value:.6f}"
        for arm in ("A", "B", "C"):
            rows = [pair[arm] for pair in phases["channel" if arm == "C" else "AB"].values()]
            for metric in ("metadata", "pairs", "mpps", "min_worker_mpps", "alloc99", "release99",
                           "resize99", "remote99", "packet99"):
                values = [float(r[metric]) for r in rows if r[metric] != ""]
                out[f"{arm}_{metric}"] = f"{median(values):.5f}" if values else ""
        yield out


def main(paths):
    writer = None
    for path in paths:
        for row in analyze(Path(path)):
            if writer is None:
                writer = csv.DictWriter(sys.stdout, fieldnames=list(row))
                writer.writeheader()
            writer.writerow(row)


if __name__ == "__main__":
    main(sys.argv[1:])

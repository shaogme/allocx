#!/usr/bin/env python3
"""Paired *local* screening only. Not the 139-workload full/all gate."""

import argparse
import csv
import math
import random
import subprocess
from collections import defaultdict
from pathlib import Path
from statistics import median

SEEDS = (0x4A6F792120261209, 0x243F6A8885A308D3, 0x9E3779B97F4A7C15)
TARGETS = {
    "ascending/half", "ascending/nth", "ascending/iterate",
    "reverse/insert", "ascending/remove",
}
GUARDS = {
    "ascending/interleaved", "ascending/outside", "ascending/clear",
    "set/iterate", "set/interleaved", "random/insert", "random/remove",
    "random/mixed", "costly/insert", "costly/remove", "wide/insert", "wide/remove",
}
HEADER = ("workload", "base_ns", "candidate_ns", "paired_median", "lo", "hi", "screen")


def collect(args, start, stop):
    for i in range(start, stop + 1):
        runs = [("base", args.base), ("candidate", args.candidate)]
        if i % 2 == 0:
            runs.reverse()
        for label, binary in runs:
            with (args.output / f"{label}-{i}.csv").open("x") as out:
                subprocess.run(
                    ["taskset", "-c", str(args.cpu), str(binary.resolve()),
                     "--items", str(args.items), "--samples", "10",
                     "--seed", hex(SEEDS[(i - 1) % 3]),
                     "--llc-bytes", str(args.llc_bytes)],
                    stdout=out, check=True,
                )


def read(path, i):
    samples = defaultdict(list)
    memory = {}
    meta = {}
    with path.open() as f:
        for fields in csv.reader(f):
            kind, key, *values = fields
            if kind == "sample":
                timings = samples[key.removeprefix("probe/")]
                ns = float(values[3])
                if int(values[0]) != len(timings) or not math.isfinite(ns) or ns <= 0:
                    raise ValueError(f"invalid or out-of-order sample in {path}: {key}")
                timings.append(ns)
            elif kind == "profile":
                stats = dict(v.strip().split("=") for v in values)
                memory[key] = tuple(int(stats[metric]) for metric in
                                    ("live_requested_bytes", "peak_requested_bytes"))
            elif kind == "meta" and key != "batch":
                meta[key] = tuple(values)
    if (meta.get("gate") != ("not-applicable",) or meta.get("diagnostics") != ("false",)
            or meta.get("seed") != (hex(SEEDS[(i - 1) % 3]),)
            or len(samples) != 81 or any(len(v) != 10 for v in samples.values())
            or not samples.keys() >= TARGETS | GUARDS or len(memory) != 11
            or not meta.get("affinity", ("",))[0].isdigit()
            or not meta.get("probe_items", ("",))[0].isdigit()):
        raise ValueError(f"wrong probe, seed, diagnostics or sample count: {path}")
    del meta["seed"]
    return {k: median(v) for k, v in samples.items()}, memory, meta


def summarize(output, pairs):
    base, candidate = defaultdict(list), defaultdict(list)
    ratios = defaultdict(list)
    peak_ratio = 0
    expected_meta = None
    for i in range(1, pairs + 1):
        a, a_mem, a_meta = read(output / f"base-{i}.csv", i)
        b, b_mem, b_meta = read(output / f"candidate-{i}.csv", i)
        if expected_meta is None:
            expected_meta = a_meta
        if a.keys() != b.keys() or a_mem.keys() != b_mem.keys() or not (
            expected_meta == a_meta == b_meta
        ):
            raise ValueError(f"unpaired workloads, environment or options in pair {i}")
        for k in a_mem:
            for old, new in zip(a_mem[k], b_mem[k]):
                ratio = new / old if old else (float("inf") if new else 1)
                peak_ratio = max(peak_ratio, ratio)
        if ratios and ratios.keys() != a.keys():
            raise ValueError(f"workload names changed in pair {i}")
        for k in a:
            base[k].append(a[k])
            candidate[k].append(b[k])
            ratios[k].append(b[k] / a[k])
    # Reuse the same whole-process resample across all workloads. Ten
    # within-process timings do not count as ten independent processes.
    rng = random.Random(SEEDS[0])
    bootstrap = [rng.choices(range(pairs), k=pairs) for _ in range(10_000)]
    status = set()
    with (output / f"screen-{pairs}.csv").open("w", newline="") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(HEADER)
        for k, observations in ratios.items():
            draws = sorted(median(observations[j] for j in sample) for sample in bootstrap)
            low, high = draws[250], draws[9750]
            verdict = "exploratory"
            if k in TARGETS | GUARDS:
                limit = 0.90 if k in TARGETS else 1.05
                verdict = "pass" if high <= limit else "fail" if low > limit else "unresolved"
                status.add(verdict)
            writer.writerow([k, median(base[k]), median(candidate[k]), median(observations),
                             low, high, verdict])
    print(f"{pairs} pairs; max live/peak ratio {peak_ratio:g}; local timings {sorted(status)}")
    print("Check correctness and stack separately. No full/all claim.")
    if "fail" in status or peak_ratio > 1.05:
        return "fail"
    return "unresolved" if "unresolved" in status else "pass"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--base", type=Path)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--cpu", type=int)
    parser.add_argument("--items", type=int, default=32_768)
    parser.add_argument("--llc-bytes", type=int)
    parser.add_argument("--summarize-only", type=int, choices=(12, 36))
    args = parser.parse_args()
    if args.summarize_only:
        return summarize(args.output, args.summarize_only)
    if None in (args.base, args.candidate, args.cpu, args.llc_bytes):
        parser.error("supply --base, --candidate, --cpu and --llc-bytes")
    args.output.mkdir(parents=True, exist_ok=False)
    collect(args, 1, 12)
    result = summarize(args.output, 12)
    if result == "unresolved":
        collect(args, 13, 36)
        result = summarize(args.output, 36)
    return result


if __name__ == "__main__":
    result = main()
    if result != "pass":
        raise SystemExit(f"local screen: {result}")

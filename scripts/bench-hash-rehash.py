#!/usr/bin/env python3
"""Run balanced, pinned pairs on the same public-API driver, or resummarize its CSVs."""

import argparse
import csv
from collections import defaultdict
from pathlib import Path
import random
from statistics import median
import subprocess
import sys
import time


def run(args):
    if args.rounds < 2 or args.aa < 2 or args.rounds % 2 or args.aa % 2:
        raise ValueError("positive, even A/A and A/B pair counts required")
    args.out.mkdir(parents=True, exist_ok=False)
    if args.kind == "ops":
        driver = ["replay", "20000", "reserve", "timing", "16384,65536", "swiss"]
    elif args.kind in ("step", "tiny"):
        driver = ["rehash", "tiny"] if args.kind == "tiny" else ["rehash"]
    else:
        modes = "swiss" if args.kind == "swiss" else "swiss,c975,c95,c975s,c95s"
        driver = ["replay", "20000", "reserve", "batch", "16384,65536", modes]
    for group, rounds, right in (("aa", args.aa, args.base), ("ab", args.rounds, args.candidate)):
        for index in range(rounds):
            order = [("a", args.base), ("b", right)]
            if index % 2:
                order.reverse()
            for side, directory in order:
                path = args.out / f"{group}-{index:03}-{side}.csv"
                start = time.monotonic()
                with path.open("x") as stream:
                    subprocess.run(["taskset", "-c", str(args.cpu), directory / driver[0],
                                    *driver[1:]], check=True, stdout=stream)
                print(path.name, f"{time.monotonic() - start:.3f}s", flush=True, file=sys.stderr)


def read(path):
    # A unit is an entire rotation workload (equal number of rounds in all 12
    # scenarios per seed) or one isolated rebuild for a fixture and seed.
    groups = defaultdict(dict)
    with path.open() as f:
        rows = csv.DictReader(f)
        batch = "batch_ns" in (rows.fieldnames or [])
        for row in rows:
            if batch:
                if row["status"] != "ok" or row["completed"] != "20000":
                    raise ValueError(f"incomplete trace in {path}")
                name = row["mode"] + "-" + row["kind"]
                key = (row["n"], row["live"], row["hot"], row["signature"])
                elapsed = row["batch_ns"]
            else:
                name = row["fixture"]
                key = row["sample"]
                elapsed = row["ns"]
            data = groups[(name, row["seed"])]
            if key in data:
                raise ValueError(f"duplicate trace in {path}")
            data[key] = int(elapsed)
    swiss = batch and all(name in ("swiss-map", "swiss-set") for name, _ in groups)
    if batch:
        n_groups, per_seed = (6 if swiss else 30), 12
    elif len(groups) == 6:
        n_groups, per_seed = 6, 128
    else:
        n_groups, per_seed = (57 if ("swiss-aligned-3584", "1") in groups else 54), 3
    if len(groups) != n_groups or any(len(x) != per_seed for x in groups.values()):
        raise ValueError(f"incomplete matrix in {path}")
    return groups, batch


def interval(values):
    # Resample process pairs as blocks; do not turn 360 rows into 360 trials.
    rng = random.Random(4106318)
    n = len(values)
    boot = sorted(median(rng.choices(values, k=n)) for _ in range(10000))
    return median(values), boot[249], boot[9749]


def main_block(name, slots):
    # Independent x86_64 request arithmetic for the fixture types only.
    align, stride = 8, 8 if name.endswith("-set") else 16
    if name == "swiss-u32":
        align, stride = 4, 8
    if name in ("swiss-wide", "swiss-aligned"):
        stride = 264
        align = 128 if name == "swiss-aligned" else 8
    used = (stride + 1) * slots
    if name.startswith("chained-"):
        cap = slots - (slots + 39) // 40
        heads = 1 << ((cap + 3) // 4 - 1).bit_length()
        used += heads + (slots + 7) // 8 + (heads + 7) // 8
    return (used + align - 1) // align * align, align


def audit(args):
    def load(path):
        with path.open() as stream:
            return list(csv.DictReader(stream))

    base, h1, h2 = map(load, (args.base, args.compact, args.reverse))
    if len({(r["fixture"], r["seed"]) for r in base}) != 57 or len(base) != 57:
        raise ValueError("expected 19 fixtures x 3 seeds")
    ignore = {"ns", "scratch", "width", "peak", "requests"}
    for a, b, c in zip(base, h1, h2, strict=True):
        if any(a[k] != b[k] or b[k] != c[k] for k in a.keys() - ignore):
            raise ValueError(f"structure or callback drift: {a['fixture']}")
        name, count = a["fixture"].rsplit("-", 1)
        n, slots = int(count), int(a["slots"])
        old, align = main_block(name, int(a["old_slots"]))
        new, _ = main_block(name, slots)
        compact = 2 if slots <= 65536 else 4
        for row, width in ((a, 8), (b, compact), (c, 0)):
            scratch, peak = n * width, old + new + n * width
            fields = ("old", "new", "scratch", "width", "peak", "old_hashes")
            if tuple(int(row[k]) for k in fields) != (old, new, scratch, width, peak, n):
                raise ValueError(f"unexpected accounting: {row}")
            before, after, tmp = f"{old}@{align}", f"{new}@{align}", f"{scratch}@{width}"
            events = [f"+{before}", f"+{after}"]
            if width:
                events.append(f"+{tmp}")
            events.append(f"-{before}")
            if width:
                events.append(f"-{tmp}")
            events.append(f"-{after}")
            if row["requests"].split() != events:
                raise ValueError(f"unexpected request sequence: {row}")
    print("Matched 57 cases x 3 builds: requests, peaks, hashes and geometry.")


def quantiles(data):
    data = sorted(data)
    return median(data), data[(len(data) * 95 + 99) // 100 - 1]


def normal(folder):
    print("group,side,kind,scenarios,delete_p50,delete_p99,insert_p50,insert_p99,"
          "hit_p50,hit_p99,miss_p50,miss_p99")
    for group in ("aa", "ab"):
        for side in "ab":
            groups = defaultdict(list)
            files = sorted(folder.glob(f"{group}-*-{side}.csv"))
            for path in files:
                with path.open() as stream:
                    for row in csv.DictReader(stream):
                        if row["status"] != "ok" or row["completed"] != "20000":
                            raise ValueError(f"incomplete trace in {path}")
                        if row["rebuilds"] == "0":
                            groups[row["kind"]].append([
                                int(row[op + "_ns"].split(":")[index])
                                for op in ("delete", "insert", "hit", "miss")
                                for index in (0, 2)
                            ])
            for kind in ("map", "set"):
                values = groups[kind]
                if not files or len(values) != len(files) * 21:
                    raise ValueError("unexpected number of traces without a rebuild")
                print(group, side, kind, len(values), *map(median, zip(*values)), sep=",")


def summary(folder):
    print("group,fixture,pairs,ratio,lo95,hi95,seed1,seed2,seed3,n_per_side,a_p50_ns,a_p95_ns,b_p50_ns,b_p95_ns")
    for group in ("aa", "ab"):
        pairs, a_times, b_times = defaultdict(list), defaultdict(list), defaultdict(list)
        files = sorted(folder.glob(f"{group}-*-a.csv"))
        if not files or len(files) != len(list(folder.glob(f"{group}-*-b.csv"))):
            raise ValueError("missing half of a pair")
        for path in files:
            a, batch = read(path)
            b, other = read(path.with_name(path.name.replace("-a.", "-b.")))
            if batch != other or a.keys() != b.keys():
                raise ValueError("mismatched groups")
            for name, seed in a:
                x, y = a[name, seed], b[name, seed]
                if x.keys() != y.keys():
                    raise ValueError("mismatched trace signatures")
                aggregate = sum if batch else median
                pairs[name, seed].append(aggregate(y.values()) / aggregate(x.values()))
                a_times[name].extend([sum(x.values())] if batch else x.values())
                b_times[name].extend([sum(y.values())] if batch else y.values())
        for name in sorted(set(k[0] for k in pairs)):
            by_seed = [pairs[name, seed] for seed in ("1", "2", "3")]
            if not all(len(r) == len(files) for r in by_seed):
                raise ValueError("unbalanced seeds")
            result = interval([median(p) for p in zip(*by_seed)])
            columns = (*result, *map(median, by_seed))
            print(group, name, len(files), *(f"{v:.5f}" for v in columns), len(a_times[name]),
                  *quantiles(a_times[name]), *quantiles(b_times[name]), sep=",")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cmd = cli.add_subparsers(required=True)
    collect = cmd.add_parser("run")
    collect.add_argument("kind", choices=["batch", "swiss", "step", "tiny", "ops"])
    collect.add_argument("base", type=Path, help="directory containing baseline binaries")
    collect.add_argument("candidate", type=Path)
    collect.add_argument("out", type=Path)
    collect.add_argument("--cpu", type=int, default=8)
    collect.add_argument("--rounds", type=int, default=20)
    collect.add_argument("--aa", type=int, default=6)
    collect.set_defaults(action=run)
    report = cmd.add_parser("summary")
    report.add_argument("out", type=Path)
    report.set_defaults(action=lambda a: summary(a.out))
    ops = cmd.add_parser("normal", help="summarize the ops matrix, omitting rehash traces")
    ops.add_argument("out", type=Path)
    ops.set_defaults(action=lambda a: normal(a.out))
    check = cmd.add_parser("audit", help="verify three x86_64 rehash audit files")
    for arg in ("base", "compact", "reverse"):
        check.add_argument(arg, type=Path)
    check.set_defaults(action=audit)
    options = cli.parse_args()
    options.action(options)

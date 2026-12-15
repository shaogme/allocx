#!/usr/bin/env python3
"""Paired Swiss growth screen on Linux. All builds are in a temporary directory."""

import argparse
import csv
import datetime as dt
import fcntl
import json
import os
import random
import shutil
import subprocess
import tempfile
from collections import defaultdict
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
SUITES = {"disabled": ("base", "off"), "enabled": ("off", "on")}
GROUPS = {"aa": 12, "ab": 60}
METRICS = ["step", "full", "step_p50", "step_p99", "full_p50", "full_p99"]


def stamp():
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds")


def build(tmp, base):
    revision = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", base + "^{commit}"],
        cwd=ROOT, text=True,
    ).strip()
    print("base", revision, flush=True)
    baseline = tmp / "baseline"
    baseline.mkdir()
    archive = subprocess.check_output(
        ["git", "archive", revision, "Cargo.toml", "Cargo.lock", "crates", "docs/safety"],
        cwd=ROOT,
    )
    subprocess.run(["tar", "-xf", "-", "-C", baseline], input=archive, check=True)
    programs = {}
    for name in ("base", "off", "on"):
        path = tmp / name
        (path / "src").mkdir(parents=True)
        src = baseline if name == "base" else ROOT
        shutil.copyfile(HERE / "budget.rs", path / "src/main.rs")
        manifest = path / "Cargo.toml"
        dependencies = ["allocx-hash", "allocx-testkit"]
        if name == "on":
            dependencies += ["allocx-quota", "allocx-core"]
        with manifest.open("x") as f:
            f.write('[package]\nname = "budget-probe"\nversion = "0.0.1"\nedition = "2024"\n'
                    '[workspace]\n[features]\nmeter = []\n[profile.release]\ncodegen-units = 1\n'
                    '[dependencies]\n')
            for dep in dependencies:
                location = json.dumps(str(src / "crates" / dep))
                f.write(f"{dep} = {{ path = {location}, default-features = false }}\n")
        target = path / "target"
        extra = ["--features", "meter"] if name == "on" else []
        subprocess.run(["cargo", "build", "--offline", "--release", "--manifest-path", manifest,
                        "--target-dir", target, *extra], cwd=ROOT, check=True)
        programs[name] = target / "release/budget-probe"
    return programs


def sample(program, n):
    row = subprocess.check_output([program, str(n)], text=True).strip()
    repeats, step, full, sp50, sp99, fp50, fp99, metadata = map(int, row.split(","))
    if n != repeats or metadata != 19_456 or not 0 < step < full:
        raise ValueError(f"inconsistent timing or geometry: {row}")
    return [step, full, sp50, sp99, fp50, fp99]


def run(programs, args):
    os.sched_setaffinity(0, {args.cpu})
    print("start", stamp(), "cpu", args.cpu, flush=True)
    calibration = [sample(program, 256)[0] / 256
                   for program in programs.values() for _ in range(3)]
    n = int(args.target_ms * 1_000_000 / min(calibration)) + 1
    print("calibration", calibration, "repeats", n, flush=True)
    if args.smoke:
        print("smoke only: no performance result")
        return
    with (args.output / "samples.csv").open("x", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(["suite", "group", "pair", "side", "kind", "utc", "repeats"] + METRICS)
        for suite, (left, candidate) in SUITES.items():
            for group, count in GROUPS.items():
                right = left if group == "aa" else candidate
                for pair in range(count):
                    order = [("a", left), ("b", right)]
                    if pair % 2:
                        order.reverse()
                    while True:
                        rows = [[suite, group, pair, side, kind, stamp(), n,
                                 *sample(programs[kind], n)] for side, kind in order]
                        if all(row[7] >= 50_000_000 for row in rows):
                            break
                        # Never keep a lone arm of an undersized pair.
                        n *= 2
                    writer.writerows(rows)
                    f.flush()
                print(stamp(), suite, group, count, flush=True)
    print("stop", stamp(), flush=True)


def interval(values):
    rng = random.Random(101_602)
    sims = sorted(median(rng.choices(values, k=len(values))) for _ in range(10_000))
    return median(values), sims[249], sims[9749]


def metric(row, field):
    divisor = int(row["repeats"]) if field in ("step", "full") else 1
    return int(row[field]) / divisor


def summarize(path):
    rows = defaultdict(lambda: defaultdict(dict))
    with path.open(newline="") as f:
        for row in csv.DictReader(f):
            group, suite, side, index = row["group"], row["suite"], row["side"], int(row["pair"])
            pair = rows[(suite, group)][index]
            left, right = SUITES[suite]
            kind = left if side == "a" or group == "aa" else right
            if (side not in ("a", "b") or side in pair or row["kind"] != kind
                    or index not in range(GROUPS[group]) or int(row["repeats"]) <= 0
                    or not 50_000_000 <= int(row["step"]) < int(row["full"])):
                raise ValueError(f"invalid pair: {row}")
            pair[side] = row
    print("suite group metric median_A_ns median_B_ns ratio ci_low ci_high")
    for suite in SUITES:
        for group, count in GROUPS.items():
            pairs = rows[(suite, group)]
            if len(pairs) != count or any(len(p) != 2 for p in pairs.values()):
                raise ValueError("incomplete pairs")
            for field in METRICS:
                a = [metric(pair["a"], field) for pair in pairs.values()]
                b = [metric(pair["b"], field) for pair in pairs.values()]
                center, low, high = interval([y / x for x, y in zip(a, b)])
                print(suite, group, field, f"{median(a):.3f}", f"{median(b):.3f}",
                      f"{center:.6f}", f"{low:.6f}", f"{high:.6f}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="2d4afba69b505c50777fa32353f05e37e65f9789")
    parser.add_argument("--cpu", type=int)
    parser.add_argument("--lock", type=Path)
    parser.add_argument("--output", type=Path, help="fresh directory for samples.csv")
    parser.add_argument("--summary", type=Path, help="only summarize an existing samples.csv")
    parser.add_argument("--target-ms", type=int, default=81)
    parser.add_argument("--smoke", action="store_true", help="only build and calibrate")
    args = parser.parse_args()
    if args.summary:
        summarize(args.summary)
        return
    if args.cpu is None or args.lock is None or not (args.output or args.smoke):
        parser.error("supply --cpu, --lock and a fresh --output (or --smoke)")
    if args.target_ms < 50:
        parser.error("throughput batches require at least 50 ms")
    if not args.smoke:
        args.output.mkdir(parents=True)
    with args.lock.open("a") as lock, tempfile.TemporaryDirectory() as tmp:
        fcntl.flock(lock, fcntl.LOCK_SH)
        programs = build(Path(tmp), args.base)
        fcntl.flock(lock, fcntl.LOCK_EX)
        run(programs, args)
        fcntl.flock(lock, fcntl.LOCK_SH)
        if not args.smoke:
            summarize(args.output / "samples.csv")


if __name__ == "__main__":
    main()

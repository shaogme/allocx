#!/usr/bin/env python3
"""Local paired screening. All artifacts go to a fresh output or temporary directory."""
import argparse
import csv
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
from collections import defaultdict
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
POLICIES = ("legacy", "bump", "resize", "reclaim")


def build(root, source, feature):
    target = root / feature
    target.mkdir()
    shutil.copy(HERE / "arena-probe.rs", target / "probe.rs")
    cargo = target / "Cargo.toml"
    cargo.write_text(f"""[package]
name = "probe"
version = "0.0.0"
edition = "2024"
[workspace]
[features]
legacy = []
bump = []
resize = []
reclaim = []
[[bin]]
name = "probe"
path = "probe.rs"
[dependencies]
allocx = {{ path = {json.dumps(str(source / 'crates/allocx'))}, features = ["bootstrap"] }}
""")
    subprocess.run(["cargo", "build", "--offline", "--quiet", "--release", "--manifest-path",
                    str(cargo), "--target-dir", str(target / "out"), "--features", feature],
                   check=True)
    return target / "out/release/probe"


def run(args, tmp):
    base = tmp / "base"
    base.mkdir()
    data = subprocess.check_output(["git", "archive", "--format=tar", args.base], cwd=HERE.parent)
    subprocess.run(["tar", "-xf", "-", "-C", str(base)], input=data, check=True)
    binaries = {p: build(tmp, base if p == "legacy" else HERE.parent, p) for p in POLICIES}
    os.sched_setaffinity(0, {args.cpu})
    with (args.output / "budget.csv").open("x") as budget:
        budget.write("policy,bytes,len,moves,mapped_bytes,peak_used,after_drop,trimmed,handle,metadata\n")
        for policy, binary in binaries.items():
            lines = subprocess.check_output([binary, "--budget"], text=True)
            for line in lines.splitlines():
                budget.write(f"{policy},{line}\n")
    with (args.output / "traffic.csv").open("x") as traffic:
        traffic.write("policy,case,resizes,moves,mapped_bytes,peak_used,after_drop\n")
        for policy, binary in binaries.items():
            lines = subprocess.check_output([binary, "--traffic"], text=True)
            for line in lines.splitlines():
                traffic.write(f"{policy},{line}\n")
    with (args.output / "raw.csv").open("x") as raw:
        raw.write("round,policy,case,p50_ns,p99_ns\n")
        for i in range(args.rounds):
            start = i % len(POLICIES)
            for policy in POLICIES[start:] + POLICIES[:start]:
                lines = subprocess.check_output([binaries[policy]], text=True)
                for line in lines.splitlines():
                    raw.write(f"{i},{policy},{line}\n")
            raw.flush()
    with (args.output / "summary.csv").open("x") as output:
        summarize(args.output / "raw.csv", output)


def summarize(raw, output):
    rows = defaultdict(dict)
    rounds = set()
    with raw.open() as source:
        for row in csv.DictReader(source):
            index = int(row["round"])
            rounds.add(index)
            values = rows[row["case"], row["policy"]]
            if index in values:
                raise ValueError(f"duplicate measurement: {row}")
            values[index] = (float(row["p50_ns"]), float(row["p99_ns"]))
    n = len(rounds)
    if n < 15 or rounds != set(range(n)):
        raise ValueError("expected at least 15 contiguous paired rounds")
    writer = csv.writer(output, lineterminator="\n")
    writer.writerow(["case", "policy", "p50_ns", "p99_ns", "reference", "ratio", "lo", "hi"])
    # Exact binomial confidence interval for the population median of paired ratios.
    k = max(i for i in range(n // 2) if sum(math.comb(n, j) for j in range(i)) / 2**n <= 0.025)
    for (case, policy), values in rows.items():
        reference = "scope" if case == "typed" else case
        ref_policy = policy if case == "typed" else "legacy"
        base_values = rows[reference, ref_policy]
        ratios = sorted(values[i][0] / base_values[i][0] for i in range(n))
        writer.writerow([case, policy, median(s[0] for s in values.values()),
                         median(s[1] for s in values.values()), f"{ref_policy}:{reference}",
                         median(ratios), ratios[k], ratios[-1-k]])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="ecb2bc737ff7ed3a985c2c3c9f05a6b34dbd76c8")
    parser.add_argument("--cpu", type=int)
    parser.add_argument("--summarize", type=Path)
    parser.add_argument("--rounds", type=int, default=28)
    parser.add_argument("--output", type=Path)
    options = parser.parse_args()
    if options.summarize:
        summarize(options.summarize, sys.stdout)
        sys.exit(0)
    if options.output is None or options.cpu is None:
        parser.error("supply --output and --cpu or --summarize RAW_CSV")
    if options.rounds < 15:
        parser.error("use at least 15 paired rounds")
    options.output.mkdir(parents=True)
    with tempfile.TemporaryDirectory() as directory:
        run(options, Path(directory))

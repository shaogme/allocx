"""Optional x86_64 G2: same-tree diagnostics, never a promotion gate."""
import argparse
import csv
import json
import os
import random
import subprocess
import tempfile
from collections import defaultdict
from itertools import product
from pathlib import Path
from statistics import median

from build import FLAGS, HERE, library, metadata, sha, snapshot, variant
from score import read, stats

DEGREES = (8, 32)
SIZES = (127, 32768)
LAYOUTS = ("u32", "u64", "prefix")
SEEDS = (0xAA5612361FA5D139, 0x11B63D99B491DD04, 0xC2E606D4814397AB)
OPS = ("hit", "gap", "low", "high", "rotate", "left", "right")
SCALARS = ("S0", "Set", "binary", "linear", "L4", "L8", "L12", "L16")
MODES = {"runtime": [], "fixed": ["-Ctarget-feature=+avx2"]}
FIELDS = ["mode", "degree", "layout", "n", "round", "seed"]
RAW = FIELDS + ["op", "method", "ns", "count"]


def methods(layout):
    return SCALARS if layout == "prefix" else (*SCALARS, "avx2")


def cases():
    return product(MODES, DEGREES, LAYOUTS, SIZES)


def compile_lab(root):
    src = snapshot(root)
    binaries = {}
    # Run the portable feature detector before compiling or executing fixed-ISA code.
    for mode, opts in MODES.items():
        folder = root / mode
        folder.mkdir()
        core = library(folder, "core", src / "allocx-core" / "src", opts)
        for t in DEGREES:
            dest = folder / f"d{t}"
            variant(src / "allocx-btree" / "src", dest, t)
            with (dest / "map.rs").open("a") as f:
                f.write("\n" + (HERE / "lookup.rs").read_text())
            tree = library(folder, "btree", dest, core + opts)
            binary = root / f"{mode}{t}"
            subprocess.run(FLAGS + opts + [*core, *tree, "-L", folder,
                                           HERE / "search.rs", "-o", binary], check=True)
            subprocess.run([binary, "verify"], check=True)
            binaries[binary.name] = sha(binary)
    return binaries


def collect(root, out):
    rng = random.Random(SEEDS[0])
    jobs = list(cases())
    with (out / "raw.csv").open("x", newline="") as raw, (
            out / "shape.csv").open("x", newline="") as shape:
        writer = csv.writer(raw, lineterminator="\n")
        meta = csv.writer(shape, lineterminator="\n")
        writer.writerow(RAW)
        meta.writerow(FIELDS + ["hit_depth_sum", "gap_depth_sum"])
        for i in range(12):
            rng.shuffle(jobs)
            seed = SEEDS[i % 3]
            for mode, t, layout, n in jobs:
                fields = [mode, t, layout, n, i, seed]
                lines = subprocess.check_output(
                    [root / f"{mode}{t}", layout, str(n), str(seed), str(i)],
                    text=True).splitlines()
                for op, method, value, count in csv.reader(lines):
                    if (op, method) == ("shape", "depth"):
                        meta.writerow(fields + [value, count])
                    else:
                        writer.writerow(fields + [op, method, value, count])
            print("G2", i + 1, flush=True)


def summarize(out):
    expected = {(*job, i) for job in cases() for i in range(12)}
    seen = {}

    def key(r):
        i = int(r["round"])
        job = (r["mode"], int(r["degree"]), r["layout"], int(r["n"]), i)
        if job not in expected or int(r["seed"]) != SEEDS[i % 3]:
            raise ValueError(f"bad G2 case: {job}")
        return job

    for row in read(out / "shape.csv", FIELDS + ["hit_depth_sum", "gap_depth_sum"]):
        job = key(row)
        _, t, layout, n, i = job
        shape = int(row["hit_depth_sum"]), int(row["gap_depth_sum"])
        if (job in seen or shape[1] % n != 0 or not 0 <= shape[0] < shape[1] or
                seen.setdefault((t, layout, n, i % 3), shape) != shape):
            raise ValueError(f"depth mismatch: {job}")
        seen[job] = shape
    if expected.difference(seen):
        raise ValueError("missing G2 shapes")
    data = defaultdict(dict)
    for row in read(out / "raw.csv", RAW):
        mode, t, layout, n, i = key(row)
        op, name = row["op"], row["method"]
        ns, count = int(row["ns"]), int(row["count"])
        timings = data[mode, t, layout, n, op, name]
        if (op not in OPS or name not in methods(layout) or i in timings
                or ns <= 0 or count != ((32768 + n - 1) // n) * n):
            raise ValueError(f"invalid G2 measurement: {row}")
        timings[i] = ns / count
    with (out / "summary.csv").open("w", newline="") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow([*FIELDS[:4], "op", "method", "ns_per_key", "vs_S0", "lo", "hi", "wins"])
        for job in cases():
            for op, name in product(OPS, methods(job[2])):
                times, base = data[*job, op, name], data[*job, op, "S0"]
                if len(times) != 12:
                    raise ValueError(f"missing measurements: {job}, {op}, {name}")
                result = stats([times[i] / base[i] for i in range(12)])
                writer.writerow([*job, op, name, f"{median(times.values()):.6f}",
                                 *(f"{result[k]:.6f}" for k in ("ratio", "lo", "hi")),
                                 result["wins"]])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--cpu", type=int, help="Linux CPU, must support AVX2")
    action.add_argument("--summarize", action="store_true", help="no compilation or execution")
    args = parser.parse_args()
    if not args.summarize:
        if os.uname().machine != "x86_64" or args.cpu not in os.sched_getaffinity(0):
            parser.error("G2 requires an allowed x86_64 CPU")
        args.out.mkdir()
        os.sched_setaffinity(0, {args.cpu})
        with tempfile.TemporaryDirectory(prefix="allocx-search-") as d:
            root = Path(d)
            bins = compile_lab(root)
            metadata(args.out, bins, [])
            (args.out / "modes.json").write_text(json.dumps(MODES, sort_keys=True) + "\n")
            collect(root, args.out)
    summarize(args.out)


if __name__ == "__main__":
    main()

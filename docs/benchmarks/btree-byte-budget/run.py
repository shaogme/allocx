"""Generate a fresh, pinned B-tree lab. This never represents the full/all gate."""
import argparse
import csv
import json
import os
import random
import subprocess
import tempfile
from itertools import product
from pathlib import Path

from build import DEGREES, SELECT, build, metadata

SIZES = (32768, 33911)
HISTORIES = ("asc", "random")
CONTROLS = ("self", "repeat", "std")
GUARDS = ("low", "mid", "high", "scatter", "rotate", "contains",
          "empty", "one", "eight", "ends", "nth", "replace", "churn")
BASIC = ("build", "hit", "gap")
FIELDS = ("family", "n", "history", "degree", "pair", "seed", "batch", "order")
PROFILE = ("height", "leaves", "internal", "leaf_entries", "live", "peak", "iterator",
           "depth_sum", "splits", "borrows", "merges", "leaf", "branch", "b512", "b1024")
SEEDS = {
    "screen": (0x67312AF02FFD6149, 0x780F21AA10AE7791, 0x631DD10FBF541221),
    "confirm": (0x2F991EAB33497890, 0xD0A8F9C189107982, 0xAA2F055EE70112BC),
    "long": (0x912DA4153CE591B6, 0xC23D1D4A5A000003, 0x5B77806AC07A2221),
}


def invoke(binary, args, guards=False):
    env = os.environ.copy()
    env.pop("LAB_GUARDS", None)
    if guards:
        env["LAB_GUARDS"] = "1"
    result = subprocess.check_output([binary, *map(str, args)], text=True, env=env)
    return [int(v) for v in result.strip().split(",")]


def verify(root, out, degrees):
    with (out / "verify.txt").open("x") as f:
        for t in degrees:
            subprocess.run([root / f"audit{t}", "verify"], stdout=f, check=True)
            print("verified", t, flush=True)


def audit(root, out, phase, selection, sizes, histories):
    with (out / f"{phase}-profile.csv").open("x", newline="") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow([*FIELDS[:4], "seed", *PROFILE])
        for family, degrees in selection.items():
            for n, history, t, seed in product(sizes, histories, degrees, SEEDS[phase]):
                values = invoke(root / f"audit{t}", [family, n, seed, history, 1])
                if len(values) != len(PROFILE):
                    raise ValueError("invalid profile")
                writer.writerow([family, n, history, t, seed, *values])


def cases(selection, sizes, histories, controls):
    for family, degrees in selection.items():
        for n, history in product(sizes, histories):
            for t in (CONTROLS if controls else degrees):
                if t != 8:
                    yield family, n, history, t


def sample(root, out, phase, selection, sizes, histories, batch, rounds):
    guards = phase != "screen"
    names = (*BASIC, *(GUARDS if guards else ()), "delete")
    rng = random.Random(SEEDS[phase][0])
    with (out / f"{phase}.csv").open("x", newline="") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow([*FIELDS, *(p + k for p in ("base_", "test_") for k in names)])
        # Complete same-code and independently recompiled A/A before varying degree.
        for controls in (True, False):
            jobs = list(cases(selection, sizes, histories, controls))
            for i in range(rounds):
                rng.shuffle(jobs)
                seed = SEEDS[phase][i % 3]
                for family, n, history, t in jobs:
                    test = 8 if t == "self" else t
                    args = [family, n, seed, history, batch]
                    ab = i % 2 == 0
                    a, b = [invoke(root / f"time{v}", args, guards)
                            for v in ((8, test) if ab else (test, 8))]
                    if not ab:
                        a, b = b, a
                    if len(a) != len(names) or len(b) != len(names) or min(a + b) <= 0:
                        raise ValueError("invalid measurement")
                    writer.writerow([family, n, history, t, i, seed, batch,
                                     "AB" if ab else "BA", *a, *b])
                print(phase, "controls" if controls else "degree", i + 1, flush=True)
                f.flush()


def collect(root, out, phase, selection, batch, smoke=False):
    sizes = (1024,) if smoke else SIZES
    histories = ("random",) if smoke else HISTORIES
    audit(root, out, phase, selection, sizes, histories)
    sample(root, out, phase, selection, sizes, histories, batch, 2 if smoke else 12)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path, help="new output directory; must not exist")
    parser.add_argument("--cpu", type=int, required=True)
    parser.add_argument("--target", action="append", default=[], help="extra compile-only target")
    parser.add_argument("--smoke", action="store_true", help="G0 and a small non-scoring matrix")
    args = parser.parse_args()
    if args.cpu not in os.sched_getaffinity(0):
        parser.error("CPU outside the allowed set")
    args.out.mkdir()
    with tempfile.TemporaryDirectory(prefix="allocx-node-") as tmp:
        root = Path(tmp)
        degrees = [2, 8, 21] if args.smoke else [*DEGREES, 128]
        bins = build(root, degrees, args.target)
        os.sched_setaffinity(0, {args.cpu})
        metadata(args.out, bins, args.target)
        verify(root, args.out, degrees)
        if args.smoke:
            collect(root, args.out, "screen", {"s": (8, 21), "b": (8, 2)}, 1, True)
            return
        experiment(root, args.out)


def experiment(root, out):
    from score import choose, noisy, summarize
    collect(root, out, "screen", SELECT, 1)
    summary = summarize(out, "screen", SELECT)
    selected = choose(summary)
    (out / "selection.json").write_text(json.dumps(selected, sort_keys=True) + "\n")
    if selected:
        collect(root, out, "confirm", selected, 2)
        summary = summarize(out, "confirm", selected)
        if noisy(summary):
            collect(root, out, "long", selected, 6)
            summarize(out, "long", selected)


if __name__ == "__main__":
    main()

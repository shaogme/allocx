#!/usr/bin/env python3
"""Reproducible Linux x86-64 controls for the opt-in diagnostic producers."""
import argparse
import datetime
import json
import random
import shutil
import statistics
import subprocess
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
PROBE = ROOT / "scripts/inspect-probe.rs"
MODES = ("base", "plain", "export", "events")


def run(command, **kwargs):
    return subprocess.run(command, check=True, **kwargs)


def build(directory, base):
    archive = directory / "snapshot.tar"
    source = directory / "snapshot"
    if source.exists():
        raise SystemExit("Choose a new directory for a fresh base snapshot.")
    source.mkdir()
    run(["git", "archive", "-o", archive, base], cwd=ROOT)
    run(["tar", "-xf", archive, "-C", source])
    for mode in MODES:
        project = directory / mode
        project.mkdir()
        shutil.copyfile(PROBE, project / "main.rs")
        path = (source if mode == "base" else ROOT) / "crates/allocx"
        features = ["bootstrap", "buddy", "slab", "thread-cache", "blocking-mutex", "hash"]
        export = mode in ("export", "events")
        if export:
            features.append("inspect-ext")
        if mode == "events":
            features.append("diagnostic-events")
        (project / "Cargo.toml").write_text(f'''[package]
name="inspect-probe"
version="0.0.0"
edition="2024"
[workspace]
[features]
default={json.dumps(["export"] if export else [])}
export=[]
[[bin]]
name="inspect-probe"
path="main.rs"
[dependencies]
allocx={{path={json.dumps(str(path))},features={json.dumps(features)}}}
''')
        target = project / "target"
        run(["cargo", "build", "--offline", "--release", "--target-dir", target], cwd=project)
        shutil.copyfile(target / "release/inspect-probe", project / "probe")
        (project / "probe").chmod(0o755)


def read(directory, mode, case, ms, threads):
    return subprocess.check_output([directory / mode / "probe", case, str(ms), str(threads)], text=True, timeout=10 + ms / 1000)


def interval(pairs, column):
    ratios = [b[column] / a[column] for a, b in pairs]
    rng = random.Random(1234)
    samples = sorted(statistics.median(rng.choices(ratios, k=len(ratios))) for _ in range(4000))
    return [round(n, 4) for n in (statistics.median(ratios), samples[99], samples[3900])]


def compare(directory, args, label, n, first, second, ms):
    def measure(ident):
        mode, case = ident
        ns, p99, cnt, elapsed = read(directory, mode, case, ms, n).split()
        assert int(elapsed) >= ms * 1_000_000
        return [float(ns), int(p99), int(cnt), int(elapsed)]

    def pairs(left, right, count):
        return [[measure(left), measure(right)] if i % 2 == 0 else
                [measure(right), measure(left)][::-1] for i in range(count)]

    aa = pairs(first, first, args.control)
    ci = interval(aa, 0)
    valid = ci[1] >= 0.97 and ci[2] <= 1.03
    data = {"label": label, "threads": n, "ms": ms, "left": first, "right": second,
            "aa": aa, "control": ci, "valid": valid}
    if not valid and ms == args.ms:
        data["repeat_ms"] = ms * 2
    else:
        ab = pairs(first, second, args.pairs)
        data.update(ab=ab, ratio=interval(ab, 0), tail=interval(ab, 1),
                    ns=[round(statistics.median(pair[j][0] for pair in ab), 2) for j in range(2)])
    with (directory / "results.jsonl").open("a") as output:
        print(json.dumps(data), file=output)
    print(datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
          label, n, ms, ci, data.get("ns"), data.get("ratio"), data.get("tail"), flush=True)
    if "repeat_ms" in data:
        compare(directory, args, label, n, first, second, ms * 2)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("phase", choices=["build", "local", "locks", "capture", "all"])
    p.add_argument("directory", type=Path)
    p.add_argument("--base", default="b48de53")
    p.add_argument("--pairs", type=int, default=30)
    p.add_argument("--control", type=int, default=12)
    p.add_argument("--ms", type=int, default=50)
    p.add_argument("--threads", type=int, nargs="+", default=[1, 2, 8, 16])
    args = p.parse_args()
    directory = args.directory.resolve()
    directory.mkdir(exist_ok=True, parents=True)
    if args.phase == "build":
        build(directory, args.base)
        return
    for mode in MODES:
        print(mode, read(directory, mode, "sizes", 0, 0), end="", flush=True)
    if args.phase in ("local", "all"):
        for case in ("buddy", "slab", "arena", "hash"):
            for left, right in zip(MODES, MODES[1:]):
                compare(directory, args, case + "-" + right, 0, (left, case), (right, case), args.ms)
    if args.phase in ("capture", "all"):
        for case in ("empty", "cheap", "denied", "deep"):
            compare(directory, args, case, 0, ("export", "capture"), ("export", case), args.ms)
    if args.phase in ("locks", "all"):
        for n in args.threads:
            for case in ("lifo", "fifo", "cache"):
                compare(directory, args, case, n, ("export", case), ("export", "p" + case), args.ms)


if __name__ == "__main__":
    main()

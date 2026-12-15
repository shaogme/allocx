#!/usr/bin/env python3
"""Build isolated hash drivers, freeze a trace, and compare allocx to std and a baseline."""

import argparse
import json
import os
import subprocess
import sys
import tempfile
from collections import defaultdict
from pathlib import Path
from statistics import median

from hash_bench import machine as m
from hash_bench import report as stats
from hash_bench import validate as v


def parse():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--backend", choices=m.FEATURES, default="swiss")
    p.add_argument("--working-set", choices=("small", "full"), default="small")
    p.add_argument("--part", choices=("core", "layout", "api", "maintenance", "all"), default="core")
    p.add_argument("--baseline-commit", help="revision to compile with the candidate driver")
    p.add_argument("--seed", default="1,2,3", help="comma-separated distinct u64 seeds")
    p.add_argument("--cpu", type=int, default=min(os.sched_getaffinity(0)))
    p.add_argument("--plan", type=Path, help="validate and replay an earlier plan.json")
    p.add_argument("--items", type=int, help="custom power-of-two reference N (ungraded)")
    p.add_argument("--batch-ms", type=int, help="minimum effective milliseconds on each side")
    p.add_argument("--cycles", type=int, help="A/A pairs per seed per order (A/X runs twice as many)")
    p.add_argument("--quick", action="store_true", help="smoke only, no graded results")
    p.add_argument("--verify-only", action="store_true", help="run preflight and non-timing lanes only")
    p.add_argument("--llc-bytes", type=int, help="explicit LLC when sysfs is unavailable")
    p.add_argument("--memory-bytes", type=int, help="lower the process memory planning limit")
    p.add_argument("--lock", type=Path, default=os.environ.get("BENCH_LOCK", "/tmp/allocx-heavy.lock"))
    p.add_argument("--output-dir", type=Path, required=True, help="fresh directory, never overwritten")
    p.add_argument("--no-update-doc", action="store_true", help="compatibility flag; never edits checkout")
    args = p.parse_args()
    if args.cpu not in os.sched_getaffinity(0):
        p.error("CPU not in allowed affinity")
    args.seeds = [int(x, 0) for x in args.seed.split(",")]
    if (len(set(args.seeds)) != len(args.seeds) or not 1 <= len(args.seeds) <= 8
            or any(not 0 <= n < 2**64 for n in args.seeds)):
        p.error("supply 1 to 8 distinct u64 seeds")
    args.seed = ",".join(map(str, args.seeds))
    if args.items is not None and not (32 <= args.items <= 2**28 and args.items.bit_count() == 1):
        p.error("items must be a power of two from 32 to 2^28")
    if args.working_set == "full" and (args.items or args.quick or args.part not in ("core", "all")):
        p.error("full requires core/all, measured size, no quick")
    for n in (args.memory_bytes, args.llc_bytes, args.batch_ms, args.cycles):
        if n is not None and n <= 0:
            p.error("limits must be positive")
    args.cycles = args.cycles or (1 if args.quick else 2)
    args.batch_ms = args.batch_ms or (1 if args.quick else 50 if args.working_set == "full" else 5)
    if args.cycles > 8 or args.batch_ms > 1000:
        p.error("maximum 8 cycles and 1000 ms per side")
    args.output_dir = args.output_dir.resolve()
    args.output_dir.mkdir(parents=True, exist_ok=False)
    args.target = Path(os.environ.get("CARGO_TARGET_DIR", m.ROOT / "target")).resolve() / "hash-suite"
    args.target.mkdir(parents=True, exist_ok=True)
    args.builds = {}
    args.host = m.machine(args.cpu)
    args.llc = args.llc_bytes or args.host["llc"]
    args.baseline = m.rev(args.baseline_commit) if args.baseline_commit else None
    args.revision = m.rev("HEAD")
    args.collect = args.part in ("all", "api")
    args.maintenance = args.part in ("all", "maintenance")
    args.core = args.part in ("all", "core")
    args.legacy_count = 256 if args.quick else 20000
    return args


def build(args, temp):
    sources = {"candidate": m.implementation(m.ROOT)}
    roots = {"candidate": m.ROOT}
    if args.baseline:
        roots["baseline"] = temp / "baseline"
        sources["baseline"] = m.archive(roots["baseline"], args.baseline)
    args.bin_dir = temp / "bin"
    args.bin_dir.mkdir()
    programs = {}
    for variant, root in roots.items():
        modes = ["timing", "profile"]
        if args.collect:
            modes.append("collect")
        if args.maintenance:
            modes.extend(["replay", "rehash"])
        programs[variant] = {mode: m.program(args, root, variant, mode) for mode in modes}
    return programs, sources


def sizing(args, programs):
    full = args.working_set == "full"
    if full and not args.llc:
        raise ValueError("LLC unknown: supply --llc-bytes; refusing to downgrade full")
    args.size = args.items or (1024 if args.quick else 16384)
    if args.plan:
        args.frozen = json.loads(args.plan.read_text())
        args.size = int(args.frozen["size"])
        v.require(32 <= args.size <= 2**28 and args.size.bit_count() == 1, "unsafe replay scale")
        v.require(not args.items or args.items == args.size, "conflicting replay scale")
    limits = [v for v in (m.memory_limit(), args.memory_bytes) if v is not None]
    if full and not limits:
        raise ValueError("unknown memory limit; specify --memory-bytes")
    while True:
        # One live seed at a time. Allow 4 key vectors, growth, profile and sorting scratch.
        if limits and args.size * 256 > min(limits):
            raise ValueError(f"N={args.size} exceeds conservative memory headroom; no smaller fallback")
        if not full:
            return
        expected = [{"id": name, "n": str(n), "seed": str(args.seeds[0])}
                    for name, (n, _) in v.manifest("core", args.backend, args.size).items() if ".Hit." in name]
        minima = []
        for variant, programs_for_side in programs.items():
            rows = m.execute(args, programs_for_side["profile"], f"{variant}-size-{args.size}",
                             "sizing", args.size, args.seeds[0], "core", 0, 1)
            minima.append(v.space(rows, expected, sizing=True))
        if min(minima) >= args.llc * 4:
            return
        if args.plan or args.size >= 2**28:
            raise ValueError("frozen N cannot cover 4×LLC on both sides")
        args.size *= 2


def freeze(args, programs, source, driver):
    sizing(args, programs)
    verified = []
    if args.part != "maintenance":
        for variant, progs in programs.items():
            found = m.execute(args, progs["timing"], variant + "-verify",
                              "verify", args.size, args.seed, args.part, 0, args.cycles)
            if args.collect:
                found.extend(m.execute(args, progs["collect"], variant + "-collect-verify",
                                       "verify", args.size, args.seed, "collect", 0, args.cycles))
            v.check_plan(found, args)
            if verified and verified != found:
                raise ValueError("baseline and candidate returned different traces or results")
            verified = found
    plan = dict(format=1, backend=args.backend, part=args.part, size=args.size,
                cycles_per_order="AA and XX cycles; AX twice as many, both orders",
                seeds_maintenance=[1, 2, 3] if args.maintenance else [],
                custom_size=bool(args.items), working_set=args.working_set, seeds=args.seeds,
                driver=driver, cells=verified, cycles=args.cycles, floor_ms=args.batch_ms, quick=args.quick,
                legacy_rounds=args.legacy_count, layout="u64/u64 or u64/() in core",
                builder="controlled permutation; random case clones a process-local RandomState",
                operation="pre-reserve and fill; Reserve/Grow build through drop; Churn delete/insert/hit/miss",
                host=args.host, llc_bytes=args.llc, production=source, revision=args.revision, baseline=args.baseline, binaries=args.builds)
    if args.plan:
        # Source/binaries may change across a regression campaign. All inputs, semantics,
        # compiler and machine must match, and each build still passes feature validation.
        for key in set(plan) - {"production", "revision", "baseline", "binaries"}:
            v.require(plan[key] == args.frozen.get(key), f"plan mismatch: {key}")
    m.save(args.output_dir / "plan.json", plan)
    return verified


def space_summary(rows):
    groups = defaultdict(lambda: defaultdict(list))
    for r in rows:
        groups[r["id"]][r["side"]].append(r)
    data = {}
    for name, sides in groups.items():
        data[name] = {}
        for side, raw in sides.items():
            entry = {k: median(int(r[k]) for r in raw) for k in
                     ("initial", "initial_peak", "live", "peak", "calls", "releases", "clear_live", "maximum")}
            entry["bytes_per_item"] = entry["live"] / int(raw[0]["n"])
            data[name][side] = entry
    return data


def aggregate(rows, keys, fields):
    groups = defaultdict(list)
    for row in rows:
        groups[".".join(row[k] for k in keys)].append(row)
    return {name: {k: median(int(row[k]) for row in group) for k in fields} for name, group in groups.items()}


def observe(args, progs, variant, core):
    obs = {}
    if args.core:
        rows = m.execute(args, progs["profile"], variant + "-space", "space", args.size, args.seed, "core", 0, 1)
        minimum = v.space(rows, core)
        if args.working_set == "full" and minimum < 4 * args.llc:
            raise ValueError("final bytes below 4×LLC; refusing full")
        obs["space"] = space_summary(rows)
        probes = m.execute(args, progs["profile"], variant + "-structure",
                           "structure", args.size, args.seed, "core", 0, 1)
        v.diagnostics(probes, core)
        obs["probes"] = len(probes)
        obs["probe_data"] = aggregate(probes, ("kind", "n", "stage", "op"),
                                      ("deleted", "spills", "longest", "p99group", "p99eq", "scans", "slots_scanned"))
    if args.core or args.maintenance:
        failures = m.execute(args, progs["profile"], variant + "-failure", "failure")
        obs["failures"] = v.failures(failures)
    if args.maintenance:
        # Historical executables intentionally carry diagnostics + model/budget wrappers.
        # Keep their own backend labels and audit tracks, not a timing baseline.
        obs["rehash"] = v.rehash(m.execute(args, progs["rehash"], variant + "-rehash", "audit"))
        replay = {}
        for key in ("reserve", "equal", "growth", "growth-equal"):
            raw = m.execute(args, progs["replay"], variant + "-" + key, args.legacy_count,
                            key, "audit", "16384,65536", "swiss,c975,c95")
            for name, values in v.replay(raw, key, args.legacy_count).items():
                replay[key + "." + name] = values
        obs["replay"] = replay
    return obs


def run_timing(args, programs, frozen, observations):
    order = stats.ORDER if args.baseline else ("candidate",)
    floor = args.batch_ms * 1_000_000
    attempts = 1 if args.quick else 2
    for attempt in range(attempts):
        runs = []
        with m.window(args, True):
            for index, variant in enumerate(order):
                rows = m.execute(args, programs[variant]["timing"], f"time-{attempt}-{index}-{variant}",
                                 "timing", args.size, args.seed, args.part, floor, args.cycles)
                if args.collect:
                    rows.extend(m.execute(args, programs[variant]["collect"],
                                          f"collect-{attempt}-{index}-{variant}", "timing",
                                          args.size, args.seed, "collect", floor, args.cycles))
                runs.append(v.timing(rows, frozen, args.cycles, floor))
            if attempt == 0 and args.core:
                core = [r for r in frozen if r["id"].startswith("core.")]
                for variant, progs in programs.items():
                    space_file = args.output_dir / (variant + "-space.csv")
                    tail = m.execute(args, progs["timing"], variant + "-tail",
                                     "tail", args.size, args.seed, space_file, 0, 1)
                    v.diagnostics(tail, core, space=m.rows(space_file))
                    observations[variant]["tails"] = len(tail)
                    observations[variant]["tail_data"] = aggregate(tail, ("kind", "n", "op", "side"),
                                                                    ("p50", "p95", "p99", "p999", "max"))
        with m.window(args, False):
            scores = stats.summarize(runs, order)
            m.save(args.output_dir / f"attempt-{attempt}.json", dict(floor_ns=floor, timing=scores))
        if not stats.noisy(scores):
            break
        floor *= 2
    return scores, attempt


def screen(args, scores):
    if (not scores or args.quick or args.working_set != "full" or args.part != "all" or not args.baseline
            or len(args.seeds) * args.cycles < 6 or args.batch_ms < 50 or args.items):
        return "not-applicable"
    if set(scores) != set(v.manifest("all", args.backend, args.size)):
        return "unresolved"
    core = [r for k, r in scores.items() if k.startswith("core.")]
    if len(core) != 26 or any(not row["change_usable"] for row in core):
        return "unresolved"
    if any(r["state"] == "slow" for r in core):
        return "slow"
    return "pass" if all(r["state"] == "pass" for r in core) else "unresolved"


def run(args, temp):
    start = m.now()
    driver = m.driver()
    with m.window(args, False):
        programs, sources = build(args, temp)
        frozen = freeze(args, programs, sources, driver)
        core = [r for r in frozen if r["id"].startswith("core.")]
        observations = {variant: observe(args, progs, variant, core) for variant, progs in programs.items()}
    scores, selected = {}, None
    if not args.verify_only and frozen:
        scores, selected = run_timing(args, programs, frozen, observations)
    v.require(sources["candidate"] == m.implementation(m.ROOT) and driver == m.driver()
              and args.revision == m.rev("HEAD"), "sources changed during the run")
    hashes = {p.name: m.digest(p.read_bytes()) for p in args.output_dir.iterdir() if p.is_file()}
    report = dict(backend=args.backend, part=args.part, size=args.size, host=args.host,
                  revision=args.revision, baseline=args.baseline, source=sources, driver=driver,
                  hash_files=hashes, plan_hash=hashes["plan.json"], working_set=args.working_set,
                  screen=screen(args, scores), selected_attempt=selected, start=start, end=m.now(),
                  timing=scores, counts=stats.counts(scores), observations=observations,
                  llc_bytes=args.llc, llc_source="explicit" if args.llc_bytes else "sysfs",
                  unsupported=["32 B, 256 B and borrowed string keys"] if args.backend == "chained" else [])
    m.save(args.output_dir / "summary.json", report)
    (args.output_dir / "report.md").write_text(stats.md(report))
    print(json.dumps(report["counts"], sort_keys=True), "core screen:", report["screen"])


if __name__ == "__main__":
    try:
        options = parse()
        with tempfile.TemporaryDirectory(dir=options.target, prefix="hash-suite-") as d:
            run(options, Path(d))
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError, RuntimeError) as error:
        print(f"hash benchmark stopped: {error}", file=sys.stderr)
        sys.exit(2)

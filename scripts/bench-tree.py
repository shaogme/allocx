#!/usr/bin/env python3
"""Preflight and measure one allocx tree workload against std and a source baseline."""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import math
import os
import random
import re
import shlex
import shutil
import statistics
import subprocess
import sys
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
BTREE_PLAN = ROOT / "docs/plans/btree-crate.md"
BPLUS_PLAN = ROOT / "docs/plans/bplus-tree-crate.md"
RUN_ORDER = ("baseline", "candidate", "candidate", "baseline", "baseline", "candidate")
PAIRS = ((0, 1), (3, 2), (4, 5))
BOOTSTRAP_RESAMPLES = 10_000
DEFAULT_SEED = 0x4A6F792120261209
GATE = 1.05
TREE_LOOKUP_ITEMS = 4_096
BENCHMARK_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    "crates/allocx/Cargo.toml",
    "crates/allocx/benches/collections.rs",
    "scripts/bench-tree.py",
)
BENCHMARK_SOURCE_DIR = "crates/allocx/benches/collections"
WORKSET_FAMILIES = {
    "standard-map",
    "standard-set",
    "costly-ord-map",
    "layout-map-k4-v4",
    "layout-map-k4-v32",
    "layout-map-k32-v4",
    "layout-map-k32-v32",
    "layout-set-k4",
    "layout-set-k32",
}
WORKLOAD_COUNTS = {"standard": 69, "layout": 70}
WORKLOAD_SUBCOUNTS = {
    "base": 18,
    "wide-key-value": 14,
    "costly-ord": 14,
    "api": 23,
    "layout-map": 56,
    "layout-set": 14,
}


@dataclass(frozen=True)
class Sample:
    index: int
    std_ns: float
    allocx_ns: float


@dataclass
class Run:
    metadata: dict[str, str]
    samples: dict[str, list[Sample]]
    workset_profiles: dict[str, dict[str, int]]


@dataclass(frozen=True)
class WorkloadSummary:
    group: str
    workload: str
    samples: int
    std_median_ns: float
    std_mad_ns: float
    allocx_median_ns: float
    allocx_mad_ns: float
    allocx_over_std: float
    interval_low: float
    interval_high: float
    status: str
    baseline_allocx_over_std: float | None = None
    candidate_over_baseline: float | None = None
    change_interval_low: float | None = None
    change_interval_high: float | None = None


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Preflight and run unified B-tree or B+ workloads against std."
    )
    parser.add_argument("--tree", choices=("btree", "bplus"), required=True)
    parser.add_argument("--working-set", choices=("small", "full"), default="small")
    parser.add_argument("--part", choices=("standard", "layout", "all"), default="all")
    parser.add_argument("--items", type=positive_integer, help="fix one item count for every family")
    parser.add_argument("--llc-bytes", type=positive_integer)
    parser.add_argument("--cpu", type=nonnegative_integer, help="CPU id; defaults to the first allowed CPU")
    parser.add_argument("--seed", type=parse_integer, default=DEFAULT_SEED)
    parser.add_argument("--samples", type=positive_integer)
    parser.add_argument("--baseline-commit", required=True)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--plan", type=Path)
    parser.add_argument("--no-update-doc", action="store_true")
    args = parser.parse_args()
    if args.samples is not None and args.samples < 10:
        parser.error("--samples must be at least 10")
    if args.items is not None and args.items > (2**32 - 1 - 8_192) // 2:
        parser.error("--items exceeds the safe u32 key and miss range")
    return args


def positive_integer(value: str) -> int:
    try:
        parsed = int(value, 0)
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"invalid positive integer: {value}") from error
    if parsed <= 0:
        raise argparse.ArgumentTypeError("value must be positive")
    return parsed


def nonnegative_integer(value: str) -> int:
    try:
        parsed = int(value, 0)
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"invalid integer: {value}") from error
    if parsed < 0:
        raise argparse.ArgumentTypeError("value must be non-negative")
    return parsed


def parse_integer(value: str) -> int:
    try:
        result = int(value, 0)
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"invalid integer: {value}") from error
    if not 0 <= result <= (1 << 64) - 1:
        raise argparse.ArgumentTypeError("seed must fit in u64")
    return result


def command(arguments: list[str], *, cwd: Path = ROOT, check: bool = True) -> str:
    result = subprocess.run(arguments, cwd=cwd, text=True, capture_output=True, check=False)
    if check and result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {shlex.join(arguments)}\n"
            f"{result.stderr.strip()}"
        )
    return result.stdout.strip()


def source_fingerprint(root: Path) -> str:
    digest = hashlib.sha256()
    paths = sorted(path for path in root.rglob("*.rs") if ".git" not in path.parts and "target" not in path.parts)
    for path in paths:
        update_digest(digest, path.relative_to(root).as_posix(), path.read_bytes())
    return digest.hexdigest()


def benchmark_fingerprint(root: Path) -> str:
    digest = hashlib.sha256()
    paths = [root / relative for relative in BENCHMARK_FILES]
    paths.extend(sorted((root / BENCHMARK_SOURCE_DIR).rglob("*.rs")))
    for path in sorted(paths):
        update_digest(digest, path.relative_to(root).as_posix(), path.read_bytes())
    return digest.hexdigest()


def measurement_fingerprint(
    source_hash: str,
    benchmark_hash: str,
    baseline_commit: str,
    args: argparse.Namespace,
    cpu: int,
    profiles: dict[str, dict[str, int]],
    environment: dict[str, str],
) -> str:
    configuration = {
        "tree": args.tree,
        "working_set": args.working_set,
        "part": args.part,
        "llc_bytes": next(iter(profiles.values()))["llc_bytes"],
        "items": {family: profile["items"] for family, profile in sorted(profiles.items())},
        "seed": args.seed,
        "cpu": cpu,
        "samples": args.samples,
        "environment": {
            key: environment.get(key)
            for key in (
                "rustc",
                "cargo",
                "target",
                "os_kernel",
                "cpu",
                "affinity",
                "allocator",
                "optimization",
                "last_level_cache_bytes",
            )
        },
    }
    digest = hashlib.sha256()
    digest.update(source_hash.encode())
    digest.update(benchmark_hash.encode())
    digest.update(baseline_commit.encode())
    digest.update(json.dumps(configuration, sort_keys=True, separators=(",", ":")).encode())
    return digest.hexdigest()


def update_digest(digest: object, name: str, content: bytes) -> None:
    encoded = name.encode()
    digest.update(len(encoded).to_bytes(8, "little"))
    digest.update(encoded)
    digest.update(len(content).to_bytes(8, "little"))
    digest.update(content)


def resolve_commit(commit: str) -> str:
    return command(["git", "rev-parse", "--verify", f"{commit}^{{commit}}"])


def choose_cpu(requested: int | None) -> int:
    if not hasattr(os, "sched_getaffinity"):
        raise RuntimeError("CPU affinity discovery requires Linux sched_getaffinity")
    allowed = os.sched_getaffinity(0)
    if not allowed:
        raise RuntimeError("the current process has no available CPU affinity")
    cpu = min(allowed) if requested is None else requested
    if cpu not in allowed:
        raise RuntimeError(f"CPU {cpu} is outside the current allowed affinity {sorted(allowed)}")
    if shutil.which("taskset") is None:
        raise RuntimeError("taskset is required to pin the benchmark process")
    return cpu


def default_output_dir() -> Path:
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    return Path(os.environ.get("TMPDIR", "/tmp")) / f"allocx-tree-{stamp}"


def benchmark_arguments(args: argparse.Namespace, cpu: int) -> list[str]:
    arguments = [
        "--suites",
        args.tree,
        "--working-set",
        args.working_set,
        "--part",
        args.part,
        "--samples",
        str(args.samples or 10),
        "--seed",
        f"{args.seed:#x}",
    ]
    if args.llc_bytes is not None:
        arguments.extend(("--llc-bytes", str(args.llc_bytes)))
    if args.items is not None:
        arguments.extend(("--items", str(args.items)))
    return arguments


def run_process(
    arguments: list[str],
    *,
    cwd: Path,
    target_dir: Path,
    cpu: int,
    stdout_path: Path,
    stderr_path: Path,
) -> None:
    taskset = shutil.which("taskset")
    if taskset is None:
        raise RuntimeError("taskset is required to pin the benchmark process")
    target_dir.mkdir(parents=True, exist_ok=True)
    run_command = [
        taskset,
        "-c",
        str(cpu),
        "cargo",
        "bench",
        "--target-dir",
        str(target_dir),
        "-p",
        "allocx",
        "--bench",
        "collections",
        "--features",
        "benchmark-collections",
        "--",
        *arguments,
    ]
    print(f"$ {shlex.join(run_command)}", flush=True)
    with stdout_path.open("w", encoding="utf-8") as stdout, stderr_path.open(
        "w", encoding="utf-8"
    ) as stderr:
        result = subprocess.run(run_command, cwd=cwd, stdout=stdout, stderr=stderr, check=False)
    if result.returncode != 0:
        raise RuntimeError(
            f"benchmark command failed with exit code {result.returncode}; "
            f"see {stderr_path} and {stdout_path}"
        )


def read_metadata(path: Path) -> tuple[dict[str, str], dict[str, dict[str, int]]]:
    metadata: dict[str, str] = {}
    profiles: dict[str, dict[str, int]] = {}
    with path.open(encoding="utf-8", newline="") as source:
        for row in csv.reader(source):
            if not row:
                continue
            if row[0] == "meta" and len(row) >= 3:
                metadata[row[1]] = ",".join(row[2:])
            elif row[0] == "workset-profile":
                if len(row) != 9:
                    raise ValueError(f"malformed workset profile in {path}: {row!r}")
                family = row[1]
                if family in profiles:
                    raise ValueError(f"duplicate workset profile {family} in {path}")
                profiles[family] = {
                    "items": int(row[2]),
                    "std_tree_bytes": int(row[3]),
                    "allocx_tree_bytes": int(row[4]),
                    "input_buffer_bytes": int(row[5]),
                    "working_set_bytes": int(row[6]),
                    "llc_bytes": int(row[7]),
                    "target_bytes": int(row[8]),
                }
    return metadata, profiles


def validate_preflight(
    path: Path,
    args: argparse.Namespace,
    expected_cpu: int,
) -> tuple[dict[str, str], dict[str, dict[str, int]]]:
    metadata, profiles = read_metadata(path)
    required = {
        "tree",
        "custom_items",
        "working_set",
        "llc_bytes",
        "target_bytes",
        "seed",
        "affinity",
        "gate",
    }
    missing = required.difference(metadata)
    if missing:
        raise ValueError(f"preflight {path} is missing metadata: {', '.join(sorted(missing))}")
    if metadata["working_set"] != args.working_set:
        raise ValueError(f"unexpected working-set mode in {path}")
    if metadata["tree"] != args.tree:
        raise ValueError(f"preflight {path} selected the wrong allocx tree")
    if metadata.get("benchmark_diagnostics") != "disabled":
        raise ValueError(f"preflight {path} must disable benchmark diagnostics")
    if int(metadata["seed"], 0) != args.seed:
        raise ValueError(f"unexpected seed in {path}")
    if metadata["affinity"] != str(expected_cpu):
        raise ValueError(f"preflight {path} ran with unexpected affinity {metadata['affinity']}")
    llc_bytes = int(metadata["llc_bytes"])
    if args.llc_bytes is not None and llc_bytes != args.llc_bytes:
        raise ValueError(f"preflight {path} used an unexpected LLC byte count")
    target_bytes = llc_bytes // 2 if args.working_set == "small" else llc_bytes * 4
    if int(metadata["target_bytes"]) != target_bytes:
        raise ValueError(f"preflight {path} used an unexpected working-set target")
    if set(profiles) != WORKSET_FAMILIES:
        raise ValueError(f"preflight {path} does not cover every workload family")
    for family, profile in profiles.items():
        if profile["llc_bytes"] != llc_bytes or profile["target_bytes"] != target_bytes:
            raise ValueError(f"profile {family} in {path} does not match the run target")
        if args.working_set == "small":
            if profile["working_set_bytes"] > target_bytes:
                raise ValueError(f"small workset profile {family} exceeded 50% LLC")
        elif min(profile["std_tree_bytes"], profile["allocx_tree_bytes"]) < target_bytes:
            raise ValueError(f"full workset profile {family} did not reach 4x LLC")
    if args.working_set == "small":
        expected_gate = "not-applicable"
    elif args.part != "all":
        expected_gate = "exploratory-partial-run"
    elif metadata["custom_items"] == "true":
        expected_gate = "exploratory-custom-items-run"
    elif metadata["custom_items"] == "false":
        expected_gate = "eligible-only-after-all-workloads"
    else:
        raise ValueError(f"preflight {path} has invalid custom_items metadata")
    if metadata["gate"] != expected_gate:
        raise ValueError(f"preflight {path} has unexpected gate classification")
    return metadata, profiles


def prepare_worktree(output_dir: Path, baseline_commit: str) -> Path:
    baseline_root = output_dir / "baseline-worktree"
    if baseline_root.exists():
        raise RuntimeError(f"baseline worktree path already exists: {baseline_root}")
    command(["git", "worktree", "add", "--detach", str(baseline_root), baseline_commit])
    sync_benchmark_sources(baseline_root)
    return baseline_root


def sync_benchmark_sources(root: Path) -> None:
    benchmark_source_root = root / BENCHMARK_SOURCE_DIR
    if benchmark_source_root.exists():
        for stale_source in benchmark_source_root.rglob("*.rs"):
            stale_source.unlink()
    paths = [ROOT / relative for relative in BENCHMARK_FILES]
    paths.extend(sorted((ROOT / BENCHMARK_SOURCE_DIR).rglob("*.rs")))
    for source in paths:
        relative = source.relative_to(ROOT)
        destination = root / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


def create_preflight(
    *,
    root: Path,
    variant: str,
    args: argparse.Namespace,
    cpu: int,
    output_dir: Path,
    seed_plan: Path | None = None,
) -> tuple[Path, dict[str, str], dict[str, dict[str, int]]]:
    plan_path = output_dir / f"{variant}-workset.plan"
    log_path = output_dir / f"preflight-{variant}.log"
    stderr_path = output_dir / f"preflight-{variant}.stderr"
    arguments = benchmark_arguments(args, cpu)
    arguments.extend(("--plan-only", "--write-plan", str(plan_path)))
    if seed_plan is not None:
        arguments.extend(("--items-plan", str(seed_plan)))
        arguments = remove_option(arguments, "--items")
    run_process(
        arguments,
        cwd=root,
        target_dir=output_dir / "target" / f"preflight-{variant}",
        cpu=cpu,
        stdout_path=log_path,
        stderr_path=stderr_path,
    )
    metadata, profiles = validate_preflight(log_path, args, cpu)
    return plan_path, metadata, profiles


def frozen_run_arguments(args: argparse.Namespace, cpu: int, plan_path: Path) -> list[str]:
    arguments = benchmark_arguments(args, cpu)
    arguments = remove_option(arguments, "--items")
    arguments.extend(("--frozen-plan", str(plan_path)))
    return arguments


def remove_option(arguments: list[str], option: str) -> list[str]:
    filtered = []
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        if argument == option:
            index += 2
            continue
        if argument.startswith(f"{option}="):
            index += 1
            continue
        filtered.append(argument)
        index += 1
    return filtered


def run_timing_rounds(
    *,
    args: argparse.Namespace,
    cpu: int,
    output_dir: Path,
    roots: dict[str, Path],
    plans: dict[str, Path],
    preflight_metadata: dict[str, dict[str, str]],
    fingerprints: dict[str, str],
    benchmark_fingerprints: dict[str, str],
) -> list[Run]:
    variants = RUN_ORDER if args.baseline_commit else ("candidate",)
    runs = []
    for number, variant in enumerate(variants, start=1):
        root = roots[variant]
        if source_fingerprint(root) != fingerprints[variant]:
            raise RuntimeError(f"{variant} Rust sources changed before timing round {number}")
        if benchmark_fingerprint(root) != benchmark_fingerprints[variant]:
            raise RuntimeError(f"{variant} benchmark sources changed before timing round {number}")
        log_path = output_dir / f"run-{number}.log"
        stderr_path = output_dir / f"run-{number}.stderr"
        arguments = frozen_run_arguments(args, cpu, plans[variant])
        run_process(
            arguments,
            cwd=root,
            target_dir=output_dir / "target" / variant,
            cpu=cpu,
            stdout_path=log_path,
            stderr_path=stderr_path,
        )
        if source_fingerprint(root) != fingerprints[variant]:
            raise RuntimeError(f"{variant} Rust sources changed during timing round {number}")
        if benchmark_fingerprint(root) != benchmark_fingerprints[variant]:
            raise RuntimeError(f"{variant} benchmark sources changed during timing round {number}")
        runs.append(
            parse_timing_run(
                log_path,
                args,
                cpu,
                plans[variant],
                preflight_metadata[variant],
            )
        )
    return runs


def parse_timing_run(
    path: Path,
    args: argparse.Namespace,
    cpu: int,
    plan_path: Path,
    preflight_metadata: dict[str, str],
) -> Run:
    metadata: dict[str, str] = {}
    samples: dict[str, list[Sample]] = {}
    reported_counts: dict[str, int] = {}
    profiles: dict[str, dict[str, int]] = {}
    with path.open(encoding="utf-8", newline="") as source:
        for row in csv.reader(source):
            if not row:
                continue
            if row[0] == "meta" and len(row) >= 3:
                metadata[row[1]] = ",".join(row[2:])
            elif row[0] == "workset-profile":
                if len(row) != 9:
                    raise ValueError(f"malformed workset profile in {path}: {row!r}")
                profiles[row[1]] = {
                    "items": int(row[2]),
                    "std_tree_bytes": int(row[3]),
                    "allocx_tree_bytes": int(row[4]),
                    "input_buffer_bytes": int(row[5]),
                    "working_set_bytes": int(row[6]),
                    "llc_bytes": int(row[7]),
                    "target_bytes": int(row[8]),
                }
            elif row[0] == "sample":
                if len(row) != 8:
                    raise ValueError(f"malformed paired sample in {path}: {row!r}")
                workload = row[1]
                index = int(row[2])
                expected_order = "std-first" if index % 2 == 0 else "allocx-first"
                if row[3] != expected_order:
                    raise ValueError(f"unexpected paired order for {workload} sample {index}")
                std_ns = float(row[4])
                allocx_ns = float(row[5])
                if not math.isfinite(std_ns) or not math.isfinite(allocx_ns):
                    raise ValueError(f"non-finite paired sample in {path}: {row!r}")
                samples.setdefault(workload, []).append(Sample(index, std_ns, allocx_ns))
            elif row[0] == "summary" and len(row) >= 3:
                count = next(
                    (field.split("=", 1)[1] for field in row[2:] if field.startswith("samples=")),
                    None,
                )
                if count is None:
                    raise ValueError(f"summary lacks sample count in {path}: {row!r}")
                reported_counts[row[1]] = int(count)

    required = {
        "suites",
        "tree",
        "custom_items",
        "benchmark_diagnostics",
        "working_set",
        "seed",
        "affinity",
        "gate",
    }
    missing = required.difference(metadata)
    if missing:
        raise ValueError(f"timing run {path} lacks metadata: {', '.join(sorted(missing))}")
    if metadata["suites"] != args.tree or metadata["tree"] != args.tree:
        raise ValueError(f"timing run {path} selected the wrong allocx tree")
    if metadata["benchmark_diagnostics"] != "disabled":
        raise ValueError(f"timing run {path} enabled benchmark diagnostics")
    if metadata["working_set"] != args.working_set or int(metadata["seed"], 0) != args.seed:
        raise ValueError(f"timing run {path} does not match the requested mode or seed")
    if metadata["affinity"] != str(cpu):
        raise ValueError(f"timing run {path} used unexpected CPU affinity {metadata['affinity']}")
    for key in (
        "rustc",
        "cargo",
        "target",
        "os_kernel",
        "cpu",
        "affinity",
        "last_level_cache_bytes",
        "seed",
        "allocator",
        "optimization",
    ):
        if metadata.get(key) != preflight_metadata.get(key):
            raise ValueError(f"timing run {path} differs from preflight in {key}")
    expected_gate = preflight_metadata["gate"]
    if metadata["gate"] != expected_gate:
        raise ValueError(f"timing run {path} has unexpected gate classification")
    if not samples or set(samples) != set(reported_counts):
        raise ValueError(f"timing run {path} has incomplete sample summaries")
    expected_samples = args.samples or 10
    for workload, values in samples.items():
        indices = sorted(sample.index for sample in values)
        if indices != list(range(len(values))):
            raise ValueError(f"non-contiguous or duplicate sample indices for {workload} in {path}")
        if len(values) < min(10, expected_samples) or len(values) > expected_samples:
            raise ValueError(f"unexpected sample count for {workload} in {path}")
        if reported_counts[workload] != len(values):
            raise ValueError(f"summary count does not match sample rows for {workload} in {path}")
    if set(profiles) != WORKSET_FAMILIES:
        raise ValueError(f"timing run {path} does not report all frozen workset profiles")
    expected_profiles = parse_plan(plan_path, args.tree)
    if profiles != expected_profiles:
        raise ValueError(f"timing run {path} profile rows differ from frozen plan {plan_path}")
    groups = {workload_group(workload, args.tree) for workload in samples}
    expected_groups = {"standard", "layout"} if args.part == "all" else {args.part}
    if groups != expected_groups:
        raise ValueError(f"timing run {path} has groups {groups}; expected {expected_groups}")
    for group in expected_groups:
        observed = sum(
            workload_group(workload, args.tree) == group for workload in samples
        )
        if observed != WORKLOAD_COUNTS[group]:
            raise ValueError(
                f"timing run {path} has {observed} {group} workloads; "
                f"expected {WORKLOAD_COUNTS[group]}"
            )
    workload_families = {workload: workload_family(workload, args.tree) for workload in samples}
    family_counts = {
        "base": sum(
            workload.startswith((f"{args.tree}/working-set/", f"{args.tree}-set/working-set/"))
            for workload in samples
        ),
        "wide-key-value": sum(
            workload.startswith(f"{args.tree}/wide-key-value/") for workload in samples
        ),
        "costly-ord": sum(
            workload.startswith(f"{args.tree}/costly-ord/") for workload in samples
        ),
        "api": sum(workload.startswith(f"{args.tree}-api/") for workload in samples),
        "layout-map": sum(
            workload.startswith(f"{args.tree}/layout/map/") for workload in samples
        ),
        "layout-set": sum(
            workload.startswith(f"{args.tree}/layout/set/") for workload in samples
        ),
    }
    included_families = (
        set(WORKLOAD_SUBCOUNTS)
        if args.part == "all"
        else {"base", "wide-key-value", "costly-ord", "api"}
        if args.part == "standard"
        else {"layout-map", "layout-set"}
    )
    for family, expected in WORKLOAD_SUBCOUNTS.items():
        if family in included_families and family_counts[family] != expected:
            raise ValueError(
                f"timing run {path} has {family_counts[family]} {family} workloads; "
                f"expected {expected}"
            )
    for workload, family in workload_families.items():
        item_count = workload_item_count(workload)
        if item_count != profiles[family]["items"]:
            raise ValueError(
                f"workload {workload} uses {item_count} items, expected "
                f"{profiles[family]['items']} for {family}"
            )
        query_count = workload_query_count(workload)
        if query_count is not None and query_count != min(item_count, TREE_LOOKUP_ITEMS):
            raise ValueError(
                f"workload {workload} uses {query_count} queries; expected "
                f"min({item_count}, {TREE_LOOKUP_ITEMS})"
            )
    return Run(metadata, samples, profiles)


def parse_plan(path: Path, expected_tree: str) -> dict[str, dict[str, int]]:
    profiles: dict[str, dict[str, int]] = {}
    metadata: dict[str, str] = {}
    with path.open(encoding="utf-8") as source:
        for line in source:
            if line.startswith("tree="):
                if "tree" in metadata:
                    raise ValueError(f"duplicate tree in workload plan {path}")
                metadata["tree"] = line.strip().split("=", 1)[1]
            elif line.startswith("custom_items="):
                if "custom_items" in metadata:
                    raise ValueError(f"duplicate custom_items in workload plan {path}")
                metadata["custom_items"] = line.strip().split("=", 1)[1]
            elif line.startswith("llc_bytes=") or line.startswith("target_bytes="):
                key, value = line.strip().split("=", 1)
                if key in metadata:
                    raise ValueError(f"duplicate {key} in workload plan {path}")
                metadata[key] = value
            if not line.startswith("family="):
                continue
            fields = dict(field.split("=", 1) for field in line.strip().split(","))
            family = fields["family"]
            if family in profiles:
                raise ValueError(f"duplicate workload family {family} in {path}")
            profiles[family] = {
                "items": int(fields["items"]),
                "std_tree_bytes": int(fields["std_tree_bytes"]),
                "allocx_tree_bytes": int(fields["allocx_tree_bytes"]),
                "input_buffer_bytes": int(fields["input_buffer_bytes"]),
                "working_set_bytes": int(fields["std_tree_bytes"])
                + int(fields["allocx_tree_bytes"])
                + int(fields["input_buffer_bytes"]),
                "llc_bytes": metadata.get("llc_bytes", 0),
                "target_bytes": metadata.get("target_bytes", 0),
            }
    if (
        set(metadata) != {"tree", "custom_items", "llc_bytes", "target_bytes"}
        or metadata["tree"] != expected_tree
        or metadata["custom_items"] not in {"true", "false"}
        or set(profiles) != WORKSET_FAMILIES
    ):
        raise ValueError(f"workload plan {path} does not include every family")
    for profile in profiles.values():
        profile["llc_bytes"] = int(metadata["llc_bytes"])
        profile["target_bytes"] = int(metadata["target_bytes"])
    return profiles


def workload_group(workload: str, tree: str) -> str:
    if workload.startswith(f"{tree}/layout/"):
        return "layout"
    if workload.startswith((f"{tree}/", f"{tree}-set/", f"{tree}-api/")):
        return "standard"
    raise ValueError(f"unknown {tree} workload group: {workload}")


def workload_family(workload: str, tree: str) -> str:
    if workload.startswith((f"{tree}/working-set/", f"{tree}-api/map/")):
        return "standard-map"
    if workload.startswith((f"{tree}-set/working-set/", f"{tree}-api/set/")):
        return "standard-set"
    if workload.startswith(f"{tree}/wide-key-value/"):
        return "layout-map-k32-v32"
    if workload.startswith(f"{tree}/costly-ord/"):
        return "costly-ord-map"
    if workload.startswith(f"{tree}/layout/map/key-4-bytes/value-4-bytes/"):
        return "layout-map-k4-v4"
    if workload.startswith(f"{tree}/layout/map/key-4-bytes/value-32-bytes/"):
        return "layout-map-k4-v32"
    if workload.startswith(f"{tree}/layout/map/key-32-bytes/value-4-bytes/"):
        return "layout-map-k32-v4"
    if workload.startswith(f"{tree}/layout/map/key-32-bytes/value-32-bytes/"):
        return "layout-map-k32-v32"
    if workload.startswith(f"{tree}/layout/set/key-4-bytes/"):
        return "layout-set-k4"
    if workload.startswith(f"{tree}/layout/set/key-32-bytes/"):
        return "layout-set-k32"
    raise ValueError(f"unknown workload family for {tree} workload {workload}")


def workload_item_count(workload: str) -> int:
    if "/layout/" in workload:
        match = re.search(r"/working-set/(\d+)/", workload)
        if match is None:
            raise ValueError(f"layout workload lacks a frozen item count: {workload}")
        return int(match.group(1))
    match = re.search(r"/items-(\d+)/queries-\d+$", workload)
    if match is not None:
        return int(match.group(1))
    try:
        return int(workload.rsplit("/", 1)[1])
    except ValueError as error:
        raise ValueError(f"workload lacks a frozen item count: {workload}") from error


def workload_query_count(workload: str) -> int | None:
    match = re.search(r"/queries-(\d+)$", workload)
    return None if match is None else int(match.group(1))


def median_and_mad(values: list[float]) -> tuple[float, float]:
    median = statistics.median(values)
    return median, statistics.median(abs(value - median) for value in values)


def bootstrap_interval(values: list[float], seed: int) -> tuple[float, float]:
    if not values:
        raise ValueError("cannot bootstrap an empty sample set")
    randomizer = random.Random(seed)
    medians = [statistics.median(randomizer.choices(values, k=len(values))) for _ in range(BOOTSTRAP_RESAMPLES)]
    medians.sort()
    return medians[int(BOOTSTRAP_RESAMPLES * 0.025)], medians[int(BOOTSTRAP_RESAMPLES * 0.975)]


def stable_seed(workload: str, seed: int) -> int:
    workload_seed = int.from_bytes(hashlib.sha256(workload.encode()).digest()[:8], "little")
    return workload_seed ^ seed


def candidate_summaries(
    runs: list[Run], seed: int, gate_eligible: bool, tree: str
) -> list[WorkloadSummary]:
    candidate_runs = [run for run in runs if run.metadata.get("variant", "candidate") == "candidate"]
    workloads = set(candidate_runs[0].samples)
    if any(set(run.samples) != workloads for run in candidate_runs):
        raise ValueError("candidate rounds do not contain identical workload sets")
    summaries = []
    for workload in sorted(workloads):
        samples = [sample for run in candidate_runs for sample in run.samples[workload]]
        ratios = [sample.allocx_ns / max(sample.std_ns, 1.0) for sample in samples]
        low, high = bootstrap_interval(ratios, stable_seed(workload, seed))
        status = "not-applicable"
        if gate_eligible:
            status = "pass" if high <= GATE else "fail" if low > GATE else "unresolved"
        std_median, std_mad = median_and_mad([sample.std_ns for sample in samples])
        allocx_median, allocx_mad = median_and_mad([sample.allocx_ns for sample in samples])
        summaries.append(
            WorkloadSummary(
                group=workload_group(workload, tree),
                workload=workload,
                samples=len(samples),
                std_median_ns=std_median,
                std_mad_ns=std_mad,
                allocx_median_ns=allocx_median,
                allocx_mad_ns=allocx_mad,
                allocx_over_std=statistics.median(ratios),
                interval_low=low,
                interval_high=high,
                status=status,
            )
        )
    return summaries


def add_baseline_comparison(
    summaries: list[WorkloadSummary], runs: list[Run], seed: int
) -> list[WorkloadSummary]:
    if len(runs) == 1:
        return summaries
    updated = []
    for summary in summaries:
        baseline_samples = [runs[index].samples[summary.workload] for index in (0, 3, 4)]
        candidate_samples = [runs[index].samples[summary.workload] for index in (1, 2, 5)]
        baseline_ratios = [
            sample.allocx_ns / max(sample.std_ns, 1.0)
            for group in baseline_samples
            for sample in group
        ]
        paired_changes = []
        for base_group, candidate_group in zip(baseline_samples, candidate_samples, strict=True):
            base_by_index = {sample.index: sample for sample in base_group}
            candidate_by_index = {sample.index: sample for sample in candidate_group}
            paired_indices = sorted(set(base_by_index).intersection(candidate_by_index))
            if len(paired_indices) < 10:
                raise ValueError(f"too few matched baseline/candidate samples for {summary.workload}")
            paired_changes.extend(
                candidate_by_index[index].allocx_ns
                / max(base_by_index[index].allocx_ns, 1.0)
                for index in paired_indices
            )
        low, high = bootstrap_interval(paired_changes, stable_seed(summary.workload + "/change", seed))
        updated.append(
            WorkloadSummary(
                **{
                    **asdict(summary),
                    "baseline_allocx_over_std": statistics.median(baseline_ratios),
                    "candidate_over_baseline": statistics.median(paired_changes),
                    "change_interval_low": low,
                    "change_interval_high": high,
                }
            )
        )
    return updated


def performance_condition(summaries: list[WorkloadSummary], args: argparse.Namespace) -> str:
    if args.working_set == "small" or args.part != "all" or args.items is not None:
        return "not-applicable"
    if any(summary.status == "fail" for summary in summaries):
        return "failed"
    if any(summary.status == "unresolved" for summary in summaries):
        return "unresolved"
    return "passed"


def render_summary(
    args: argparse.Namespace,
    output_dir: Path,
    summaries: list[WorkloadSummary],
    profiles: dict[str, dict[str, int]],
    metadata: dict[str, str],
    fingerprints: dict[str, str],
    measurement_hash: str,
    baseline_commit: str | None,
    measurement_date: str,
) -> str:
    condition = performance_condition(summaries, args)
    overall = "not-evaluated" if args.working_set == "full" else "not-applicable"
    llc = int(metadata["llc_bytes"])
    tree_label = "B-tree" if args.tree == "btree" else "B+ tree"
    table = [
        f"| Group | Workload | Samples | std median (ns) | std MAD (ns) | {tree_label} median (ns) | allocx MAD (ns) | allocx / std | 95% paired interval | Performance condition | Baseline allocx / std | Candidate / baseline interval |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: |",
    ]
    for summary in summaries:
        baseline_ratio = (
            "—"
            if summary.baseline_allocx_over_std is None
            else f"{summary.baseline_allocx_over_std:.6f}"
        )
        change = "—"
        if summary.candidate_over_baseline is not None:
            change = (
                f"{summary.candidate_over_baseline:.6f} "
                f"({summary.change_interval_low:.6f}–{summary.change_interval_high:.6f})"
            )
        table.append(
            f"| {summary.group} | `{summary.workload}` | {summary.samples} | "
            f"{summary.std_median_ns:.3f} | {summary.std_mad_ns:.3f} | "
            f"{summary.allocx_median_ns:.3f} | {summary.allocx_mad_ns:.3f} | "
            f"{summary.allocx_over_std:.6f} | {summary.interval_low:.6f}–{summary.interval_high:.6f} | "
            f"{summary.status} | {baseline_ratio} | {change} |"
        )
    profile_rows = [
        f"| Family | Items | std tree bytes | {tree_label} requested bytes | Input buffer estimate | Tree bytes / LLC (std, allocx) |",
        "| --- | ---: | ---: | ---: | ---: | ---: |",
    ]
    for family, profile in sorted(profiles.items()):
        std_ratio = profile["std_tree_bytes"] / llc
        allocx_ratio = profile["allocx_tree_bytes"] / llc
        profile_rows.append(
            f"| {family} | {profile['items']:,} | {profile['std_tree_bytes']:,} | "
            f"{profile['allocx_tree_bytes']:,} | {profile['input_buffer_bytes']:,} | "
            f"{std_ratio:.3f}×, {allocx_ratio:.3f}× |"
        )
    candidate_fingerprint = fingerprints["candidate"]
    baseline_fingerprint = fingerprints.get("baseline", "not-run")
    run_mode = "six interleaved baseline/candidate rounds" if baseline_commit else "one candidate run"
    gate = "not-applicable" if args.working_set == "small" else condition
    heading_number = 5
    tree_display = "B-tree" if args.tree == "btree" else "B+"
    return f"""## {heading_number}. {tree_display} 性能运行记录

本次记录日期：{measurement_date}。树 `{args.tree}`，模式 `{args.working_set}`，group `{args.part}`，LLC {llc:,} bytes，seed `{args.seed:#x}`，CPU affinity `{metadata.get('affinity', 'unavailable')}`。运行方式：{run_mode}。CPU `{metadata.get('cpu', 'unknown')}`；Rust `{metadata.get('rustc', 'unknown')}`；Cargo `{metadata.get('cargo', 'unknown')}`；target `{metadata.get('target', 'unknown')}`；kernel `{metadata.get('os_kernel', 'unknown')}`；allocator `{metadata.get('allocator', 'unknown')}`；optimization `{metadata.get('optimization', 'unknown')}`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `{metadata.get('benchmark_diagnostics', 'unknown')}`。

本次记录 `{gate}`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `{condition}`；整体验收为 `{overall}`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `{candidate_fingerprint}`；baseline source fingerprint `{baseline_fingerprint}`；benchmark fingerprint `{metadata.get('benchmark_fingerprint', 'recorded in manifest')}`；measurement fingerprint `{measurement_hash}`。基线提交：`{baseline_commit or '未指定'}`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `{output_dir}`。

### 工作集 profile

{chr(10).join(profile_rows)}

### 逐 workload 计时结果

{chr(10).join(table)}

复现：`python3 scripts/bench-tree.py --tree {args.tree} --baseline-commit {baseline_commit} --working-set {args.working_set} --part {args.part} --seed {args.seed:#x}`。
"""


def render_json(
    args: argparse.Namespace,
    output_dir: Path,
    summaries: list[WorkloadSummary],
    plans: dict[str, Path],
    profiles: dict[str, dict[str, int]],
    fingerprints: dict[str, str],
    measurement_hash: str,
    baseline_commit: str | None,
    metadata: dict[str, str],
) -> dict[str, object]:
    return {
        "tree": args.tree,
        "working_set": args.working_set,
        "part": args.part,
        "gate": "not-applicable" if args.working_set == "small" else performance_condition(summaries, args),
        "overall_gate": "not-evaluated" if args.working_set == "full" else "not-applicable",
        "llc_bytes": next(iter(profiles.values()))["llc_bytes"],
        "seed": args.seed,
        "baseline_commit": baseline_commit,
        "output_dir": str(output_dir),
        "fingerprints": fingerprints,
        "measurement_fingerprint": measurement_hash,
        "metadata": metadata,
        "workload_plans": {variant: str(path) for variant, path in plans.items()},
        "profiles": profiles,
        "workloads": [asdict(summary) for summary in summaries],
    }


def update_plan(path: Path, section: str) -> None:
    document = path.read_text(encoding="utf-8")
    heading_number = 5
    start_match = re.search(rf"^## {heading_number}\. ", document, re.MULTILINE)
    if start_match is None:
        raise ValueError(f"could not find performance record section in {path}")
    end_match = re.search(rf"^## {heading_number + 1}\. ", document[start_match.end() :], re.MULTILINE)
    if end_match is None:
        raise ValueError(f"could not find the section after the performance record in {path}")
    start = start_match.start()
    end = start_match.end() + end_match.start()
    updated = document[:start] + section.rstrip() + "\n\n" + document[end:].lstrip("\n")
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(updated, encoding="utf-8")
    temporary.replace(path)


def main() -> int:
    args = parse_args()
    args.plan = args.plan or (BTREE_PLAN if args.tree == "btree" else BPLUS_PLAN)
    baseline_root = None
    worktree_added = False
    try:
        cpu = choose_cpu(args.cpu)
        samples = args.samples or 10
        args.samples = samples
        baseline_commit = resolve_commit(args.baseline_commit) if args.baseline_commit else None
        output_dir = (args.output_dir or default_output_dir()).resolve()
        if output_dir.exists() and any(output_dir.iterdir()):
            raise RuntimeError(f"output directory is not empty: {output_dir}")
        output_dir.mkdir(parents=True, exist_ok=True)
        (output_dir / "measurement-started-at.txt").write_text(
            f"{datetime.now(timezone.utc).isoformat()}\n", encoding="utf-8"
        )

        roots = {"candidate": ROOT}
        if baseline_commit:
            baseline_root = prepare_worktree(output_dir, baseline_commit)
            worktree_added = True
            roots["baseline"] = baseline_root

        benchmark_fingerprints = {
            variant: benchmark_fingerprint(root) for variant, root in roots.items()
        }
        preflight_source_fingerprints = {
            variant: source_fingerprint(root) for variant, root in roots.items()
        }
        candidate_plan, candidate_meta, candidate_profiles = create_preflight(
            root=ROOT,
            variant="candidate",
            args=args,
            cpu=cpu,
            output_dir=output_dir,
        )
        plans = {"candidate": candidate_plan}
        preflight_metadata = {"candidate": candidate_meta}
        preflight_profiles = {"candidate": candidate_profiles}
        if baseline_root:
            baseline_plan, baseline_meta, baseline_profiles = create_preflight(
                root=baseline_root,
                variant="baseline",
                args=args,
                cpu=cpu,
                output_dir=output_dir,
                seed_plan=candidate_plan,
            )
            plans["baseline"] = baseline_plan
            preflight_metadata["baseline"] = baseline_meta
            preflight_profiles["baseline"] = baseline_profiles
            candidate_items = {name: value["items"] for name, value in candidate_profiles.items()}
            baseline_items = {name: value["items"] for name, value in baseline_profiles.items()}
            if candidate_items != baseline_items:
                raise ValueError("baseline and candidate preflight selected different item counts")

        fingerprints = {variant: source_fingerprint(root) for variant, root in roots.items()}
        for variant, root in roots.items():
            if fingerprints[variant] != preflight_source_fingerprints[variant]:
                raise RuntimeError(f"{variant} Rust sources changed during workset preflight")
            if benchmark_fingerprint(root) != benchmark_fingerprints[variant]:
                raise RuntimeError(f"{variant} benchmark sources changed during workset preflight")
        benchmark_fingerprints = {variant: benchmark_fingerprint(root) for variant, root in roots.items()}
        for variant, root in roots.items():
            if benchmark_fingerprints[variant] != benchmark_fingerprints["candidate"]:
                raise RuntimeError(f"{variant} benchmark sources were not synchronized")
            (output_dir / f"{variant}-source-fingerprint.txt").write_text(
                f"{fingerprints[variant]}\n", encoding="utf-8"
            )
            (output_dir / f"{variant}-benchmark-fingerprint.txt").write_text(
                f"{benchmark_fingerprints[variant]}\n", encoding="utf-8"
            )
        measurement_hash = measurement_fingerprint(
            fingerprints["candidate"],
            benchmark_fingerprints["candidate"],
            baseline_commit,
            args,
            cpu,
            candidate_profiles,
            candidate_meta,
        )
        (output_dir / "measurement-fingerprint.txt").write_text(
            f"{measurement_hash}\n", encoding="utf-8"
        )

        runs = run_timing_rounds(
            args=args,
            cpu=cpu,
            output_dir=output_dir,
            roots=roots,
            plans=plans,
            preflight_metadata=preflight_metadata,
            fingerprints=fingerprints,
            benchmark_fingerprints=benchmark_fingerprints,
        )
        if baseline_commit:
            for run_index, run in enumerate(runs):
                run.metadata["variant"] = RUN_ORDER[run_index]
        else:
            runs[0].metadata["variant"] = "candidate"
        ensure_run_consistency(runs)
        gate_eligible = (
            args.working_set == "full" and args.part == "all" and args.items is None
        )
        summaries = candidate_summaries(runs, args.seed, gate_eligible, args.tree)
        summaries = add_baseline_comparison(summaries, runs, args.seed)
        profile_for_report = preflight_profiles["candidate"]
        report_metadata = dict(runs[1].metadata)
        report_metadata["benchmark_fingerprint"] = benchmark_fingerprints["candidate"]
        measurement_date = (output_dir / "measurement-started-at.txt").read_text(encoding="utf-8").strip()[:10]
        markdown = render_summary(
            args,
            output_dir,
            summaries,
            profile_for_report,
            report_metadata,
            fingerprints,
            measurement_hash,
            baseline_commit,
            measurement_date,
        )
        machine_record = render_json(
            args,
            output_dir,
            summaries,
            plans,
            profile_for_report,
            fingerprints,
            measurement_hash,
            baseline_commit,
            report_metadata,
        )
        (output_dir / "summary.md").write_text(markdown, encoding="utf-8")
        (output_dir / "summary.json").write_text(
            json.dumps(machine_record, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        if not args.no_update_doc:
            heading_number = 5
            update_plan(
                args.plan,
                markdown[markdown.index(f"## {heading_number}. "):],
            )
            print(f"updated {args.plan}")
        print(f"summary: {output_dir / 'summary.md'}")
        print(f"machine-readable log: {output_dir / 'summary.json'}")
    except (OSError, ValueError, RuntimeError, KeyError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    finally:
        if worktree_added and baseline_root is not None:
            subprocess.run(
                ["git", "worktree", "remove", "--force", str(baseline_root)],
                cwd=ROOT,
                check=False,
                capture_output=True,
                text=True,
            )
    return 0


def ensure_run_consistency(runs: list[Run]) -> None:
    workload_set = set(runs[0].samples)
    profile_items = {
        family: profile["items"] for family, profile in runs[0].workset_profiles.items()
    }
    metadata_keys = (
        "suites",
        "tree",
        "custom_items",
        "benchmark_diagnostics",
        "rustc",
        "cargo",
        "target",
        "os_kernel",
        "cpu",
        "working_set",
        "seed",
        "affinity",
        "llc_bytes",
        "target_bytes",
        "gate",
        "allocator",
        "optimization",
        "order",
    )
    for index, run in enumerate(runs[1:], start=2):
        if set(run.samples) != workload_set:
            raise ValueError(f"timing round {index} has a different workload set")
        current_items = {
            family: profile["items"] for family, profile in run.workset_profiles.items()
        }
        if current_items != profile_items:
            raise ValueError(f"timing round {index} changed its frozen workload plan")
        for key in metadata_keys:
            if run.metadata.get(key) != runs[0].metadata.get(key):
                raise ValueError(f"timing round {index} has different {key} metadata")


if __name__ == "__main__":
    raise SystemExit(main())

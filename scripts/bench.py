#!/usr/bin/env python3
"""Repository-only allocx benchmark controller. Requires Python 3.12+ on Linux."""
from __future__ import annotations

import argparse
from collections import defaultdict
from contextlib import contextmanager
import csv
from datetime import datetime, timezone
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
SCHEMA = "1"
LABEL = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,159}\Z")
LANES = {"timing", "tail", "space", "structure", "pmu", "metrics", "failure"}
LIMIT = 2**128 - 1
TABLES = {
    "run": "scope scope_id key value unit source",
    "plan": "case_id seed lane items setup allocator comparator unit units_per_iter trace_digest expected_digest expected_pairs package target variant part size build_id",
    "checks": "case_id seed lane digest units_per_iter",
    "samples": "case_id seed lane phase pair order side implementation iterations units elapsed_ns digest status reason op_index attempt block",
    "metrics": "case_id seed lane implementation stage metric index value unit quality status reason attempt build_id",
    "failures": "case_id seed lane step cause expected completed returned live_before live_after digest attempt build_id",
    "summary": "case_id lane attempt metric unit comparator n median mad ratio low95 high95 control decision gate method",
}
SHARDS = {"plan": 12, "checks": 5, "samples": 15, "metrics": 12, "failures": 11}
MANIFEST = "schema_version run_id file rows bytes sha256 status".split()
GUEST_COLUMNS = "reader_node reader_cpu target_node trials status scope".split()


class InputError(ValueError):
    """Invalid request, unavailable capability, or malformed input."""


def require(condition, message):
    if not condition:
        raise InputError(message)


def utc():
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds")


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def columns(name):
    return TABLES[name].split()


def ints(value, limit=LIMIT, minimum=0):
    require(isinstance(value, str) and len(value) <= 39 and re.fullmatch(r"0|[1-9][0-9]*", value),
            f"invalid integer {value!r}")
    result = int(value)
    require(minimum <= result <= limit, f"integer out of range: {value}")
    return result


def cpulist(text):
    values = []
    for part in text.split(","):
        ends = part.split("-")
        lo = ints(ends[0], 262143)
        hi = ints(ends[-1], 262143)
        require(len(ends) < 3 and lo <= hi and hi - lo < 4096, "invalid CPU range")
        values.extend(range(lo, hi + 1))
    require(len(values) == len(set(values)), "duplicate CPU")
    return values


def write_table(path, header, rows):
    tmp = path.with_suffix(".partial")
    with tmp.open("x", encoding="utf-8", newline="") as file:
        writer = csv.writer(file, lineterminator="\n", quoting=csv.QUOTE_ALL)
        writer.writerow(header)
        writer.writerows(tuple(row.get(key, "") for key in header) for row in rows)
    tmp.rename(path)


def read_table(path, expected):
    require(path.is_file() and not path.is_symlink(), f"missing or non-regular table: {path.name}")
    with path.open(encoding="utf-8", newline="") as file:
        reader = csv.reader(file, strict=True)
        require(next(reader, None) == expected, f"{path.name}: invalid header")
        result = []
        for fields in reader:
            require(len(fields) == len(expected), f"{path.name}:{reader.line_num}: wrong field count")
            require(all("\0" not in field for field in fields), f"{path.name}: NUL in data")
            result.append(dict(zip(expected, fields, strict=True)))
        return result


def child(argv, *, limit, env=None, output=None, cpus=()):
    def affinity():
        os.sched_setaffinity(0, cpus)

    with subprocess.Popen(
        argv, cwd=ROOT, env=env, text=True, encoding="utf-8", errors="replace",
        stdout=subprocess.PIPE if output is None else output,
        start_new_session=True, preexec_fn=affinity if cpus else None,
    ) as proc:
        try:
            stdout, _ = proc.communicate(timeout=limit)
        except BaseException:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()
            raise
        if proc.returncode:
            tail = (stdout or "")[-2000:]
            raise RuntimeError(f"{argv[0]} exited {proc.returncode}: {tail}")
        return stdout


def lock_path(args):
    path = args.lock or os.environ.get("BENCH_LOCK")
    return Path(path).expanduser().resolve() if path else Path(tempfile.gettempdir()) / f"allocx-bench-{os.getuid()}.lock"


@contextmanager
def window(args, exclusive, notes, label):
    path = lock_path(args)
    require(not path.is_relative_to(ROOT), "lock path must be outside the source tree")
    requested = utc()
    fd = os.open(path, os.O_CLOEXEC | os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "r+b") as file:
        start_wait = time.monotonic()
        acquired = False
        while not acquired:
            try:
                fcntl.flock(file, (fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH) | fcntl.LOCK_NB)
                acquired = True
            except BlockingIOError:
                if time.monotonic() - start_wait >= args.timeout_s:
                    raise TimeoutError("bench lock acquisition timed out")
                time.sleep(0.05)
        start = time.monotonic_ns()
        begin = utc()
        load = ",".join(map(str, os.getloadavg()))
        try:
            yield
        finally:
            end = time.monotonic_ns()
            stat = os.fstat(fd)
            for key, value in {
                "mode": "exclusive" if exclusive else "shared", "path": str(path),
                "lock_inode": f"{stat.st_dev}:{stat.st_ino}", "requested_utc": requested,
                "begin_utc": begin, "end_utc": utc(), "begin_ns": start, "end_ns": end,
                "load_begin": load, "load_end": ",".join(map(str, os.getloadavg())),
            }.items():
                add(notes, "window", label, key, value, "controller")
            fcntl.flock(file, fcntl.LOCK_UN)


def add(notes, scope, ident, key, value, source):
    notes.append(dict(scope=scope, scope_id=ident, key=key, value=str(value), unit="", source=source))


def metadata(args):
    obj = json.loads(child(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
                           limit=args.timeout_s))
    suites = []
    identities = set()
    for package in obj["packages"]:
        if package["id"] not in obj["workspace_members"]:
            continue
        meta = (package["metadata"] or {}).get("allocx-bench")
        if meta is None:
            continue
        require(meta.get("schema") == 1, f"{package['name']}: incompatible benchmark registry")
        manifest = Path(package["manifest_path"]).resolve()
        require(manifest.is_relative_to(ROOT), "bench manifest outside workspace")
        for declared in meta.get("runs", []):
            for field in ("target", "variant", "policy"):
                require(LABEL.fullmatch(declared[field]), f"invalid {field}")
            for field in ("features", "parts", "lanes", "cases"):
                values = declared[field]
                require(isinstance(values, list) and len(set(values)) == len(values)
                        and all(isinstance(v, str) and LABEL.fullmatch(v) for v in values), f"invalid {field}")
            require(declared["parts"] and declared["lanes"] and declared["cases"], "empty registered matrix")
            require(set(declared["lanes"]) <= LANES, "unrecognized registry lane")
            require(set(declared["features"]) <= set(package["features"]), "unknown declared Cargo feature")
            require(declared.get("placement", "single") in {"single", "workers"}, "unrecognized placement")
            require(any(t["name"] == declared["target"] and "bench" in t["kind"]
                        for t in package["targets"]), f"missing bench target: {declared['target']}")
            identity = (package["name"], declared["target"], declared["variant"])
            require(identity not in identities, f"ambiguous suite {identity}")
            identities.add(identity)
            suites.append(dict(declared, package=package["name"], package_id=package["id"]))
    return suites


def source_fingerprint():
    paths = [ROOT / path for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "scripts/bench.py")]
    for crate in (ROOT / "crates").iterdir():
        manifest = crate / "Cargo.toml"
        if manifest.is_file():
            paths.append(manifest)
            paths.extend(crate.glob("build.rs"))
            for folder in ("src", "benches", "tests", "examples"):
                paths.extend(p for p in (crate / folder).rglob("*") if p.is_file())
    paths.extend((ROOT / ".cargo").glob("config*"))
    paths.extend(path for path in (ROOT / "docs" / "safety").rglob("*.md") if path.is_file())
    sha = hashlib.sha256()
    for path in sorted(set(paths)):
        require(not path.is_symlink(), f"untracked symlink input: {path.relative_to(ROOT)}")
        sha.update(path.relative_to(ROOT).as_posix().encode() + b"\0")
        sha.update(bytes.fromhex(digest(path)))
    return sha.hexdigest()


def host_file(path):
    try:
        return Path(path).read_text(encoding="utf-8").strip()
    except OSError:
        return "unknown"


def host_cpu(cpu):
    node = Path(f"/sys/devices/system/cpu/cpu{cpu}")
    topo = node / "topology"
    caches = []
    for directory in (node / "cache").glob("index*"):
        level = host_file(directory / "level")
        kind = host_file(directory / "type")
        size = re.fullmatch(r"(\d+)([KMG])", host_file(directory / "size"))
        if level.isdigit() and kind in {"Unified", "Data"} and size:
            caches.append((int(level), int(size[1]) << {"K": 10, "M": 20, "G": 30}[size[2]],
                           host_file(directory / "shared_cpu_list")))
    return {
        "cpu": cpu, "core": host_file(topo / "core_id"), "socket": host_file(topo / "physical_package_id"),
        "siblings": host_file(topo / "thread_siblings_list"), "type": host_file(topo / "core_type"),
        "capacity": host_file(node / "cpu_capacity"), "max_frequency": host_file(node / "cpufreq/cpuinfo_max_freq"),
        "policy": host_file(node / "cpufreq/scaling_governor"),
        "numa": ",".join(sorted(p.name for p in node.glob("node[0-9]*"))) or "unknown",
        "llc": max(caches, default=(0, 0, ""))[1], "llc_shared": max(caches, default=(0, 0, ""))[2],
    }


def memory_available():
    matched = re.search(r"^MemAvailable:\s+(\d+)\s+kB$", host_file("/proc/meminfo"), re.M)
    limits = [int(matched[1]) * 1024] if matched else []
    mount = Path("/sys/fs/cgroup")
    group = next((line[3:] for line in host_file("/proc/self/cgroup").splitlines()
                  if line.startswith("0::")), "/")
    group_dir = (mount / group.lstrip("/")).resolve()
    if group_dir.is_relative_to(mount):
        for folder in (group_dir, *group_dir.parents):
            if not folder.is_relative_to(mount):
                break
            maximum = host_file(folder / "memory.max")
            current = host_file(folder / "memory.current")
            if maximum.isdigit() and current.isdigit():
                limits.append(max(0, int(maximum) - int(current)))
    return min(limits) if limits else None


def validate_request(args, suite, notes):
    require(sys.platform == "linux" and hasattr(os, "sched_getaffinity"), "native Linux required")
    for key, value in vars(args).items():
        if key not in {"command", "out", "lock"} and value is not None:
            add(notes, "config", "request", key, value, "cli")
    require(args.cpu is None or args.cpus is None, "--cpu and --cpus are mutually exclusive")
    allowed = sorted(os.sched_getaffinity(0))
    args.pin = cpulist(args.cpus) if args.cpus else [args.cpu if args.cpu is not None else allowed[0]]
    require(set(args.pin) <= set(allowed), f"CPU outside allowed mask {allowed}")
    topology = [host_cpu(cpu) for cpu in args.pin]
    cpu_types = {(cpu["type"], cpu["capacity"], cpu["max_frequency"]) for cpu in topology}
    require(len(cpu_types) <= 1, "heterogeneous placement requires its own explicitly designed suite")
    known_cores = [(cpu["socket"], cpu["core"]) for cpu in topology
                   if cpu["socket"] != "unknown" and cpu["core"] != "unknown"]
    require(len(set(known_cores)) == len(known_cores), "choose separate physical cores, not SMT siblings")
    require(len(args.pin) == args.threads, "one allowed CPU per declared worker")
    require(suite.get("placement") != "single" or len(args.pin) == 1, "suite requires one CPU")
    require(args.part in suite["parts"], "part not declared by suite")
    args.requested_lanes = args.lanes.split(",") if args.lanes else suite["lanes"]
    if "verify" in args.requested_lanes:
        args.requested_lanes = [lane for lane in args.requested_lanes if lane != "verify"]
    require(len(set(args.requested_lanes)) == len(args.requested_lanes)
            and set(args.requested_lanes) <= set(suite["lanes"]), "invalid or duplicate lane")
    require(args.requested_lanes or args.lanes == "verify", "no requested lanes")
    seed_parts = (args.seed or ("1" if args.size == "smoke" else "1,2,3")).split(",")
    args.seeds = [ints(str(int(token, 16)) if token.startswith("0x") else token, 2**64-1)
                  for token in seed_parts]
    require(len(set(args.seeds)) == len(args.seeds) <= 32, "duplicate or too many seeds")
    if args.items is not None:
        require(args.size != "full", "full does not accept --items")
        args.size = "custom"
    require(args.size != "full" or suite.get("full", False), "suite does not support full sizing")
    defaults = {"smoke": (0, 1, 4), "full": (100, 50, 16)}
    warm, batch, pairs = defaults.get(args.size, (100, 10, 8))
    batch = max(batch, suite.get("min_batch_ms", 1))
    if args.size != "smoke":
        pairs = max(pairs, suite.get("min_pairs_per_seed", 4))
    args.warmup_ms = warm if args.warmup_ms is None else args.warmup_ms
    args.batch_ms = batch if args.batch_ms is None else args.batch_ms
    require(args.size != "full" or (args.batch_ms >= batch and args.warmup_ms >= warm), "full sampling floor")
    require(args.batch_ms >= suite.get("min_batch_ms", 1), "suite batch floor")
    pairs = ((pairs + 3) // 4) * 4
    count = args.pairs if args.pairs is not None else pairs * len(args.seeds)
    require(count % (4 * len(args.seeds)) == 0, "pairs must be divisible by 4 × number of seeds")
    args.pairs_per_seed = count // len(args.seeds)
    require(args.pairs_per_seed >= (pairs if args.size == "full" else 4), "too few pairs")
    require(args.pairs_per_seed <= 256, "too many pairs per seed")
    measured = [cpu["llc"] for cpu in topology]
    shared_llc = {cpu["llc_shared"] for cpu in topology}
    args.llc = args.llc_bytes or (min(measured) if len(shared_llc) == 1 else 0)
    limits = [n for n in [memory_available(), args.memory_bytes] if n is not None]
    args.memory = min(limits) if limits else None
    if args.size == "full":
        require(args.llc and args.memory, "full requires LLC and available memory")
    params = {}
    schema = suite.get("params", {})
    for param in args.param:
        name, separator, value = param.partition("=")
        require(separator and name in schema and name not in params, "unknown/duplicate suite parameter")
        spec = schema[name]
        if spec.get("kind") == "uint":
            ints(value, spec["max"], spec.get("min", 0))
        elif spec.get("kind") == "choice":
            require(value in spec["values"], f"{name} outside declared choices")
        else:
            raise InputError(f"unknown parameter kind for {name}")
        params[name] = value
    args.param = [f"{key}={params[key]}" for key in sorted(params)]
    for key in ("pin", "requested_lanes", "seeds", "size", "warmup_ms", "batch_ms", "pairs_per_seed",
                "llc", "memory", "part", "param", "threads", "items"):
        add(notes, "config", "effective", key, getattr(args, key), "resolved")
    for key, value in {"cpu_allowed": ",".join(map(str, allowed)), "machine": platform.machine(),
                       "kernel": platform.release(), "cpu_model": cpu_model(), "profile": "bench"}.items():
        add(notes, "host", "native", key, value, "host")
    for cpu in topology:
        for key, value in cpu.items():
            add(notes, "cpu", str(cpu["cpu"]), key, value, "sysfs")
    for key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_PROFILE_BENCH_OPT_LEVEL",
                "CARGO_PROFILE_BENCH_LTO", "CARGO_PROFILE_BENCH_CODEGEN_UNITS",
                "CARGO_PROFILE_BENCH_DEBUG_ASSERTIONS", "CARGO_BUILD_TARGET", "RUSTUP_TOOLCHAIN"):
        add(notes, "config", "build", key, os.environ.get(key, "unset"), "environment")
    return args


def cpu_model():
    match = re.search(r"^(?:model name|Hardware)\s*:\s*(.+)$", host_file("/proc/cpuinfo"), re.M)
    return match[1] if match else "unknown"


def make_output(path):
    require(path is not None, "explicit --out is required")
    abspath = Path(path).expanduser().absolute()
    require(not abspath.exists() and not abspath.is_symlink(), "output already exists")
    abspath = abspath.resolve()
    require(not abspath.is_relative_to(ROOT) and ".git" not in abspath.parts,
            "output must be outside the repository and .git")
    abspath.mkdir(mode=0o700, parents=False)
    return abspath


def build(args, suite, scratch, notes):
    env = os.environ.copy()
    configured = env.get("CARGO_TARGET_DIR")
    target = Path(configured).expanduser().resolve() if configured else scratch / "target"
    env["CARGO_TARGET_DIR"] = str(target / "bench-controller")
    rustc = child(["rustc", "-vV"], limit=args.timeout_s)
    host = next((line[6:] for line in rustc.splitlines() if line.startswith("host: ")), None)
    require(host is not None, "cannot identify Rust host")
    # Explicit --target prevents .cargo/config or CARGO_BUILD_TARGET silently
    # selecting an emulated binary. Do not guess the executable directory.
    command = ["cargo", "build", "--locked", "--profile", "bench", "--no-default-features",
               "--target", host, "-p", suite["package"], "--bench", suite["target"],
               "--message-format=json-render-diagnostics"]
    if suite["features"]:
        command += ["--features", ",".join(suite["features"])]
    messages = child(command, limit=args.timeout_s, env=env)
    found = []
    graphs = defaultdict(set)
    for line in messages.splitlines():
        msg = json.loads(line)
        if msg.get("reason") == "compiler-message":
            print(msg["message"].get("rendered") or msg["message"]["message"], file=sys.stderr)
        if msg.get("reason") == "compiler-artifact":
            if "lib" in msg["target"]["kind"]:
                graphs[msg["package_id"]].update(msg["features"])
            if msg.get("executable") and msg["target"]["name"] == suite["target"] \
                    and "bench" in msg["target"]["kind"] and msg["package_id"] == suite["package_id"]:
                found.append(msg)
    require(len(found) == 1, "could not identify unique Cargo bench artifact")
    artifact = found[0]
    require(set(artifact["features"]) == set(suite["features"]), "unexpected compiled package features")
    denied = set(suite.get("forbidden_features", []))
    require(not any(denied & value for value in graphs.values()), "forbidden features in compiled dependency graph")
    # Preserve this build when another runner uses the shared Cargo cache.
    binary = scratch / "bench-bin"
    shutil.copy2(artifact["executable"], binary)
    identity = child([str(binary), "identity"], limit=args.timeout_s).strip()
    expected = ",".join([SCHEMA, suite["package"], suite["target"], suite["variant"],
                         suite.get("identity_capability", "none")])
    require(identity == expected, f"unexpected executable identity: {identity!r}")
    add(notes, "build", "native", "identity", identity, "program")
    add(notes, "build", "native", "binary_sha256", digest(binary), "file")
    add(notes, "build", "native", "rustc", rustc.strip(), "rustc")
    add(notes, "build", "native", "cargo", child(["cargo", "--version"], limit=args.timeout_s).strip(), "cargo")
    for pkg, features in sorted(graphs.items()):
        add(notes, "feature", "native", pkg.replace(str(ROOT), "<workspace>"), ",".join(sorted(features)), "cargo")
    return binary


def params(args, output):
    options = ["--out", str(output), "--part", args.part, "--size", args.size,
               "--seeds", ",".join(map(str, args.seeds)), "--cpus", ",".join(map(str, args.pin)),
               "--warmup-ms", str(args.warmup_ms), "--batch-ms", str(args.batch_ms),
               "--pairs-per-seed", str(args.pairs_per_seed), "--threads", str(args.threads)]
    for name, value in (("--items", args.items), ("--llc-bytes", args.llc), ("--memory-bytes", args.memory)):
        if value is not None:
            options += [name, str(value)]
    for value in args.param:
        options += ["--param", value]
    return options


def invoke(args, binary, scratch, stage, table, sequence):
    shard = scratch / f"{stage}-{sequence}"
    shard.mkdir()
    child([str(binary), stage, *params(args, shard)], limit=args.timeout_s, cpus=tuple(args.pin))
    path = shard / f"{table}.csv"
    return read_table(path, columns(table)[:SHARDS[table]])


def key(row):
    return (row["case_id"], row["seed"], row["lane"])


def plan_index(rows):
    index = {}
    for row in rows:
        require(key(row) not in index and LABEL.fullmatch(row["case_id"]) and row["lane"] in LANES,
                "duplicate or invalid case key")
        ints(row["seed"], 2**64 - 1)
        ints(row["items"])
        for field in ("trace_digest", "expected_digest", "units_per_iter", "expected_pairs"):
            ints(row[field])
        if row["lane"] in {"timing", "tail"}:
            require(row["unit"] and ints(row["units_per_iter"], minimum=1)
                    and ints(row["expected_pairs"], 256, 1), "timing plan with invalid units or pairs")
        index[key(row)] = row
    require(index, "empty plan")
    return index


def check_rows(plan, checks):
    seen = set()
    for row in checks:
        ident = key(row)
        require(ident in plan and ident not in seen, "unexpected or repeated verification row")
        seen.add(ident)
        expected = plan[ident]
        require((row["digest"], row["units_per_iter"]) ==
                (expected["expected_digest"], expected["units_per_iter"]), "verification disagrees with plan")
    require(seen == set(plan), "missing planned verification")


def validated_samples(plan, samples, floors, lanes):
    seen = {}
    rejected = defaultdict(list)
    valid = defaultdict(dict)
    for row in samples:
        identity = key(row)
        require(identity in plan and row["lane"] in lanes & {"timing", "tail"}, "unexpected timing record")
        planned = plan[identity]
        attempt = ints(row["attempt"], 1)
        block = ints(row["block"], 32)
        pair = ints(row["pair"], 255)
        unit_count = ints(row["units"], minimum=1)
        loops = ints(row["iterations"], minimum=1)
        elapsed = ints(row["elapsed_ns"])
        require(loops * ints(planned["units_per_iter"]) == unit_count, "incorrect effective denominator")
        require(row["digest"] == planned["expected_digest"], "sample digest differs from plan")
        phase = row["phase"]
        paired = planned["comparator"] and row["lane"] == "timing"
        sides = {"a", "b"} if paired else {"single"}
        require(phase in ({"AA", "XX", "AX"} if paired else {"absolute"})
                and row["side"] in sides, "wrong phase or arm")
        count = ints(planned["expected_pairs"])
        require(pair < (count // 2 if phase in {"AA", "XX"} else count), "pair number out of range")
        reverse = pair % 2 == 1
        expected_order = ("reverse" if reverse else "forward") if paired else "single"
        require(row["order"] == expected_order, "wrong order in sample")
        ref = (phase == "AA" or (phase == "AX" and row["side"] == "a"))
        require(row["implementation"] == ("reference" if ref else "candidate"), "wrong comparison role")
        sample_id = (*identity, attempt, block, phase, pair, row["side"])
        if row["status"] == "rejected":
            require(sample_id not in seen and row["reason"] == "short-batch", "bad timing rejection")
            rejected[sample_id].append(elapsed)
            continue
        require(row["status"] == "ok" and not row["reason"] and sample_id not in seen, "duplicate/invalid sample")
        require(elapsed >= (1 if row["lane"] == "tail" else floors[attempt]), "batch below time floor")
        require(row["op_index"] == (str(pair) if row["lane"] == "tail" else ""), "invalid latency index")
        seen[sample_id] = True
        valid[(*identity, attempt, block, phase, pair)][row["side"]] = (elapsed, unit_count, reverse)
    require(set(rejected) <= set(seen), "rejected pair never completed")
    for ident, trial in rejected.items():
        if ident[-1] == "single":
            require(all(elapsed < floors[ident[3]] for elapsed in trial), "non-short absolute rejection")
        else:
            paired_key = (*ident[:-1], "b" if ident[-1] == "a" else "a")
            other = rejected.get(paired_key, [])
            require(len(trial) == len(other) and all(min(a, b) < floors[ident[3]]
                    for a, b in zip(trial, other, strict=True)), "partial pair rejection")
    attempts = set(floors)
    require({x[3] for x in valid} == (attempts if samples else set()), "missing or extra attempts")
    for ident, planned in plan.items():
        if planned["lane"] not in (lanes & {"timing", "tail"}):
            continue
        count = ints(planned["expected_pairs"])
        for attempt in attempts:
            paired = planned["comparator"] and planned["lane"] == "timing"
            phases = {"AA": count // 2, "XX": count // 2, "AX": count} if paired else {"absolute": count}
            for phase, size in phases.items():
                for pair in range(size):
                    values = valid.get((*ident, attempt, 0, phase, pair))
                    require(values is not None and set(values) == ({"a", "b"} if paired else {"single"}),
                            "missing planned timing pair")
    require(all(x[4] == 0 for x in valid), "unsupported extra process block")
    return valid


def verify_observations(plan, metrics, failures, lanes):
    seen = set()
    covered = set()
    for table, records in (("metrics", metrics), ("failures", failures)):
        for row in records:
            identity = key(row)
            require(identity in plan and row["lane"] in lanes and row["attempt"] == "0"
                    and row["build_id"] == plan[identity]["build_id"], "unexpected observation")
            require((table == "failures") == (row["lane"] == "failure"), "observation in wrong table")
            covered.add(identity)
            if table == "metrics":
                unique = (*identity, row["implementation"], row["stage"], row["metric"], row["index"])
                require(row["quality"] in {"exact", "sampled", "estimated"}, "unknown observation quality")
                require(row["unit"] and row["metric"] and row["stage"], "unclassified observation")
                ints(row["index"])
                if row["status"] == "ok":
                    ints(row["value"])
                    require(not row["reason"], "successful observation with failure reason")
                else:
                    require(row["status"] == "unsupported" and row["reason"] and not row["value"],
                            "unsupported observation should not have a numeric value")
            else:
                unique = (*identity, row["step"], row["cause"])
                require(row["expected"] == "true" and row["cause"], "unexpected runtime refusal")
                for field in ("step", "completed", "returned", "live_before", "live_after", "digest"):
                    ints(row[field])
            require(unique not in seen, "duplicated observation")
            seen.add(unique)
    expected = {identity for identity in plan if identity[2] in lanes - {"timing", "tail"}}
    require(covered == expected, "missing planned observation")


def confidence(groups, stable_key):
    rng = random.Random(int.from_bytes(hashlib.sha256(stable_key.encode()).digest()[:8]))
    medians = sorted(statistics.median([rng.choice(group) for group in groups for _ in group])
                     for _ in range(10000))
    return medians[250], medians[9750]


def summarize(plan, valid, size, synthetic):
    groups = defaultdict(list)
    for (case, seed, lane, att, block, phase, pair), sides in sorted(valid.items()):
        if phase == "absolute":
            ns, units, _ = sides["single"]
            groups[(case, lane, att, phase)].append((seed, False, ns / units, None, None))
        else:
            a, au, reverse = sides["a"]
            b, bu, _ = sides["b"]
            groups[(case, lane, att, phase)].append((seed, reverse, (b * au) / (a * bu), a / au, b / bu))
    result = []
    noise = False
    cases = {(key[0], key[2]): row for key, row in plan.items()}
    control = {}
    for (case, lane, att, phase), rows in sorted(groups.items()):
        if phase in {"AA", "XX"}:
            stratified = defaultdict(list)
            for seed, reverse, ratio, *_ in rows:
                stratified[(seed, reverse)].append(ratio)
            low, high = confidence(list(stratified.values()), f"{case}:{lane}:{phase}")
            within = low >= 0.95 and high <= 1.05
            control[(case, lane, att, phase)] = within
            if att == 0 and not within:
                noise = True
    for (case, lane, att, phase), rows in sorted(groups.items()):
        unit = cases[(case, lane)]["unit"]
        raw = [value for _, _, value, *_ in rows]
        median = statistics.median(raw)
        mad = statistics.median(abs(x - median) for x in raw)
        common = dict(case_id=case, lane=lane, attempt=str(att), n=str(len(rows)), gate="not-applicable")
        if phase == "absolute":
            out = dict(common, metric="absolute", unit=f"ns/{unit}", median=str(median),
                       mad=str(mad), control="not-applicable", decision="absolute", method="median-mad-v1")
            result.append(out)
            if lane == "tail":
                ordered = sorted(raw)
                for label, q in (("p50", .5), ("p95", .95), ("p99", .99), ("p99.9", .999), ("max", 1)):
                    result.append(dict(out, metric=label, median=str(ordered[math.ceil(len(ordered)*q)-1]),
                                       mad="", method="nearest-rank-v1"))
            continue
        stratified = defaultdict(list)
        for seed, reverse, ratio, *_ in rows:
            stratified[(seed, reverse)].append(ratio)
        low, high = confidence(list(stratified.values()), f"{case}:{lane}:{phase}")
        stable = all(control.get((case, lane, att, p), False) for p in ("AA", "XX"))
        decision = "control"
        if phase == "AX":
            decision = ("synthetic" if synthetic else "not-applicable") if size == "smoke" else (
                "noise" if not stable else "pass" if high < 1.05 else "slow" if low >= 1.05 else "open")
        result.append(dict(common, metric=phase, unit="ratio", comparator=cases[(case, lane)]["comparator"],
                           median=str(median), mad=str(mad), ratio=str(median), low95=str(low), high95=str(high),
                           control="stable" if stable else "noise", decision=decision, method="paired-stratified-v1"))
        if phase == "AX":
            for label, index in (("reference", 3), ("candidate", 4)):
                values = [row[index] for row in rows]
                med = statistics.median(values)
                result.append(dict(common, metric=label, unit=f"ns/{unit}", median=str(med),
                                   mad=str(statistics.median(abs(x - med) for x in values)), method="median-mad-v1"))
    return result, noise


def commit_tables(path, run_id, tables, status):
    manifest = []
    for name, records in tables.items():
        filename = name + ".csv"
        rows = [dict(row, schema_version=SCHEMA, run_id=run_id) for row in records]
        table = path / filename
        write_table(table, ["schema_version", "run_id", *columns(name)], rows)
        manifest.append(dict(schema_version=SCHEMA, run_id=run_id, file=filename, rows=len(rows),
                             bytes=table.stat().st_size, sha256=digest(table), status="sealed"))
    manifest.append(dict(schema_version=SCHEMA, run_id=run_id, file="@", status=status))
    pending = path / "manifest.pending"
    write_table(pending, MANIFEST, manifest)
    if status == "complete":
        # Do not expose a completed run until its full offline checks succeed.
        verify_directory(path, "manifest.pending")
    pending.rename(path / "manifest.csv")


def verify_directory(path, manifest="manifest.csv", *, with_plan=False):
    checks = read_table(path / manifest, MANIFEST)
    require(checks and checks[-1]["file"] == "@" and checks[-1]["status"] == "complete", "run incomplete")
    run_id = checks[-1]["run_id"]
    require(re.fullmatch(r"[0-9a-f]{32}", run_id), "invalid run ID")
    require({p.name for p in path.iterdir()} == {manifest, *(f"{t}.csv" for t in TABLES)},
            "unexpected or missing result artifacts")
    tables = {}
    for row in checks:
        require(row["schema_version"] == SCHEMA and row["run_id"] == run_id, "manifest identity mismatch")
        if row is checks[-1]:
            continue
        filename = row["file"]
        name = filename.removesuffix(".csv")
        require(filename == name + ".csv" and name in TABLES and name not in tables
                and row["status"] == "sealed", "unexpected manifest record")
        local = path / filename
        require(local.is_file() and not local.is_symlink() and digest(local) == row["sha256"]
                and local.stat().st_size == ints(row["bytes"]), f"invalid digest or size in {filename}")
        entries = read_table(local, ["schema_version", "run_id", *columns(name)])
        require(len(entries) == ints(row["rows"]), f"invalid row count for {filename}")
        for entry in entries:
            require(entry.pop("schema_version") == SCHEMA and entry.pop("run_id") == run_id,
                    f"invalid table identity in {filename}")
        tables[name] = entries
    require(tables.keys() == TABLES.keys(), "partial result tables")

    def settings(scope, ident):
        result = {}
        for row in tables["run"]:
            if row["scope"] == scope and row["scope_id"] == ident:
                require(row["key"] not in result, "duplicated run metadata")
                result[row["key"]] = row["value"]
        return result

    effective = settings("protocol", "run")
    floors = {ints(key, 1): ints(value, minimum=1) for key, value in settings("floor", "ns").items()}
    require(set(floors) in ({0}, {0, 1}) and str(max(floors)) == effective["selected_attempt"],
            "invalid attempt metadata")
    require(floors.get(1, 2*floors[0]) == 2*floors[0], "invalid retry batch limit")
    lanes = set(effective["lanes"].split(",")) - {""}
    require(lanes <= LANES, "unexpected lanes in manifest")
    plan = plan_index(tables["plan"])
    check_rows(plan, tables["checks"])
    values = validated_samples(plan, tables["samples"], floors, lanes)
    verify_observations(plan, tables["metrics"], tables["failures"], lanes)
    expected_summary, _ = summarize(plan, values, effective["size"], effective["synthetic"] == "true")
    normalized = [{k: row.get(k, "") for k in columns("summary")} for row in expected_summary]
    require(normalized == tables["summary"], "summary does not match raw samples")
    if with_plan:
        return run_id, effective["policy"], plan
    return run_id


def align_plans(left_path, right_path):
    left_id, left_policy, left = verify_directory(left_path, with_plan=True)
    right_id, right_policy, right = verify_directory(right_path, with_plan=True)
    require(left and left_policy == right_policy, "empty workload or different policies")
    missing = sorted(left.keys() - right.keys())
    extra = sorted(right.keys() - left.keys())
    require(not missing and not extra, f"workload keys differ: only left={missing[:5]}; only right={extra[:5]}")
    fields = ("items", "setup", "allocator", "comparator", "unit", "units_per_iter",
              "trace_digest", "expected_digest", "expected_pairs", "size")
    for workload_key in sorted(left):
        different = [field for field in fields if left[workload_key][field] != right[workload_key][field]]
        require(not different, f"{workload_key}: different {', '.join(different)}")
    return left_id, right_id, left_policy, len(left)


def run_suite(args):
    notes = []
    with window(args, False, notes, "metadata"):
        matches = [p for p in metadata(args) if p["package"] == args.package
                   and (args.bench is None or args.bench == p["target"])
                   and (args.variant is None or args.variant == p["variant"])]
    require(len(matches) == 1, "use list and identify one -p / --bench / --variant")
    suite = matches[0]
    synthetic = suite.get("synthetic", False)
    require(synthetic == (args.command == "self-test"), "synthetic fixture only through self-test")
    args.part = args.part or suite["parts"][0]
    validate_request(args, suite, notes)
    output = make_output(args.out)
    run_id = uuid.uuid4().hex
    tables = {name: [] for name in TABLES}
    tables["run"] = notes
    lanes = set(args.requested_lanes)
    add(notes, "protocol", "run", "lanes", ",".join(sorted(lanes)), "resolved")
    add(notes, "protocol", "run", "size", args.size, "resolved")
    add(notes, "protocol", "run", "synthetic", str(synthetic).lower(), "registry")
    add(notes, "protocol", "run", "policy", suite["policy"], "registry")
    print(f"benchmark {suite['package']}/{suite['target']}:{suite['variant']} "
          f"{args.size} cpu={args.pin} batch={args.batch_ms}ms warmup={args.warmup_ms}ms "
          f"seeds={args.seeds} pairs/seed={args.pairs_per_seed}; out={output}", flush=True)
    try:
        with tempfile.TemporaryDirectory(prefix="allocx-bench-") as temp:
            scratch = Path(temp)
            with window(args, False, notes, "build"):
                fingerprint = source_fingerprint()
                binary = build(args, suite, scratch, notes)
                add(notes, "build", "native", "source_sha256", fingerprint, "files")
                add(notes, "build", "native", "driver_sha256", digest(ROOT / "scripts/bench.py"), "file")
            with window(args, True, notes, "prepare"):
                planned = invoke(args, binary, scratch, "plan", "plan", 0)
                tables["plan"] = [dict(r, package=suite["package"], target=suite["target"],
                                       variant=suite["variant"], part=args.part, size=args.size, build_id="native")
                                  for r in planned]
                plan = plan_index(tables["plan"])
                expected_cases = suite.get("part_cases", {}).get(args.part, suite["cases"])
                require(set(r["case_id"] for r in planned) == set(expected_cases), "actual case IDs differ from registry")
                requirements = suite.get("case_lanes")
                if requirements is not None:
                    declared = {(case, lane) for case in expected_cases for lane in requirements[case]}
                    require({(r["case_id"], r["lane"]) for r in planned} == declared,
                            "planned case/lanes differ from registry")
                require(all({int(p["seed"]) for p in planned if p["case_id"] == ident and p["lane"] == lane} ==
                            set(args.seeds) for ident, lane in {(r["case_id"], r["lane"]) for r in planned}),
                        "planned cases do not share expected seeds")
                require({r["lane"] for r in planned} <= set(suite["lanes"]) and
                        lanes <= {r["lane"] for r in planned}, "lane coverage differs from registry/request")
                tables["checks"] = invoke(args, binary, scratch, "verify", "checks", 0)
                check_rows(plan, tables["checks"])
            floors = {0: args.batch_ms * 1_000_000}
            for attempt in range(2):
                with window(args, True, notes, f"samples-{attempt}"):
                    for stage in args.requested_lanes:
                        if attempt and stage not in {"timing", "tail"}:
                            continue
                        table = "samples" if stage in {"timing", "tail"} else "failures" if stage == "failure" else "metrics"
                        entries = invoke(args, binary, scratch, stage, table, attempt)
                        if table == "samples":
                            entries = [dict(r, attempt=str(attempt), block="0") for r in entries]
                        else:
                            entries = [dict(r, attempt=str(attempt), build_id="native") for r in entries]
                        tables[table].extend(entries)
                with window(args, False, notes, f"reduce-{attempt}"):
                    valid = validated_samples(plan, tables["samples"], floors, lanes)
                    tables["summary"], noise = summarize(plan, valid, args.size, synthetic)
                    if not noise or attempt or args.size == "smoke" or args.batch_ms > 30_000:
                        break
                    args.batch_ms *= 2
                    floors[1] = args.batch_ms * 1_000_000
            for attempt, floor in floors.items():
                add(notes, "floor", "ns", str(attempt), floor, "resolved")
            add(notes, "protocol", "run", "selected_attempt", str(max(floors)), "resolved")
            verify_observations(plan, tables["metrics"], tables["failures"], lanes)
            require(source_fingerprint() == fingerprint, "source inputs changed during measurement")
        commit_tables(output, run_id, tables, "complete")
    except BaseException as exc:
        (output / "diagnostic.txt").write_text(f"{type(exc).__name__}: {exc}\n", encoding="utf-8")
        if not (output / "manifest.csv").exists():
            commit_tables(output, run_id, tables, "failed")
        raise
    if synthetic:
        self_checks(output, args)
    print(f"{run_id}: complete")


def self_checks(output, args):
    with tempfile.TemporaryDirectory(prefix="allocx-bench-check-") as path:
        scratch = Path(path)
        clone = scratch / "corrupt"
        shutil.copytree(output, clone)
        with (clone / "samples.csv").open("a", encoding="utf-8") as file:
            file.write("corrupt\n")
        try:
            verify_directory(clone)
        except InputError:
            pass
        else:
            raise RuntimeError("integrity self-test accepted corruption")

        invalid = scratch / "unsealed"
        invalid.mkdir()
        unchecked = {
            name: read_table(output / f"{name}.csv", ["schema_version", "run_id", *columns(name)])
            for name in TABLES
        }
        unchecked["samples"] = [row for row in unchecked["samples"]
                                if not (row["phase"] == "AX" and row["pair"] == "0" and row["side"] == "b")]
        try:
            commit_tables(invalid, uuid.uuid4().hex, unchecked, "complete")
        except InputError:
            require(not (invalid / "manifest.csv").exists(), "unverified result published as complete")
        else:
            raise RuntimeError("seal self-test accepted an incomplete pair")

        try:
            make_output(output)
        except InputError:
            pass
        else:
            raise RuntimeError("output freshness self-test failed")

        me = str(Path(__file__).resolve())
        cmd = [sys.executable, me, "_lock-test", "--lock", str(lock_path(args)), "--timeout-s", "1"]
        with window(args, False, [], "lock-self-check"):
            # A second process requesting exclusive use must not enter.
            audit = subprocess.run(cmd, capture_output=True, text=True, check=False, timeout=5)
            require(audit.returncode == 1 and "acquisition timed out" in audit.stderr, "exclusive lock self-test failed")
        child(cmd, limit=5)

        with window(args, False, [], 'package-self-check'):
            package_boundary(scratch, args.timeout_s)

        shard = scratch / "edge"
        header = ["text", "integer", "missing"]
        data = [dict(text='quoted,"value"\nline', integer=str(LIMIT), missing="")]
        write_table(shard, header, data)
        require(read_table(shard, header) == data, "CSV edge-case round-trip failed")

        signal_check(scratch, args)

        try:
            child([sys.executable, "-c", "import time; time.sleep(30)"], limit=.05)
        except subprocess.TimeoutExpired:
            pass
        else:
            raise RuntimeError("child timeout did not fire")


def signal_check(scratch, args):
    pidfile = scratch / "timed-child"
    # The parent's existence check is the readiness signal. Publish the closed
    # PID file atomically so the parent cannot read it between open and write.
    pidcode = (
        "import os,sys,time;from pathlib import Path;"
        "ready=Path(sys.argv[1]);pending=ready.with_suffix('.pending');"
        "pending.write_text(str(os.getpid()),encoding='ascii');"
        "pending.replace(ready);time.sleep(30)"
    )
    wrapper = (
        "import runpy,sys,types;"
        "m=runpy.run_path(sys.argv[1]);m['install_signals']();"
        "args=types.SimpleNamespace(lock=sys.argv[2],timeout_s=5);"
        "\nwith m['window'](args,True,[],'signal-check'):\n "
        "m['child']([sys.executable,'-c',sys.argv[3],sys.argv[4]],limit=30)\n"
    )
    test_lock = scratch / "signal-test.lock"
    cmd = [sys.executable, "-c", wrapper, str(Path(__file__).resolve()), str(test_lock), pidcode, str(pidfile)]
    with subprocess.Popen(cmd, stderr=subprocess.PIPE, start_new_session=True) as probe:
        try:
            until = time.monotonic() + 5
            while not pidfile.exists() and probe.poll() is None and time.monotonic() < until:
                time.sleep(.02)
            require(pidfile.is_file(), "signal test timed child failed to start")
            pid = ints(pidfile.read_text(), minimum=1)
            probe.send_signal(signal.SIGTERM)
            _, error = probe.communicate(timeout=5)
            require(probe.returncode and b"signal" in error, "controller did not handle SIGTERM")
            require(not Path(f"/proc/{pid}").exists(), "timed child survived controller SIGTERM")
            other = argparse.Namespace(lock=test_lock, timeout_s=args.timeout_s)
            with window(other, True, [], "signal-reclaim"):
                pass
        finally:
            if probe.poll() is None:
                probe.kill()
                probe.wait()



def package_boundary(scratch, timeout):
    fixture = scratch / "publishable"
    (fixture / "src").mkdir(parents=True)
    (fixture / "benches").mkdir()
    manifest = fixture / "Cargo.toml"
    manifest.write_text(
        '[package]\nname = "bench-package-probe"\nversion = "0.1.0"\nedition = "2024"\n'
        'autobenches = false\nexclude = ["/benches/**"]\n'
        f'[dev-dependencies]\nallocx-bench = {{ path = {json.dumps(str(ROOT / "crates/allocx-bench"))} }}\n'
        '[[bench]]\nname = "smoke"\npath = "benches/smoke.rs"\nharness = false\n',
        encoding="utf-8",
    )
    (fixture / "src/lib.rs").write_text("#![no_std]\n", encoding="utf-8")
    (fixture / "benches/smoke.rs").write_text(
        "fn main() { let _ = allocx_bench::Stage::Identity.name(); }\n", encoding="utf-8",
    )
    env = dict(os.environ, CARGO_TARGET_DIR=str(scratch / "package-target"))
    child(["cargo", "bench", "--offline", "--manifest-path", str(manifest), "--bench", "smoke", "--no-run"],
          limit=timeout, env=env)
    child(["cargo", "package", "--offline", "--allow-dirty", "--manifest-path", str(manifest)],
          limit=timeout, env=env)
    archive = Path(env["CARGO_TARGET_DIR"]) / "package/bench-package-probe-0.1.0.crate"
    with tarfile.open(archive) as package:
        names = package.getnames()
        require(not any("/benches/" in name for name in names), "bench was packaged")
        normalized = package.extractfile("bench-package-probe-0.1.0/Cargo.toml")
        require(normalized is not None, "missing packaged manifest")
        with normalized:
            text = normalized.read().decode()
        require("[[bench]]" not in text and "[dev-dependencies.allocx-bench]" not in text,
                "packaged target still depends on unpublished helper")


def guest_observations(metrics, reader, target):
    expected = {"reader_node": reader, "target_node": target, "observed_node": target}
    trials = {}
    for row in metrics:
        if (row["case_id"], row["lane"], row["implementation"], row["stage"]) != (
                "numa.guest.remote-read.v1", "metrics", "allocx-numa", "remote-read"):
            continue
        label = row["metric"]
        if label not in expected:
            continue
        index = ints(row["index"], 5, 1)
        require(row["seed"] == "1" and row["status"] == "ok" and ints(row["value"]) == expected[label],
                f"guest placement differs: reader={reader}, target={target}, trial={index}, metric={label}")
        require((index, label) not in trials, "duplicate guest placement observation")
        trials[index, label] = True
    require(trials.keys() == {(trial, label) for trial in range(1, 6) for label in expected},
            "guest placement requires five complete verified trials per direction")
    return len(trials) // len(expected)


def guest_run_name(reader, target):
    return f"reader-{reader}-target-{target}"


def verified_guest_run(path, reader, target):
    require(path.is_dir() and not path.is_symlink(), "missing sealed NUMA guest run")
    verify_directory(path)
    metrics = read_table(path / "metrics.csv", ["schema_version", "run_id", *columns("metrics")])
    return guest_observations(metrics, reader, target)


def guest_measure(args):
    out = make_output(args.out)
    allowed = set(os.sched_getaffinity(0))
    topology = {}
    for node in sorted(Path("/sys/devices/system/node").glob("node[0-9]*")):
        cpus = allowed.intersection(cpulist(host_file(node / "cpulist")))
        if cpus:
            topology[int(node.name[4:])] = min(cpus)
    require(len(topology) >= 2, "NUMA suite requires two nodes with allowed CPUs")
    rows = []
    print(child(["numactl", "--hardware"], limit=args.timeout_s), end="")
    for reader, cpu in topology.items():
        for target in topology:
            if target == reader:
                continue
            run = out / guest_run_name(reader, target)
            command = ["numactl", f"--physcpubind={cpu}", f"--membind={target}",
                       sys.executable, str(ROOT / "scripts/bench.py"), "run", "-p", "allocx-numa",
                       "--bench", "numa_ops", "--variant", "placement", "--part", "guest",
                       "--size", "smoke", "--lanes", "metrics", "--cpu", str(cpu), "--seed", "1",
                       "--param", f"target-node={target}", "--param", f"reader-node={reader}",
                       "--timeout-s", str(args.timeout_s), "--out", str(run)]
            print(child(command, limit=args.timeout_s), end="")
            trials = verified_guest_run(run, reader, target)
            rows.append(dict(reader_node=reader, reader_cpu=cpu, target_node=target, trials=trials,
                             status="ok", scope="qemu-guest-functionality-only"))
    write_table(out / "numa-guest.csv", GUEST_COLUMNS, rows)


def save_guest_evidence(observations, out):
    summary = observations / "numa-guest.csv"
    rows = read_table(summary, GUEST_COLUMNS)
    pairs = set()
    verified = []
    for row in rows:
        reader, target = ints(row["reader_node"]), ints(row["target_node"])
        require(reader != target and (reader, target) not in pairs
                and row["status"] == "ok" and row["scope"] == "qemu-guest-functionality-only",
                "unexpected NUMA guest direction report")
        pairs.add((reader, target))
        run = observations / guest_run_name(reader, target)
        require(verified_guest_run(run, reader, target) == ints(row["trials"]), "incorrect guest trial count")
        verified.append(run)
    require(pairs and {(target, reader) for reader, target in pairs} == pairs,
            "guest did not report both directions")
    for run in verified:
        shutil.copytree(run, out / run.name)
    shutil.copy2(summary, out / summary.name)


def numa_guest(args):
    out = make_output(args.out)
    toolchain = os.environ.get("ALLOCX_NUMA_TOOLCHAIN", "1.100.1")
    require(LABEL.fullmatch(toolchain), "invalid NUMA toolchain")
    notes = []
    with tempfile.TemporaryDirectory(prefix="allocx-numa-") as temp:
        tmp = Path(temp)
        results = tmp / "results"
        results.mkdir(mode=0o777)
        (results / "toolchain").write_text(toolchain + "\n", encoding="utf-8")
        for key, value in {
            "nixpkgs-revision": os.environ.get("ALLOCX_NIXPKGS_REVISION", "unavailable"),
            "nixpkgs-nar-hash": os.environ.get("ALLOCX_NIXPKGS_NAR_HASH", "unavailable"),
            "qemu-accelerator": "kvm-with-tcg-fallback",
        }.items():
            (results / key).write_text(value + "\n", encoding="utf-8")
        link = tmp / "vm"
        with window(args, False, notes, "numa-build"):
            child(["nix", "build", f"path:{ROOT}#numa-qemu-vm", "--no-update-lock-file",
                   "--no-write-lock-file", "--out-link", str(link)], limit=args.timeout_s)
        env = dict(os.environ, ALLOCX_NUMA_WORKSPACE=str(ROOT), ALLOCX_NUMA_RESULTS=str(results), NIX_DISK_IMAGE="")
        try:
            with window(args, True, notes, "numa-guest"):
                with (out / "numa-qemu-console.log").open("x", encoding="utf-8") as console:
                    child([str(link / "bin/run-allocx-numa-qemu-vm")], env=env, limit=args.timeout_s, output=console)
        finally:
            for filename in ("vm.log", "exit-code"):
                old = results / filename
                if old.is_file():
                    shutil.copy2(old, out / filename)
        require(host_file(out / "exit-code") == "0", "NUMA guest did not report success")
        save_guest_evidence(results / "observations", out)
        write_table(out / "windows.csv", columns("run"), notes)


def bounded(minimum, maximum):
    def convert(string):
        try:
            return ints(string, maximum, minimum)
        except InputError as exc:
            raise argparse.ArgumentTypeError(str(exc)) from exc
    return convert


def CLI():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for command in ("list", "verify", "align", "self-test", "run", "numa-guest", "_numa-measure", "_lock-test"):
        sub = commands.add_parser(command)
        sub.add_argument("--timeout-s", type=bounded(1, 7200), default=1800)
        sub.add_argument("--lock")
        if command == "verify":
            sub.add_argument("--input", required=True, type=Path)
        if command == "align":
            sub.add_argument("--left", required=True, type=Path)
            sub.add_argument("--right", required=True, type=Path)
        if command in {"numa-guest", "_numa-measure", "self-test", "run"}:
            sub.add_argument("--out", required=True, type=Path)
        if command not in {"self-test", "run"}:
            continue
        sub.add_argument("-p", "--package", required=command == "run", default="allocx-bench")
        sub.add_argument("--bench")
        sub.add_argument("--variant")
        sub.add_argument("--part")
        sub.add_argument("--lanes")
        sub.add_argument("--size", choices=("smoke", "small", "full"), default="smoke" if command == "self-test" else "small")
        sub.add_argument("--seed")
        sub.add_argument("--warmup-ms", type=bounded(0, 60000))
        sub.add_argument("--batch-ms", type=bounded(1, 60000))
        sub.add_argument("--pairs", type=bounded(1, 8192))
        sub.add_argument("--threads", type=bounded(1, 1024), default=1)
        sub.add_argument("--cpu", type=bounded(0, 262143))
        sub.add_argument("--cpus")
        sub.add_argument("--items", type=bounded(1, 2**63 - 1))
        sub.add_argument("--llc-bytes", type=bounded(1, 2**63 - 1))
        sub.add_argument("--memory-bytes", type=bounded(1, 2**63 - 1))
        sub.add_argument("--param", action="append", default=[])
    return parser.parse_args()


def main():
    args = CLI()
    if args.command == "verify":
        run_id = verify_directory(args.input)
        print(f"{run_id}: verified")
    elif args.command == "align":
        left, right, policy, count = align_plans(args.left, args.right)
        print(f"{left} and {right}: {count} workload rows aligned under {policy}; timings remain independent")
    elif args.command == "list":
        with window(args, False, [], "metadata"):
            suites = metadata(args)
            for item in suites:
                print(f"{item['package']}:{item['target']} {item['variant']} "
                      f"parts={','.join(item['parts'])} lanes={','.join(item['lanes'])}")
            packages = {item["package"] for item in suites if not item.get("synthetic", False)}
            print(f"{len(packages)} packages with native benchmark suites; "
                  "the synthetic fixture runs only via self-test.")
    elif args.command == "numa-guest":
        numa_guest(args)
    elif args.command == "_numa-measure":
        guest_measure(args)
    elif args.command == "_lock-test":
        with window(args, True, [], "lock-self-check-worker"):
            pass
    else:
        require(args.command != "self-test" or args.size == "smoke", "self-test is only synthetic smoke")
        run_suite(args)



def install_signals():
    def interrupt(signum, frame):
        del frame
        signal.signal(signum, signal.SIG_IGN)
        raise RuntimeError(f"interrupted by signal {signum}")

    signal.signal(signal.SIGTERM, interrupt)
    signal.signal(signal.SIGHUP, interrupt)


if __name__ == "__main__":
    install_signals()
    try:
        main()
    except (InputError, KeyError, csv.Error) as exc:
        print(f"benchmark input/validation: {exc}", file=sys.stderr)
        sys.exit(2)
    except (OSError, RuntimeError, subprocess.SubprocessError, KeyboardInterrupt) as exc:
        print(f"benchmark run failed: {exc}", file=sys.stderr)
        sys.exit(1)

"""Local execution boundary. No checkout, document or feature mutation for measurements."""

import csv
import datetime as dt
import fcntl
import hashlib
import io
import json
import os
import platform
import shutil
import subprocess
import tarfile
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FEATURES = {"swiss": "hash", "swiss-simd": "hash-simd", "chained": "hash-tpht"}
HASH_FEATURES = {"swiss": set(), "swiss-simd": {"simd"}, "chained": {"tpht-chained"}}
BENCH = Path("crates/allocx/benches/hash_collections")


def now():
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds")


def command(*cmd, cwd=ROOT):
    return subprocess.check_output(cmd, cwd=cwd, text=True).strip()


def rev(commit):
    return command("git", "rev-parse", "--verify", "--end-of-options", commit + "^{commit}")


def digest(b):
    return hashlib.sha256(b).hexdigest()


def fingerprint(root, paths):
    h = hashlib.sha256()
    for path in sorted(paths):
        h.update(str(path.relative_to(root)).encode() + b"\0")
        data = path.read_bytes()
        if path == root / "crates/allocx/Cargo.toml":
            # Hosted targets do not change the production implementation.
            data = data.split(b"[[bench]]")[0].rstrip()
        h.update(hashlib.sha256(data).digest())
    return h.hexdigest()


def implementation(root):
    paths = [root / name for name in ("Cargo.lock", "Cargo.toml")]
    for crate in ("allocx-core", "allocx-hash", "allocx-testkit", "allocx-quota", "allocx"):
        base = root / "crates" / crate
        paths.append(base / "Cargo.toml")
        paths.extend((base / "src").rglob("*.rs"))
    return fingerprint(root, paths)


def driver():
    p = ROOT / BENCH
    return fingerprint(ROOT, [
        p.with_suffix(".rs"), *p.glob("*.rs"),
        ROOT / "scripts/bench-hash.py", ROOT / "scripts/bench-tree.py", *Path(__file__).resolve().parent.glob("*.py"),
        *sorted((ROOT / "crates/allocx-hash/examples").glob("*.rs")),
    ])


def archive(destination, commit):
    # A private, disposable snapshot. No worktree ref, index or baseline checkout writes.
    tar = subprocess.check_output(
        ["git", "archive", commit, "Cargo.toml", "Cargo.lock", "crates", "docs/safety"], cwd=ROOT)
    with tarfile.open(fileobj=io.BytesIO(tar)) as files:
        files.extractall(destination, filter="data")
    source = implementation(destination)
    p = destination / BENCH
    shutil.copyfile((ROOT / BENCH).with_suffix(".rs"), p.with_suffix(".rs"))
    shutil.copytree(ROOT / BENCH, p, dirs_exist_ok=True)
    for name in ("replay.rs", "rehash.rs"):
        path = Path("crates/allocx-hash/examples") / name
        shutil.copyfile(ROOT / path, destination / path)
    package = destination / "crates/allocx/Cargo.toml"
    if 'name = "hash_collections"' not in package.read_text():
        with package.open("a") as f:
            f.write('\n[[bench]]\nname = "hash_collections"\nharness = false\nrequired-features = ["hash"]\n')
    return source


def memory_limit():
    limits = []
    path = Path("/proc/meminfo")
    if path.exists():
        limits.extend(int(line.split()[1]) * 1024 for line in path.read_text().splitlines()
                      if line.startswith("MemAvailable:"))
    cg = Path("/sys/fs/cgroup")
    try:
        cap = (cg / "memory.max").read_text().strip()
        if cap != "max":
            limits.append(max(0, int(cap) - int((cg / "memory.current").read_text())))
    except OSError:
        pass
    return min(limits) if limits else None


def llc(cpu):
    cache = Path(f"/sys/devices/system/cpu/cpu{cpu}/cache")
    sizes = []
    for entry in cache.glob("index*"):
        if (entry / "type").read_text().strip() not in ("Data", "Unified"):
            continue
        level = int((entry / "level").read_text())
        if level < 3:
            continue
        size = (entry / "size").read_text().strip()
        factor = {"K": 1024, "M": 1024**2, "G": 1024**3}.get(size[-1], 1)
        sizes.append((level, int(size[:-1] if factor != 1 else size) * factor))
    return max(sizes)[1] if sizes else None


def siblings(cpu, path):
    if path.is_file():
        return path.read_text().strip()
    # Some containers expose /proc but not the topology hierarchy in sysfs.
    source = Path("/proc/cpuinfo")
    if source.is_file():
        cores = {}
        for block in source.read_text().strip().split("\n\n"):
            info = dict((a.strip(), b.strip()) for a, _, b in (line.partition(":") for line in block.splitlines()))
            if {"processor", "physical id", "core id"} <= info.keys() and info["processor"].isdigit():
                cores[int(info["processor"])] = (info["physical id"], info["core id"])
        if cpu in cores:
            return ",".join(str(i) for i in sorted(cores) if cores[i] == cores[cpu])
    return None


def machine(cpu):
    path = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
    label = platform.processor()
    info = Path("/proc/cpuinfo")
    if info.exists():
        label = next((x.split(":", 1)[1].strip() for x in info.read_text().splitlines()
                      if x.startswith("model name")), label)
    flags = {k: v for k, v in os.environ.items()
             if k.startswith("CARGO_PROFILE_") or k in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET")}
    return dict(cpu=cpu, model=label, smt=siblings(cpu, path),
                kernel=platform.release(), machine=platform.machine(), llc=llc(cpu),
                rustc=command("rustc", "-vV"), cargo=command("cargo", "--version"),
                profile="release", flags=flags, python=platform.python_version(),
                allocator="System, exact request", threads=1, pmu="unsupported/not collected")


@contextmanager
def window(args, exclusive):
    args.lock.parent.mkdir(parents=True, exist_ok=True)
    with args.lock.open("a") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH)
        info = {"begin": now(), "exclusive": exclusive, "cpu": args.cpu,
                "load_start": os.getloadavg(), "path": str(args.lock)}
        print("timing" if exclusive else "build/verify", info["begin"], flush=True)
        try:
            yield
        finally:
            info.update(end=now(), load_end=os.getloadavg())
            with (args.output_dir / "windows.jsonl").open("a") as f:
                print(json.dumps(info), file=f)
            fcntl.flock(handle, fcntl.LOCK_UN)


def program(args, root, variant, mode):
    example = mode in ("rehash", "replay")
    package = "allocx-hash" if example else "allocx"
    name = mode if example else "hash_collections"
    audit = mode == "profile"
    requested = "tpht-chained,diagnostics" if example else FEATURES[args.backend]
    if mode == "collect":
        requested += ",panic-api"
    if audit:
        requested += ",hash-diagnostics,quota"
    family = variant if variant == "candidate" else f"baseline-{args.baseline}"
    target = args.target / family / args.backend / ("historical" if example else mode)
    cmd = ["cargo", "build", "--locked", "--release", "--no-default-features",
           "--target-dir", str(target), "-p", package, "--message-format=json-render-diagnostics",
           "--example" if example else "--bench", name, "--features", requested]
    try:
        output = command(*cmd, cwd=root)
    except subprocess.CalledProcessError as exc:
        raise RuntimeError(f"{variant}/{mode}: incompatible manifest or build; "
                           f"required features {requested}, no substitute workload") from exc
    artifacts = [json.loads(line) for line in output.splitlines() if line.startswith("{")]
    artifacts = [a for a in artifacts if a["reason"] == "compiler-artifact"]
    paths = [a["executable"] for a in artifacts if a["target"]["name"] == name and a["executable"]]
    impl = [a for a in artifacts if a["target"]["name"] == "allocx_hash"]
    if len(paths) != 1 or len(impl) != 1:
        raise ValueError(f"missing or ambiguous Cargo artifacts: {variant}/{name}")
    features = set(impl[0]["features"]) - {"default"}
    binary = Path(paths[0])
    if not example:
        required = HASH_FEATURES[args.backend] | ({"diagnostics"} if audit else set())
        if mode == "collect":
            required = required | {"panic-api"}
        info = command(binary, "identity")
        identity = (f"backend={args.backend} diagnostics={str(audit).lower()} quota={str(audit).lower()}"
                    f" panic_api={str(mode == 'collect').lower()} simd={str(args.backend == 'swiss-simd').lower()}")
        if features != required or identity != info:
            raise ValueError(f"unsupported or contaminated build: {info}, {features}")
    elif features != {"tpht-chained", "diagnostics"}:
        raise ValueError("unexpected legacy example features")
    # Copy under the private run directory. A later Cargo invocation cannot replace this executable.
    private = args.bin_dir / f"{variant}-{mode}"
    shutil.copy2(binary, private)
    args.builds[private.name] = dict(binary=digest(private.read_bytes()), features=sorted(features),
                                     requested=requested, cargo=cmd)
    return private


def rows(path):
    with path.open(newline="") as f:
        reader = csv.DictReader(f)
        if not reader.fieldnames or len(set(reader.fieldnames)) != len(reader.fieldnames):
            raise ValueError(f"invalid CSV header: {path}")
        data = list(reader)
    if not data or any(None in r or None in r.values() for r in data):
        raise ValueError(f"invalid rows in {path}")
    return data


def execute(args, binary, name, *params):
    dst = args.output_dir / (name + ".csv")
    with dst.open("x") as f:
        subprocess.run(["taskset", "-c", str(args.cpu), binary, *map(str, params)],
                       stdout=f, cwd=ROOT, check=True)
    return rows(dst)


def save(path, data):
    with path.open("x") as f:
        json.dump(data, f, sort_keys=True, indent=2, ensure_ascii=False, allow_nan=False)
        print(file=f)

"""Independent checks on the Rust driver's frozen catalog and observation lanes."""

import itertools
import re
from collections import Counter, defaultdict

SCALES = (750, 875, 950)
KINDS = ("map", "set")
SIDES = ("std", "allocx")
FAILURES = {"observe": "ok", "exact": "ok", "S-1": "denied", "M-1": "denied",
            "O-1": "denied", "two-block": "denied", "fail-new": "upstream", "fail-scratch": "upstream"}


def require(test, message):
    if not test:
        raise ValueError(message)


def manifest(part, backend, size):
    """Do not let a missing workload silently improve the denominator."""
    cells = {}
    if part in ("core", "all"):
        for kind, scale in itertools.product(KINDS, SCALES):
            ops = ["Hit", "Miss", "Churn"]
            if scale == 875:
                ops += ["Scan", "Repeat", "Reserve", "Grow"]
            n = size * scale // 1000
            for name in ops:
                cells[f"core.{kind}.{name}.{scale}"] = (n, n)
    n = min(4096, max(128, size))
    if part in ("layout", "all"):
        for key in ("u32", "u64"):
            cells[f"layout.set.{key}"] = (n, n)
            for width in (4, 8, 32, 256):
                cells[f"layout.map.{key}.v{width}"] = (n, n)
        extra = ["map.u64.align128", "builder.mix24", "builder.low8", "builder.tag", "builder.random",
                 "pattern.hot", "pattern.mixed", "pattern.hot-cold"]
        if backend != "chained":
            extra.extend(["map.k32.v8", "map.borrowed-str", "map.expensive-eq"])
        for key in extra:
            cells["layout." + key] = (n, n)
        cells["layout.builder.constant"] = (128, 128)
    if part in ("api", "all"):
        for kind, key in itertools.product(KINDS, ("0", "1", "13", "14", "15", "123", "124", "256", "work")):
            cells[f"collect.{kind}.{key}"] = (n if key == "work" else int(key), 1)
        for name, width, pct in itertools.product(("many", "disjoint"), (0, 1, 4, 8, 16, 32), (0, 50, 100)):
            if width or pct == 0:
                cells[f"api.map.{name}.{width}.{pct}"] = (n, n // max(1, width))
        for name in ("intersect", "union", "diff", "sym", "subset", "disjoint", "prefix"):
            for k, pct in itertools.product((1, 16), (0, 50, 100)):
                cells[f"api.set.{name}.{k}.{pct}"] = (n, 1)
        for name in ("get-mut", "remove-entry", "entry-hit", "entry-miss", "iter-mut",
                     "retain-1", "retain-10", "retain-90", "clear-refill", "shrink"):
            cells["api.map." + name] = (n, n)
        for name in ("take", "remove", "contains", "extract-first", "consume-first", "clone", "drop",
                     "extend", "from-iter"):
            cells["api.set." + name] = (n, 1 if name.endswith("first") else n)
    return cells


def check_plan(rows, args):
    catalog = manifest(args.part, args.backend, args.size)
    expected = set(itertools.product(catalog, args.seeds))
    for r in rows:
        key = r["id"], int(r["seed"])
        require(key in expected, f"duplicate or unknown id/seed {key}")
        expected.remove(key)
        require(catalog[key[0]] == (int(r["n"]), int(r["units"])), f"work mismatch {key}")
        require(all(re.fullmatch("[0-9a-f]{16}", r[k]) for k in ("digest", "signature")),
                f"invalid digest {key}")
    require(not expected, f"missing verify entries: {sorted(expected)[:3]}")


def timing(rows, frozen, cycles, floor):
    plan = {(r["id"], r["seed"]): r for r in frozen}
    out = defaultdict(dict)
    counts = {"AA": 2 * cycles, "XX": 2 * cycles, "AX": 4 * cycles}
    for r in rows:
        item = r["id"], r["seed"]
        require(item in plan, f"unexpected id or seed {item}")
        require(all(r[k] == plan[item][k] for k in ("n", "units", "signature")), f"trace changed {item}")
        phase, index = r["phase"], int(r["index"])
        require(phase in counts and 0 <= index < counts[phase], f"unknown sample {item}")
        require(r["order"] == ("AB" if index % 2 == 0 else "BA"), f"unbalanced order {item}")
        key = phase, r["seed"], index
        cell = out[r["id"]]
        require(key not in cell, f"duplicate sample {item}/{key}")
        a, b = int(r["a_ns"]), int(r["b_ns"])
        ra, rb = int(r["ra"]), int(r["rb"])
        require(min(a, b) >= floor and min(ra, rb) > 0 and 0 <= int(r["retries"]) < 12,
                f"invalid batch {item}/{key}")
        cell[key] = a / (ra * int(r["units"])), b / (rb * int(r["units"]))
    require(len(rows) == sum(counts.values()) * len(plan), "missing timing samples")
    return out


def space(rows, frozen, sizing=False):
    expected = {(r["id"], r["seed"], side): r for r in frozen for side in SIDES}
    for r in rows:
        key = r["id"], r["seed"], r["side"]
        require(key in expected, f"unexpected profile {key}")
        match = expected.pop(key)
        require(r["n"] == match["n"] and (sizing or r["signature"] == match["signature"]),
                f"profile mismatch {key}")
        require(int(r["peak"]) >= max(int(r[k]) for k in ("maximum", "initial_peak", "live", "clear_live")),
                "peak smaller than requests")
        require(int(r["live"]) > 0 and int(r["capacity"]) >= int(r["n"]) and r["post_drop"] == "0"
                and r["calls"] == r["releases"], f"invalid allocation accounting {key}")
        if r["side"] == "std":
            require(not r["slots"] and not r["control"], "do not invent std geometry")
        else:
            require(int(r["slots"]) >= int(r["capacity"]) and 0 < int(r["control"]) <= int(r["live"]),
                    f"invalid geometry {key}")
        indices = [int(x) for x in r["insert_events"].split(":") if x]
        require(indices == sorted(set(indices)) and all(0 <= i < int(r["n"]) for i in indices),
                f"invalid event ordering {key}")
    require(not expected, "incomplete profile")
    return min(int(r["live"]) for r in rows)


def diagnostics(rows, frozen, space=None):
    tail = space is not None
    allocations = {}
    if tail:
        for row in space:
            _, kind, op, _ = row["id"].split(".")
            if op in ("Churn", "Grow"):
                k = (kind, row["n"], row["seed"], row["side"], "grow" if op == "Grow" else "insert")
                allocations[k] = [int(x) for x in row["insert_events"].split(":") if x]
    expected = {}
    for measurement in frozen:
        _, kind, op, scale = measurement["id"].split(".")
        if op != "Hit":
            continue
        if tail:
            events = ["clock", "insert", "delete", "hit", "miss"] + (["grow", "drop"] if scale == "875" else [])
            stages = SIDES
        else:
            events = ["hit", "miss"]
            stages = ("fresh", "rotated")
        for stage, action in itertools.product(stages, events):
            expected[kind, measurement["n"], measurement["seed"], stage, action] = measurement["signature"]
    for r in rows:
        key = r["kind"], r["n"], r["seed"], r["side" if tail else "stage"], r["op"]
        require(expected.pop(key, None) == r["signature"], f"missing, duplicate or wrong trace {key}")
        if tail:
            q = [int(r[k]) for k in ("p50", "p95", "p99", "p999", "max")]
            n = int(r["n"])
            count = min(128, max(4, 1_048_576 // n)) if r["op"] == "drop" else n
            require(q == sorted(q) and q[0] >= 0 and int(r["samples"]) == count, f"tail mismatch {key}")
            pairs = [x.split("=") for x in r["allocation_ns"].split(":") if x]
            require([int(i) for i, _ in pairs] == allocations.get(key, [])
                    and all(0 <= int(ns) <= q[-1] for _, ns in pairs), f"misaligned events {key}")
        else:
            require(int(r["slots"]) >= int(r["n"]) and int(r["bytes"]) > 0,
                    f"invalid probe population {key}")
    require(not expected, "missing observation records")


def failures(rows):
    expected = set(itertools.product(KINDS, FAILURES))
    for r in rows:
        k = r["kind"], r["case"]
        require(k in expected and r["status"] == FAILURES[k[1]] and r["after"] == "0", f"invalid refusal {k}")
        expected.remove(k)
    require(not expected, "incomplete failure matrix")
    for kind in KINDS:
        data = {r["case"]: r for r in rows if r["kind"] == kind}
        for field in ("prefix", "requests", "stage", "metadata", "overlap", "peak"):
            require(data["observe"][field] == data["exact"][field], f"different exact budget {kind}")
        for label, row in data.items():
            if row["status"] != "ok":
                require(int(row["prefix"]) + 1 == int(data["observe"]["prefix"]), f"lost prefix {label}")
    return dict(Counter(r["status"] for r in rows))


def rehash(rows):
    keys = set()
    for r in rows:
        key = r["fixture"], int(r["seed"])
        require(key not in keys and key[1] in (1, 2, 3), f"duplicate rebuild {key}")
        require(sum(int(r[k]) for k in ("old", "new", "scratch")) == int(r["peak"]), "rehash peak")
        require(int(r["width"]) == (2 if int(r["slots"]) <= 65536 else 4), "migration width")
        keys.add(key)
    require(len(keys) == 57 and len({x[0] for x in keys}) == 19, "incomplete fixture set")
    return {"fixtures": len(keys), "peak": max(int(r["peak"]) for r in rows)}


def replay(rows, track, rounds):
    expected = set()
    growing = track.startswith("growth")
    for n in (16384, 65536):
        expected.update(itertools.product(("swiss", "c975", "c95"), KINDS, [n],
                        [n * pct // 1000 for pct in SCALES], range(1, 4),
                        ["false"] if growing else ["false", "true"]))
    fingerprints = defaultdict(set)
    result = {}
    for r in rows:
        key = r["mode"], r["kind"], int(r["n"]), int(r["live"]), int(r["seed"]), r["hot"]
        require(key in expected and r["track"] == track and r["timed"] == "false", f"replay {key}")
        expected.remove(key)
        fingerprints[key[2:]].add(r["signature"])
        if r["status"] == "ok":
            require(int(r["completed"]) == (0 if growing else rounds) and r["live"] == r["prefill"],
                    "bad successful prefix")
        else:
            require(track.endswith("equal") and r["status"] in
                    ("reserve_refused", "prefill_refused", "churn_refused", "growth_refused"),
                    f"unexpected refusal: {r['status']}")
        name = ".".join(key[:2])
        bucket = result.setdefault(name, Counter())
        bucket[r["status"]] += 1
        for k in ("completed", "rebuilds", "cleanup", "miss_scans", "scan_slots"):
            bucket[k] += int(r[k])
    require(not expected and all(len(x) == 1 for x in fingerprints.values()), "replay signature/coverage")
    return result

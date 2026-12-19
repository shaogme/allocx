#!/usr/bin/env python3
"""Read-only checks for allocx's versioned contracts and evidence (Python 3.11+)."""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import posixpath
import re
import subprocess
import sys
import tomllib

sys.dont_write_bytecode = True

from docs_pages import CORE_FILE, HEADING, Pages, rustdoc, unfenced, verify_status
from docs_registry import INVARIANTS, array, check, fields, owners, reason, replay, text

ROOT = Path(__file__).resolve().parents[1]
LEDGER = "docs/governance/registry.toml"
LEGACY = "docs/governance/legacy-map.toml"
FULL_SHA = r"(?:[a-f0-9]{40}|[a-f0-9]{64})"
OLD_TREES = ("docs/" + "rfcs/", "docs/" + "plans/")
OLD_ID = re.compile(r"(?<![a-zA-Z0-9])RFC[\s_-]*(?://[!/]?\s*)?000[0-8](?!\d)", re.I)
OLD_PATH = re.compile(r"\bdocs[/\\](?:rfcs|plans)(?:[/\\]|\b)", re.I)
# Hash only the frozen source coordinates, not editorial decisions or destinations.
INVENTORY_SHA256 = "c79e94ff48a449f8d1929fae1d399d8139b303ed30d7f5a8ec52b4904d9bd89d"
OLD_INBOUND = {
    "docs/benchmarks/README.md": "cc9b4626ad92591178256a331e819db1d6c651d2",
    "crates/allocx-bench/benches/TREE_PROTOCOL.md": "3c2d9b477db3543788ef3bf677702f839340fc34",
    "crates/allocx-numa/benches/README.md": "a1b097da4fe04f99433f411fec25df4430493d95",
    "crates/allocx-cow/benches/cow_ops.rs": "ff922f600574cbe4b79de2a9ac9f32cfa91a6c9e",
    "crates/allocx-hash/benches/suite/replay.rs": "06bc388078131bc0fa477ec678313d0d56d9326b",
    "crates/allocx-hash/examples/replay.rs": "9504425960747c5a74a6fb488f49388c04aeac0f",
    "crates/allocx-core/src/lib.rs": "e349b673c89114f8a45e23a910ffeaf159844d51",
}


def run(*args):
    result = subprocess.run(args, cwd=ROOT, capture_output=True)
    check(result.returncode == 0, f"{' '.join(args)}: {result.stderr.decode(errors='replace').strip()}")
    return result.stdout


def read_tree():
    result, binaries = {}, set()
    for path in run("git", "ls-files", "-z").decode().split("\0"):
        if path:
            file = ROOT / path
            check(file.is_file() and file.resolve() == file, f"missing, untracked deletion or symlink: {path}")
            data = file.read_bytes()
            if b"\0" in data:
                binaries.add(path)
                continue
            try:
                result[path] = data.decode("utf-8")
            except UnicodeDecodeError:
                # Tracked opaque fixtures need not contain a NUL. Do not exempt
                # malformed source/doc files from the existing textual policy.
                if file.suffix in {".rs", ".md", ".toml", ".py", ".sh"}:
                    raise
                binaries.add(path)
    return result, binaries


def cargo():
    metadata = json.loads(run("cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"))
    members = set(metadata["workspace_members"])
    packages = {p["name"]: set(p["features"]) for p in metadata["packages"] if p["id"] in members}
    check(len(packages) == len(members) > 0, "workspace member names are missing or ambiguous")
    return packages


def original(path, base):
    return run("git", "show", f"{base}:{path}").decode()


def require_file(files, name):
    check(name in files, f"missing tracked document: {name}")
    return text(files[name].strip(), name)


def verify_decisions(files, registry):
    registered = set()
    for entry in registry.get("rfc", []):
        name = "docs/" + entry["decision"]
        require_file(files, name)
        registered.add(name)
    expected = {n for n in files if n.startswith("docs/decisions/") and n != "docs/decisions/README.md"}
    check(expected == registered, f"unregistered decisions: {sorted(expected - registered)}")


def check_older(base, registry, digests):
    """Check history only on explicit request. Ordinary CI can use a shallow clone."""
    text(base, "base commit", FULL_SHA)
    old_registry = tomllib.loads(original(LEDGER, base))
    old = replay(old_registry)
    for name in ("carried", "requires"):
        check(registry.get(name, {}) == old_registry.get(name, {}), f"changed frozen {name}")
    current = {entry["id"]: entry for entry in registry.get("rfc", [])}
    old_entries = old_registry.get("rfc", [])
    for entry in old_entries:
        ident = entry["id"]
        check(ident in current, f"lost decision ID {ident}")
        if entry["state"] != "proposed":
            check(entry == current[ident], f"edited closed decision {ident}")
            name = "docs/" + entry["decision"]
            check(original(name, base) == (ROOT / name).read_bytes().decode(),
                  f"edited closed decision text: {ident}")
    then = [item for item in old_entries if item["state"] == "accepted"]
    now = [item for item in registry.get("rfc", []) if item["state"] == "accepted"]
    check(now[:len(then)] == then, "acceptance history must be append-only")
    names = {posixpath.normpath("docs/" + path) for path in old_registry["pages"].values()}
    previous = Pages({name: original(name, base) for name in names})
    before, _ = previous.definitions(old, old_registry["pages"])
    unchanged = {k for unit in old.values() for k in unit.origins}
    for entry in now[len(then):]:
        for change in entry["change"]:
            scope = change["scope"]
            if "supersedes" in change and scope in old:
                unchanged.difference_update(old[scope].origins)
            else:
                unchanged.difference_update(change.get("replace", []))
    reviews = {(e["key"], e["before"], e["after"]) for e in registry.get("editorial", [])}
    for key in sorted(before.keys() & digests.keys()):
        if before[key] == digests[key]:
            continue
        if key in unchanged:
            check((key, before[key], digests[key]) in reviews,
                  f"{key}: changed without a decision or editorial review ({before[key]} -> {digests[key]})")
        dependents = sorted(scope for scope, unit in old.items()
                            if any(ref.endswith("/" + key) for ref in unit.requires))
        print(f"review: {key} changed; direct downstream scopes: {', '.join(dependents) or 'none'}")


def validate_source(source, pages):
    fields(source, "id path blob lines section", "", "source")
    sid = text(source["id"], "legacy id", r"R[0-8]|P[1-4]|S[1-7]")
    path = text(source["path"], sid, r"docs/(?:rfcs|plans|safety)/[a-zA-Z0-9_-]+\.md")
    prefix = {"R": OLD_TREES[0] + "RFC-000" + sid[1] + "-", "P": OLD_TREES[1], "S": "docs/safety/"}
    check(path.startswith(prefix[sid[0]]), f"{sid}: wrong source path {path}")
    text(source["blob"], path, FULL_SHA)
    check(type(source["lines"]) is int and source["lines"] > 0, f"{path}: invalid line count")
    listed = {}
    pending = 0
    for section in array(source["section"], f"{path}.section"):
        fields(section, "line action reason", "title target", path)
        n = section["line"]
        check(type(n) is int and max(listed, default=0) < n <= source["lines"], f"{path}: invalid line {n}")
        where = f"{path}:{n}"
        listed[n] = text(section["title"], where) if "title" in section else None
        reason(section["reason"], where)
        action = text(section["action"], where, "retain|narrow|supersede|retire|history|unresolved")
        pending += action == "unresolved"
        targets = section.get("target", [])
        if isinstance(targets, str):
            targets = [targets]
        check(array(targets, where) or action in {"retire", "history"}, f"{where}: target required")
        for target in targets:
            text(target, where)
            if target == "git" and action in {"retire", "history"}:
                continue
            text(target, where, r"(?:(?:spec|safety|status|governance|decisions|benchmarks)/[\w-]+\.md"
                                r"|README\.md|\.\./crates/allocx-core/src/invariants\.md)(?:#[^#\s]+)?")
            pages.resolve("docs/README.md", target)
        if action == "unresolved":
            check(any(t.split("#")[0] == "governance/open-issues.md" for t in targets),
                  f"{where}: unresolved obligation without an open issue")
    check(1 in listed, f"{path}: missing initial section")
    return listed, pending


def legacy_map(data, pages, check_history):
    fields(data, "version base_commit source", "", "legacy map")
    check(type(data["version"]) is int and data["version"] == 1, "expected legacy version 1")
    base = text(data["base_commit"], "legacy base commit", FULL_SHA)
    ids = set()
    blobs = {}
    inventory = []
    total = pending = 0
    for source in array(data["source"], "source"):
        listed, count = validate_source(source, pages)
        path = source["path"]
        check(source["id"] not in ids and path not in blobs, f"{path}: duplicate legacy source")
        inventory.append((source["id"], path, source["blob"], source["lines"], list(listed)))
        ids.add(source["id"])
        blobs[path] = source["blob"]
        total += len(listed)
        pending += count
        if check_history:
            actual = run("git", "rev-parse", f"{base}:{path}").decode().strip()
            check(actual == blobs[path], f"{path}: historical blob mismatch")
            old = original(path, base)
            check(len(old.splitlines()) == source["lines"], f"{path}: line count mismatch")
            heads = {n: m[1] for n, line in unfenced(old) if (m := HEADING.match(line))}
            check(heads.keys() == listed.keys(), f"{path}: heading mismatch {sorted(heads.keys() ^ listed.keys())}")
            for n, heading in listed.items():
                check(heading is None or heading == heads[n], f"{path}:{n}: historical title mismatch")
    check(len(ids) == 20, f"expected all 20 legacy sources, got {len(ids)}")
    frozen = json.dumps([base, sorted(inventory)], separators=(",", ":")).encode()
    check(hashlib.sha256(frozen).hexdigest() == INVENTORY_SHA256, "frozen source coordinates changed")
    if check_history:
        files = run("git", "ls-tree", "-r", "--name-only", base, "--", *OLD_TREES, "docs/safety/").decode()
        check(set(files.splitlines()) == blobs.keys(), "frozen legacy document set differs from source list")
    return blobs, total, pending


def validate_reference(name, body, old_files):
    check(not (OLD_ID.search(body) or OLD_PATH.search(body)), f"{name}: old contract reference")
    for path in old_files:
        if path.startswith("docs/safety/") and not path.endswith("/README.md"):
            check(posixpath.basename(path) not in body, f"{name}: references retired safety document {path}")
    if name.endswith(".md"):
        check(not re.search(r"(?<!\w)/workspace(?:/|\b)|allocx-rfc-[a-f0-9]{7,}-r\d+-", body),
              f"{name}: depends on machine-local input")


def validate_includes(name, body, files, binaries=()):
    for match in re.finditer(r'\b(?P<mac>include(?:_str|_bytes)?)!\s*\(\s*(?:r(#*))?"([^"]+)"', body):
        target = posixpath.normpath(posixpath.join(posixpath.dirname(name), match[3]))
        check(target in files or (match["mac"] == "include_bytes" and target in binaries),
              f"{name}: missing include {match[3]}")
        if name.startswith("crates/"):
            check(target.startswith("/".join(name.split("/")[:2]) + "/"),
                  f"{name}: include leaves the package: {match[3]}")


def validate_tree(pages, blobs, candidate, binaries=()):
    old_hashes = set(blobs.values())
    for name, body in pages.files.items():
        if name == LEGACY:
            continue
        raw = body.encode()
        digest = hashlib.sha1(f"blob {len(raw)}\0".encode() + raw).hexdigest()
        if candidate and name in blobs and digest == blobs[name]:
            continue
        check(digest not in old_hashes, f"{name}: copied legacy text")
        check(not name.startswith(OLD_TREES) and (name not in blobs or name == "docs/safety/README.md"),
              f"{name}: retired document still present")
        if not (candidate and OLD_INBOUND.get(name) == digest):
            validate_reference(name, body, blobs)
            if name.endswith(".rs"):
                validate_includes(name, body, pages.files, binaries)
        if name.endswith(".md"):
            for target in pages.links(name):
                check(target not in blobs or target == "docs/safety/README.md",
                      f"{name}: local link to retired input {target}")


def validate_packages(files, packages, index, proofs):
    actual = {path for path in files if path.startswith("docs/status/") and path != "docs/status/README.md"}
    expected = {f"docs/status/{pkg}.md" for pkg in packages}
    check(actual == expected, f"status coverage mismatch: {sorted(actual ^ expected)}")
    features = set().union(*packages.values())
    totals = Counter()
    used = set()
    errors = []
    for name in sorted(actual):
        try:
            apis, evidence, refs = verify_status(name, files, index, proofs, features)
        except ValueError as err:
            errors.append(str(err))
            continue
        totals.update(packages=1, apis=apis, evidence=evidence)
        used.update(refs)
    check(not errors, "\n".join(errors))
    return totals, used


def verify(args):
    files, binaries = read_tree()
    pages = Pages(files)
    registry = tomllib.loads(require_file(files, LEDGER))
    units = replay(registry)
    index = owners(units)
    check(INVARIANTS <= index.keys(), "missing public invariant IDs")
    verify_decisions(files, registry)
    for name in ("", "spec/", "safety/", "status/", "governance/", "benchmarks/"):
        require_file(files, f"docs/{name}README.md")
    require_file(files, "docs/safety/review.md")
    require_file(files, CORE_FILE)
    digests, proofs = pages.definitions(units, registry["pages"])
    check(proofs, "missing safety IDs")
    if args.clauses:
        for key in sorted(index):
            scope = index[key]
            print(f"{scope}/{key}\t{units[scope].origins[key]}\t{digests[key]}")
    if args.base:
        check_older(args.base, registry, digests)
    blobs, sections, pending = legacy_map(tomllib.loads(require_file(files, LEGACY)), pages, args.check_history)
    validate_tree(pages, blobs, args.candidate, binaries)
    totals, used = validate_packages(files, cargo(), index, proofs)
    unassigned = index.keys() - used - registry.get("architecture", {}).keys()
    if unassigned:
        print(f"review: keys without status or architecture rationale: {sorted(unassigned)}")
    if pending:
        print(f"review: {pending} legacy sections awaiting disposition")
    if not args.candidate:
        check(not pending and not unassigned, "cutover blocked by unresolved or unassigned obligations")
    if args.rustdoc:
        rustdoc(args.rustdoc)
    mode = "candidate (not cutover approval)" if args.candidate else "strict"
    print(f"docs {mode}: {len(units)} scopes, {len(index)} keys, {len(proofs)} safety IDs, "
          f"{sections} legacy sections, {totals['packages']} packages, {totals['apis']} APIs, "
          f"{totals['evidence']} evidence rows")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", action="store_true", help="allow the frozen legacy tree and open items")
    parser.add_argument("--check-history", action="store_true", help="compare chapter map to the local Git object")
    parser.add_argument("--rustdoc", type=Path, help="validate generated doc/allocx_core HTML")
    parser.add_argument("--clauses", action="store_true", help="print active keys, origins and text SHA-256")
    parser.add_argument("--base", help="compare a previous registry and clause texts by full commit ID")
    parser.add_argument("--self-test", action="store_true", help="run positive and negative fixtures only")
    args = parser.parse_args()
    if args.self_test:
        import unittest
        import test_docs
        case = unittest.defaultTestLoader.loadTestsFromModule(test_docs)
        return int(not unittest.TextTestRunner(verbosity=2).run(case).wasSuccessful())
    try:
        verify(args)
    except (OSError, ValueError) as err:
        print(f"docs error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

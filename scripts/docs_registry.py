"""Replay the allocx decision ledger; no I/O or Markdown parsing."""
from __future__ import annotations

from dataclasses import dataclass
from graphlib import CycleError, TopologicalSorter
import re

CORE = "../crates/allocx-core/src/invariants.md"
INVARIANTS = {f"C{n}" for n in range(1, 12)}
KEY = r"[A-Z][A-Z0-9]*(?:-[A-Z0-9]+)*"
SCOPE = r"[a-z][a-z0-9]*(?:[.-][a-z0-9]+)*"
RFC_ID = r"AX-[1-9][0-9]{3,}"
SHA256 = r"[a-f0-9]{64}"


def check(condition, message):
    if not condition:
        raise ValueError(message)


def fields(record, required, optional, where):
    check(isinstance(record, dict), f"{where}: expected a table")
    missing = set(required.split()) - record.keys()
    extra = record.keys() - set(required.split()) - set(optional.split())
    check(not missing and not extra,
          f"{where}: missing fields {sorted(missing)}, unknown fields {sorted(extra)}")


def text(value, where, pattern=None):
    check(isinstance(value, str) and value.strip() and value == value.strip()
          and value.casefold() not in {"tbd", "todo", "...", "…", "待填", "待补", "-"},
          f"{where}: empty or placeholder text {value!r}")
    if pattern:
        check(re.fullmatch(pattern, value), f"{where}: invalid value {value!r}")
    return value


def table(value, where):
    check(isinstance(value, dict), f"{where}: expected a table")
    return value


def array(value, where):
    check(isinstance(value, list), f"{where}: expected an array")
    return value


def unique(values, pattern, where):
    array(values, where)
    for value in values:
        text(value, where, pattern)
    check(len(set(values)) == len(values), f"{where}: duplicate entry")
    return set(values)


def scope_name(scope):
    text(scope, "scope", SCOPE)
    check(not scope.endswith((".md", ".rs", ".toml")), f"scope is a path: {scope}")
    return scope


def reason(value, where):
    text(value, where)
    check(value.casefold() not in {"n/a", "unknown", "待审", "未确认"}, f"{where}: missing rationale")


@dataclass(frozen=True)
class Unit:
    head: str
    origins: dict[str, str]  # Per key, not the most recent head of its scope.
    requires: set[str]


def owners(units):
    result = {}
    for scope, unit in units.items():
        for key in unit.origins:
            check(key not in result, f"duplicate current key {key}: {result.get(key)}, {scope}")
            check(not key.startswith("SAFE-"), f"reserved safety key: {key}")
            result[key] = scope
    return result


def check_graph(units, redirects):
    index = owners(units)
    edges = {}
    for scope, unit in units.items():
        edges[scope] = set()
        for ref in unit.requires:
            target, key = ref.split("/")
            check(index.get(key) == target, f"{scope}: dangling requirement {ref}")
            edges[scope].add(target)
    for ref in redirects:
        target, key = ref.split("/")
        check(index.get(key) == target, f"dangling disposition: {ref}")
    try:
        TopologicalSorter(edges).prepare()
    except CycleError as err:
        raise ValueError("requires cycle: " + " -> ".join(err.args[1])) from err


def change_kind(change):
    table(change, "change")
    scope = scope_name(change.get("scope"))
    allowed = {
        "introduces": "add",
        "amends": "add replace drop retire",
        "supersedes": "result redirect retire retire_scope",
    }
    kinds = allowed.keys() & change.keys()
    check(len(kinds) == 1, f"{scope}: choose exactly one transition")
    kind = next(iter(kinds))
    fields(change, f"scope {kind}", "requires " + allowed[kind], scope)
    for key in ("add", "replace", "drop", "result"):
        unique(change.get(key, []), KEY, f"{scope}.{key}")
    unique(change.get("requires", []), f"{SCOPE}/{KEY}", f"{scope}.requires")
    for key, dest in table(change.get("redirect", {}), "redirect").items():
        text(key, "redirect key", KEY)
        text(dest, f"{scope}/{key} redirect", f"{SCOPE}/{KEY}")
    for key, why in table(change.get("retire", {}), "retire").items():
        text(key, "retired key", KEY)
        reason(why, f"{scope}/{key} retirement")
    if kind == "introduces":
        check(change[kind] is True and change.get("add"), f"{scope}: empty introduction")
    else:
        text(change[kind], kind, rf"(?:{RFC_ID}|carried):{re.escape(scope)}")
    if kind == "amends":
        patch = sum((change.get(name, []) for name in ("add", "replace", "drop")), [])
        check(patch and len(patch) == len(set(patch)), f"{scope}: empty or overlapping patch")
        check(set(change.get("drop", [])) == set(change.get("retire", {})),
              f"{scope}: drop requires one rationale per key")
    if kind == "supersedes":
        check("result" in change, f"{scope}: missing complete replacement")
        if not change["result"]:
            reason(change.get("retire_scope"), f"{scope} retirement")
            check(not change.get("requires"), f"{scope}: retired scope has requirements")
        else:
            check("retire_scope" not in change, f"{scope}: nonempty retired scope")
    return kind


def transition(old, change, new_head):
    """Resolve one unit against the state before *any* change in the decision."""
    scope = change["scope"]
    if "introduces" in change:
        check(old is None, f"{scope}: duplicate introduction")
        return dict.fromkeys(change["add"], new_head)
    previous = change.get("amends", change.get("supersedes"))
    check(old and old.head == previous,
          f"{scope}: {previous} is not the current head ({old.head if old else 'none'})")
    before = old.origins
    if "amends" in change:
        add = set(change.get("add", []))
        replace = set(change.get("replace", []))
        drop = set(change.get("drop", []))
        check(not (add & before.keys()) and replace | drop <= before.keys(),
              f"{scope}: add existing key or change absent key")
        result = {k: origin for k, origin in before.items() if k not in drop}
        result.update(dict.fromkeys(add | replace, new_head))
        check(result, f"{scope}: retire a scope with supersedes, not amends")
        return result

    result = dict.fromkeys(change["result"], new_head)
    redirect = change.get("redirect", {})
    retire = change.get("retire", {})
    check(redirect.keys() | retire.keys() == before.keys() and not (redirect.keys() & retire.keys()),
          f"{scope}: missing, duplicate or extraneous disposition")
    for key in before.keys() & result.keys():
        check(redirect.get(key) == f"{scope}/{key}", f"{scope}/{key}: retained key must map to itself")
    return result


def replay(registry):
    """Return active units only. Validate proposals without treating them as approvals."""
    fields(registry, "version pages", "rfc carried requires architecture editorial", "registry")
    check(type(registry["version"]) is int and registry["version"] == 1, "registry: expected version 1")
    baseline = table(registry.get("carried", {}), "carried")
    dependencies = table(registry.get("requires", {}), "requires")
    check(dependencies.keys() <= baseline.keys(), "baseline dependencies require a carried scope")
    units = {}
    for scope, keys in baseline.items():
        scope_name(scope)
        origins = unique(keys, KEY, scope)
        check(origins, f"{scope}: empty initial scope")
        head = f"carried:{scope}"
        refs = unique(dependencies.get(scope, []), f"{SCOPE}/{KEY}", f"{scope}.requires")
        units[scope] = Unit(head, dict.fromkeys(origins, head), refs)
    check_graph(units, [])
    seen_scopes = set(units)
    seen_keys = set(owners(units))
    seen_ids = set()
    sequence = 0
    for rfc in array(registry.get("rfc", []), "rfc"):
        table(rfc, "rfc")
        rid = text(rfc.get("id"), "id", RFC_ID)
        check(int(rid[3:]) >= 1001 and rid not in seen_ids, f"reused or reserved id: {rid}")
        seen_ids.add(rid)
        state = text(rfc.get("state"), rid, "accepted|rejected|withdrawn|proposed")
        review = "approval compatibility migration safety_review"
        extra = {"accepted": "sequence change " + review, "rejected": "reason",
                 "withdrawn": "reason", "proposed": ""}[state]
        fields(rfc, "id state decision " + extra, "change", rid)
        text(rfc["decision"], rid, rf"decisions/{rid}(?:-[a-zA-Z0-9_-]+)?\.md")
        changes = array(rfc.get("change", []), f"{rid}.change")
        touched = set()
        for change in changes:
            change_kind(change)
            scope = change["scope"]
            check(scope not in touched, f"{rid}: repeated scope {scope}")
            touched.add(scope)
        if state != "accepted":
            if "reason" in rfc:
                reason(rfc["reason"], rid)
            continue
        for field in review.split():
            reason(rfc[field], f"{rid}.{field}")
        check(type(rfc["sequence"]) is int and rfc["sequence"] > sequence,
              f"{rid}: acceptance sequence must increase")
        sequence = rfc["sequence"]
        check(changes, f"{rid}: empty decision")

        after = units.copy()
        redirects = []
        for change in changes:
            scope = change["scope"]
            old = units.get(scope)
            if "introduces" in change:
                check(scope not in seen_scopes, f"{scope}: already introduced or retired")
            head = f"{rid}:{scope}"
            origins = transition(old, change, head)
            before = set(old.origins) if old else set()
            check(not ((origins.keys() - before) & seen_keys), f"{head}: reused key")
            check(not ((before - origins.keys()) & INVARIANTS), f"{head}: cannot retire a Core invariant")
            redirects.extend(change.get("redirect", {}).values())
            if origins:
                # Patches retain dependencies by default. Replacement is a complete declaration.
                inherited = old.requires if "amends" in change else set()
                after[scope] = Unit(head, origins, set(change.get("requires", inherited)))
            else:
                del after[scope]
        check_graph(after, redirects)
        units = after
        seen_scopes.update(units)
        seen_keys.update(owners(units))

    pages = table(registry["pages"], "pages")
    check(pages.keys() == units.keys(), f"scope/page mismatch: {sorted(pages.keys() ^ units.keys())}")
    for scope, path in pages.items():
        if path != CORE:
            text(path, scope, r"spec/[a-zA-Z0-9_-]+\.md")
            check(path != "spec/README.md", f"{scope}: index is not a contract page")
        for key in units[scope].origins:
            check((key in INVARIANTS) == (path == CORE), f"{scope}/{key}: wrong location for invariant")
    for key, why in table(registry.get("architecture", {}), "architecture").items():
        check(key in seen_keys and key in owners(units), f"architecture: inactive key {key}")
        reason(why, f"architecture.{key}")
    for edit in array(registry.get("editorial", []), "editorial"):
        fields(edit, "key before after review", "", "editorial")
        check(text(edit["key"], "key", KEY) in seen_keys, "editorial: unknown key")
        for attr in ("before", "after"):
            text(edit[attr], "digest", SHA256)
        check(edit["before"] != edit["after"], "editorial: identical digests")
        reason(edit["review"], "editorial.review")
    return units

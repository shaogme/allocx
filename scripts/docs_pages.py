"""Validate the Markdown formats used for allocx obligations and API evidence."""
from __future__ import annotations

from collections import Counter
import hashlib
from html.parser import HTMLParser
from pathlib import Path
import posixpath
import re
from urllib.parse import unquote, urlsplit

from docs_registry import CORE, INVARIANTS, KEY, check, owners, text

CORE_FILE = "crates/allocx-core/src/invariants.md"
ID = r"[A-Za-z0-9][A-Za-z0-9._:/-]*"
API = "api_id path cfg contract implementation exposure maturity evidence clause safety".split()
EVIDENCE = "evidence_id source kind target command revision result".split()
ANCHOR = re.compile(r'<a id="(' + KEY + r')"></a>')
HEADING = re.compile(r"^ {0,3}#{1,6} +(.*?)\s*$")
LOCAL_LINK = re.compile(
    r"\]\(\s*(?:<([^>\n]+)>|([^\s)<>]+))(?:\s+['\"][^'\"]*['\"])?\s*\)"
    r"|^ {0,3}\[[^\]]+\]:[ \t]*<?([^>\s]+)>?"
    r"|<(?:a|img)\b[^>]*?\b(?:href|src)=['\"]([^'\"]+)['\"]", re.M | re.I)


def unfenced(body):
    """Preserve source line numbers. Ignore example anchors and links inside code."""
    fence = None
    for number, line in enumerate(body.splitlines(), 1):
        match = re.match(r"^\s*(`{3,}|~{3,})(.*)$", line)
        if match:
            mark, tail = match.groups()
            if not fence:
                fence = mark
            elif mark.startswith(fence) and not tail.strip():
                fence = None
            continue
        if not fence:
            yield number, line


def visible(body):
    body = re.sub(r"<!--.*?(?:-->|\Z)", lambda m: "\n" * m[0].count("\n"), body, flags=re.S)
    for n, line in unfenced(body):
        if not line.startswith(("    ", "\t")):
            yield n, re.sub(r"(`+).*?\1", "", line)


def anchors(body):
    result = set()
    headings = Counter()
    for _, line in visible(body):
        for fragment in re.findall(r'<a\s+(?:id|name)=["\']([^"\']+)["\']', line):
            check(fragment not in result, f"duplicate anchor: {fragment}")
            result.add(fragment)
        match = HEADING.match(line)
        if match:
            slug = re.sub(r"[^\w -]", "", match[1].lower()).replace(" ", "-")
            result.add(f"{slug}-{headings[slug]}" if headings[slug] else slug)
            headings[slug] += 1
    return result


class Pages:
    def __init__(self, files):
        self.files = files
        self.fragments = {}

    def resolve(self, origin, target):
        dest = urlsplit(target.strip())
        if dest.scheme in {"https", "http", "mailto"}:
            return None
        name = unquote(dest.path)
        check(not dest.scheme and not dest.netloc and not name.startswith("/") and "\\" not in name,
              f"{origin}: absolute or unsupported local link: {target}")
        path = posixpath.normpath(posixpath.join(posixpath.dirname(origin), name)) if name else origin
        check(path in self.files, f"{origin}: missing or untracked target {target}")
        fragment = unquote(dest.fragment)
        if fragment:
            if path.endswith(".md"):
                if path not in self.fragments:
                    self.fragments[path] = anchors(self.files[path])
                check(fragment in self.fragments[path], f"{origin}: missing fragment in {target}")
            else:
                bound = re.fullmatch(r"L([0-9]+)(?:-L([0-9]+))?", fragment)
                check(bound and 1 <= int(bound[1]) <= int(bound[2] or bound[1]) <= len(self.files[path].splitlines()),
                      f"{origin}: invalid line anchor {target}")
        if origin == CORE_FILE:
            check(path.startswith("crates/allocx-core/"), f"{origin}: link leaves the package: {target}")
        return path

    def links(self, origin):
        rendered = "\n".join(line for _, line in visible(self.files[origin]))
        for match in LOCAL_LINK.finditer(rendered):
            yield self.resolve(origin, next(s for s in match.groups() if s is not None))

    def definitions(self, units, pages):
        defined = {}
        proofs = set()
        for name, body in self.files.items():
            if not name.endswith(".md"):
                continue
            is_spec = name.startswith("docs/spec/") or name == CORE_FILE
            is_safety = name.startswith("docs/safety/")
            if not (is_spec or is_safety):
                continue
            self.fragments[name] = anchors(body)
            lines = body.splitlines()
            current = []
            for n, line in visible(body):
                for match in ANCHOR.finditer(line):
                    key = match[1]
                    where = f"{name}:{n}"
                    check(key.startswith("SAFE-") == is_safety, f"{where}: misplaced anchor {key}")
                    if is_safety:
                        check(key not in proofs, f"{where}: duplicate safety ID {key}")
                        proofs.add(key)
                    else:
                        check(name == CORE_FILE or lines[n-1].strip() == match[0],
                              f"{where}: clause anchor must be on its own line")
                        current.append((n, key))
            for i, (n, key) in enumerate(current):
                check(key not in defined, f"{name}: duplicate current definition {key}")
                if name == CORE_FILE:
                    section = lines[n-1].partition(f'<a id="{key}"></a>')[2]
                else:
                    end = current[i+1][0]-1 if i+1 < len(current) else len(lines)
                    section = "\n".join(lines[n:end]).strip()
                text(section, f"{name}#{key}")
                defined[key] = (name, hashlib.sha256(section.encode()).hexdigest())
        index = owners(units)
        check(defined.keys() == index.keys(),
              f"clause set mismatch: missing {sorted(index.keys() - defined.keys())}, "
              f"unregistered {sorted(defined.keys() - index.keys())}")
        for key, scope in index.items():
            where = CORE_FILE if pages[scope] == CORE else "docs/" + pages[scope]
            check(defined[key][0] == where, f"{scope}/{key} belongs in {where}")
        return {k: value[1] for k, value in defined.items()}, proofs


def cells(line):
    return [x.strip().replace(r"\|", "|").replace("`", "")
            for x in re.split(r"(?<!\\)\|", line.strip()[1:-1])]


def records(body, name):
    columns = None
    need_rule = False
    for n, line in unfenced(body):
        where = f"{name}:{n}"
        if not line.strip().startswith("|") or not line.strip().endswith("|"):
            check(not (columns and line.strip().startswith("|")), f"{where}: malformed table row")
            check(not need_rule, f"{where}: missing Markdown separator")
            columns = None
            continue
        row = cells(line)
        if not columns:
            if row[0] not in {"api_id", "evidence_id"}:
                continue
            check(row == API or row == EVIDENCE, f"{where}: invalid table header")
            columns = row
            need_rule = True
            continue
        check(len(row) == len(columns), f"{where}: expected {len(columns)} cells, got {len(row)}")
        if need_rule:
            check(all(re.fullmatch(r":?-{1,}:?", c) for c in row), f"{where}: invalid Markdown separator")
            need_rule = False
            continue
        item = dict(zip(columns, row, strict=True))
        for field, value in item.items():
            text(value, f"{where} {field}")
        yield where, item
    check(not need_rule, f"{name}: missing Markdown separator")


def references(value, where):
    refs = [part.strip() for part in re.split("[,，]", value)]
    check(all(refs) and len(set(refs)) == len(refs), f"{where}: empty or duplicate ID")
    return set(refs)


def verify_evidence(row, where, files):
    kind = text(row["kind"], where, "source-only|compile|compile-fail|native|emulated|model|miri|packaged")
    result = text(row["result"], where, "pass|fail|skipped|unknown")
    text(row["revision"], f"{where} revision", r"[a-f0-9]{7,40}|[a-f0-9]{64}")
    source = row["source"]
    paths = re.findall(r"(?:crates|scripts|tests)/[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*"
                       r"\.(?:rs|toml|sh|py|md)|(?<![/\w])Cargo\.toml\b", source)
    check(paths and all(path in files for path in paths), f"{where}: expected tracked source path: {source}")
    cmd = row["command"]
    if kind == "source-only":
        check(result == "unknown", f"{where}: source inspection is not a passed or failed execution")
    elif result in {"pass", "fail"}:
        check(cmd != "n/a" and row["target"] not in {"unknown", "n/a"},
              f"{where}: observed result needs a command and target")
    if kind == "native":
        check(not re.search(r"\b(?:qemu|wine|miri|loom|emulat|check\b|no-run\b)|模拟|仿真",
                            cmd + " " + row["target"], flags=re.I),
              f"{where}: compile-only/model/emulation is not native evidence")


def verify_status(name, files, index, proofs, features):
    apis = {}
    evidence = set()
    used = set()
    for where, row in records(files[name], name):
        if "evidence_id" in row:
            eid = text(row["evidence_id"], where, ID)
            check(eid not in evidence, f"{where}: repeated evidence ID {eid}")
            evidence.add(eid)
            verify_evidence(row, where, files)
            continue
        key = text(row["api_id"], where, ID)
        check(key not in apis, f"{where}: repeated API ID {key}")
        check(row["path"] != "n/a" and row["contract"] != "n/a", f"{where}: missing API path or contract")
        for feat in re.findall(r'\bfeature\s*=\s*"([^"]+)"', row["cfg"]):
            check(feat in features, f"{where}: no workspace feature {feat!r}")
        text(row["implementation"], where, "present|partial|absent|removed")
        text(row["exposure"], where, "exported|not-exported|compile-error|unknown")
        text(row["maturity"], where, "unspecified|experimental|supported|deprecated|n/a")
        check(row["implementation"] not in {"removed", "absent"} or row["exposure"] != "exported",
              f"{where}: absent API marked exported")
        apis[key] = references(row["evidence"], where)
        if row["clause"] != "n/a":
            for ref in references(row["clause"], where):
                scope, sep, clause = ref.rpartition("/")
                check(clause in index and (not sep or index[clause] == scope), f"{where}: inactive clause {ref}")
                used.add(clause)
        if row["safety"] != "n/a":
            refs = references(row["safety"], where)
            check(refs <= proofs, f"{where}: unknown safety IDs {sorted(refs - proofs)}")
    check(apis and evidence, f"{name}: need API and evidence rows")
    for key, refs in apis.items():
        check(refs <= evidence, f"{name}: {key} has dangling evidence {sorted(refs - evidence)}")
    return len(apis), len(evidence), used


class Anchors(HTMLParser):
    def __init__(self, page):
        super().__init__()
        self.ids = Counter()
        self.hrefs = []
        self.feed(page.read_text(encoding="utf-8"))
        self.close()

    def handle_starttag(self, tag, attrs):
        data = dict(attrs)
        if "id" in data:
            self.ids[data["id"]] += 1
        if tag == "a" and "href" in data:
            self.hrefs.append(data["href"])


def rustdoc(root: Path):
    root = root.resolve(strict=True)
    index = (root / "index.html").resolve(strict=True)
    ids = Anchors(index).ids
    target = "stable-invariant-identifiers"
    for fragment in INVARIANTS | {target}:
        check(ids[fragment] == 1, f"{index}: {ids[fragment]} instances of id={fragment!r}")
    found = Counter()
    for page in sorted(root.rglob("*.html")):
        if page == index:
            continue
        for href in Anchors(page).hrefs:
            url = urlsplit(href)
            if unquote(url.fragment) == target:
                check(not url.scheme and not url.netloc and url.path
                      and (page.parent / unquote(url.path)).resolve(strict=True) == index,
                      f"{page}: wrong target {href}")
                found[str(page.relative_to(root))] += 1
    expected = Counter({"trait.Allocate.html": 1, "trait.Release.html": 2,
                        "trait.InPlaceResize.html": 2, "trait.Trim.html": 1})
    check(found == expected, f"{root}: expected {expected}, got {found}")
    print(f"rustdoc: {len(INVARIANTS)} invariant IDs, 1 target, {found.total()} inbound links")

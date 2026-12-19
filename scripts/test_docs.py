"""Offline fixtures for the allocx documentation checks; no workspace edits."""
from __future__ import annotations

from pathlib import Path
import runpy
import unittest
from unittest.mock import patch

from docs_pages import API, EVIDENCE, Pages, verify_status
from docs_registry import replay

CHECK = runpy.run_path(str(Path(__file__).with_name("check-docs.py")))


def accept(n, *changes):
    ident = f"AX-{1000 + n}"
    return {"id": ident, "sequence": n, "state": "accepted", "decision": f"decisions/{ident}.md",
            "approval": "example review", "compatibility": "breaking", "migration": "replace call",
            "safety_review": "checked caller obligation", "change": list(changes)}


def registry(*items):
    return {"version": 1, "pages": {"engine.tail": "spec/tail.md"},
            "carried": {"engine.tail": ["LIVE", "RESET"]}, "rfc": list(items)}


def patch_tail(head="carried", **kwargs):
    return {"scope": "engine.tail", "amends": head + ":engine.tail", **kwargs}


def rebuild(**kwargs):
    return {"scope": "engine.tail", "supersedes": "carried:engine.tail", **kwargs}


class Decisions(unittest.TestCase):
    def test_atomic_forward_reference_and_inherited_key(self):
        doc = registry(accept(1,
            patch_tail(replace=["LIVE"], requires=["core.release/RELEASE"]),
            {"scope": "core.release", "introduces": True, "add": ["RELEASE"]}),
            accept(2, patch_tail("AX-1001", add=["DROP"])))
        doc["pages"]["core.release"] = "spec/core.md"
        unit = replay(doc)["engine.tail"]
        self.assertEqual(unit.requires, {"core.release/RELEASE"})
        self.assertEqual(unit.origins, {"LIVE": "AX-1001:engine.tail", "RESET": "carried:engine.tail",
                                       "DROP": "AX-1002:engine.tail"})

    def test_supersedes_and_explained_retirement(self):
        doc = registry(accept(1, rebuild(result=["LIVE", "SCOPE"],
                                 redirect={"LIVE": "engine.tail/LIVE", "RESET": "engine.tail/SCOPE"})),
                       accept(2, patch_tail("AX-1001", drop=["SCOPE"], retire={"SCOPE": "feature removed"})))
        self.assertEqual(replay(doc)["engine.tail"].origins, {"LIVE": "AX-1001:engine.tail"})

    def test_inactive_states(self):
        for state in ("proposed", "rejected", "withdrawn"):
            doc = registry({"id": "AX-1001", "decision": "decisions/AX-1001.md", "state": state,
                            "change": [patch_tail(add=["UNAPPROVED"])]})
            if state != "proposed":
                doc["rfc"][0]["reason"] = "not ready"
            self.assertNotIn("UNAPPROVED", replay(doc)["engine.tail"].origins)
            doc["rfc"][0]["sequence"] = 1
            with self.assertRaisesRegex(ValueError, "unknown fields"):
                replay(doc)

    def test_no_unreviewed_activation(self):
        doc = registry(accept(1, patch_tail(add=["BAD"])))
        del doc["rfc"][0]["approval"]
        with self.assertRaisesRegex(ValueError, "approval"):
            replay(doc)

    def test_fork_same_scope(self):
        with self.assertRaisesRegex(ValueError, "repeated scope"):
            replay(registry(accept(1, patch_tail(add=["EXTRA"]), patch_tail(replace=["LIVE"]))))

    def test_stale_head(self):
        with self.assertRaisesRegex(ValueError, "current head"):
            replay(registry(accept(1, patch_tail(add=["NEW"])), accept(2, patch_tail(replace=["LIVE"]))))

    def test_future_head(self):
        with self.assertRaisesRegex(ValueError, "current head"):
            replay(registry(accept(1, patch_tail("AX-1002", replace=["LIVE"]))))

    def test_dependency_cycle(self):
        with self.assertRaisesRegex(ValueError, "cycle"):
            replay(registry(accept(1, patch_tail(add=["A"], requires=["cache/B"]),
                            {"scope": "cache", "introduces": True, "add": ["B"],
                             "requires": ["engine.tail/A"]})))

    def test_duplicate_definition(self):
        with self.assertRaisesRegex(ValueError, "duplicate current"):
            replay(registry(accept(1, {"scope": "one", "introduces": True, "add": ["DUP"]},
                                   {"scope": "two", "introduces": True, "add": ["DUP"]})))

    def test_scope_and_order(self):
        for scope in ("*", "spec/engine", "engine.md", "engine..tail"):
            with self.subTest(scope=scope), self.assertRaisesRegex(ValueError, "scope"):
                replay(registry(accept(1, {"scope": scope, "introduces": True, "add": ["A"]})))
        with self.assertRaisesRegex(ValueError, "sequence"):
            replay(registry(accept(4, patch_tail(add=["K"])), accept(2, patch_tail("AX-1004", add=["H"]))))

    def test_invalid_edits(self):
        cases = [
            (patch_tail(replace=["UNKNOWN"]), "absent key"),
            (patch_tail(add=["LIVE"]), "existing key"),
            (patch_tail(drop=["LIVE"]), "rationale"),
            (patch_tail(drop=["LIVE"], retire={"LIVE": ""}), "placeholder"),
            (patch_tail(drop=["LIVE"], add=["LIVE"]), "overlapping"),
            (patch_tail(replace=["LIVE"], bogus=True), "unknown fields"),
            (patch_tail(replace=["LIVE"], requires=["other/LIVE"]), "dangling requirement"),
            (rebuild(result=["LIVE"], redirect={"LIVE": "engine.tail/LIVE"}), "disposition"),
            (rebuild(result=["LIVE"], redirect={"LIVE": "engine.tail/LIVE",
                                                "RESET": "engine.tail/GONE"}), "dangling disposition"),
            (rebuild(result=[]), "retirement"),
        ]
        for change, error in cases:
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, error):
                replay(registry(accept(1, change)))

    def test_scope_retirement_and_reuse(self):
        change = rebuild(result=[], redirect={"LIVE": "fresh/NEW"}, retire={"RESET": "not used"},
                         retire_scope="replaced")
        doc = registry(accept(1, change, {"scope": "fresh", "introduces": True, "add": ["NEW"]}))
        doc["pages"] = {"fresh": "spec/new.md"}
        self.assertEqual(set(replay(doc)), {"fresh"})
        doc["rfc"].append(accept(2, {"scope": "engine.tail", "introduces": True, "add": ["ILLEGAL"]}))
        with self.assertRaisesRegex(ValueError, "retired"):
            replay(doc)

    def test_no_dangling_inbound_dependencies(self):
        doc = registry(accept(1, rebuild(result=["LIVE"], redirect={"LIVE": "engine.tail/LIVE"},
                                          retire={"RESET": "removed"})))
        doc["carried"]["consumer"] = ["USE"]
        doc["requires"] = {"consumer": ["engine.tail/RESET"]}
        with self.assertRaisesRegex(ValueError, "dangling requirement"):
            replay(doc)


def rows(header, *items):
    return "".join("| " + " | ".join(row) + " |\n" for row in (header, ["---"]*len(header), *items))


STATUS = "docs/status/allocx-tail.md"
SRC = "crates/allocx-tail/src/lib.rs"
TABLE = rows(API, ["t1", "Tail::try", "default", "fail leaves head live", "present", "exported",
                   "experimental", "e1", "engine.tail/LIVE", "SAFE-TAIL"])
PROOF = rows(EVIDENCE, ["e1", SRC + ":23", "source-only", "any", "n/a", "abcdef0", "unknown"])
CONTENT = '<a id="LIVE"></a>\nLive blocks stay valid.\n<a id="RESET"></a>\nRelease first.\n'


class Documents(unittest.TestCase):
    def test_status(self):
        self.assertEqual(verify_status(STATUS, {STATUS: TABLE + "\n" + PROOF, SRC: "impl"},
                                       {"LIVE": "engine.tail"}, {"SAFE-TAIL"}, set()), (1, 1, {"LIVE"}))

    def test_bad_table(self):
        for src, dest in (("engine.tail/LIVE", "wrong/LIVE"), ("SAFE-TAIL", "SAFE-NO"),
                          ("| e1 | engine", "| e2 | engine"), ("source-only", "maybe"),
                          ("unknown", "pass"), ("abcdef0", "latest"), (SRC, "ghost.rs"),
                          ("default", 'feature = "ghost"'), ("present", "absent"), ("exported", "public")):
            body = (TABLE + "\n" + PROOF).replace(src, dest)
            with self.subTest(bad=dest), self.assertRaises(ValueError):
                verify_status(STATUS, {STATUS: body, SRC: "impl"}, {"LIVE": "engine.tail"}, {"SAFE-TAIL"}, set())

    def test_emulation_is_not_native(self):
        proof = PROOF.replace("source-only", "native").replace("n/a", "qemu-aarch64 suite").replace("unknown", "pass")
        with self.assertRaisesRegex(ValueError, "not native"):
            verify_status(STATUS, {STATUS: TABLE + "\n" + proof, SRC: "impl"},
                          {"LIVE": "engine.tail"}, {"SAFE-TAIL"}, set())

    def test_package_missing(self):
        with self.assertRaisesRegex(ValueError, "allocx-tail"):
            CHECK["validate_packages"]({}, {"allocx-tail": set()}, {}, set())

    def test_proposed_clause_cannot_be_live(self):
        doc = registry({"id": "AX-1001", "decision": "decisions/AX-1001.md", "state": "proposed",
                        "change": [patch_tail(add=["PENDING"])]})
        pages = Pages({"docs/spec/tail.md": CONTENT + '<a id="PENDING"></a>\nnot yet'})
        with self.assertRaisesRegex(ValueError, "unregistered"):
            pages.definitions(replay(doc), doc["pages"])

    def test_unrecorded_copy_edit(self):
        after = Pages({"docs/spec/tail.md": CONTENT.replace("first", "later")})
        doc = registry()
        digests, _ = after.definitions(replay(doc), doc["pages"])
        old = 'version=1\n[pages]\n"engine.tail"="spec/tail.md"\n[carried]\n"engine.tail"=["LIVE","RESET"]'
        compare = CHECK["check_older"]
        with patch.dict(compare.__globals__, {"original": lambda name, base: old if name.endswith(".toml") else CONTENT}):
            with self.assertRaisesRegex(ValueError, "editorial review"):
                compare("0" * 40, doc, digests)

    def test_links_exact_paths_and_visible_anchors(self):
        body = CONTENT + '\n```md\n<a id="FAKE"></a>\n```\n`<a id="BAD"></a>`\n<!-- <a id="NO"></a> -->'
        files = {"docs/spec/tail.md": body, "index.md": "[tail](docs/spec/tail.md#LIVE)"}
        pages = Pages(files)
        self.assertEqual(list(pages.links("index.md")), ["docs/spec/tail.md"])
        for link in ("../bad", "docs/spec/Tail.md", *(f"docs/spec/tail.md#{x}" for x in ("FAKE", "BAD", "NO"))):
            with self.subTest(link=link), self.assertRaisesRegex(ValueError, "missing"):
                pages.resolve("index.md", link)

    def test_wrong_scope_page(self):
        with self.assertRaisesRegex(ValueError, "belongs in"):
            Pages({"docs/spec/other.md": CONTENT}).definitions(replay(registry()), registry()["pages"])

    def test_missing_history(self):
        with self.assertRaisesRegex(ValueError, "20 legacy"):
            CHECK["legacy_map"]({"version": 1, "base_commit": "a" * 40, "source": []}, Pages({}), False)

    def test_old_id_across_lines_but_not_external_standard(self):
        validate = CHECK["validate_reference"]
        validate("harness.rs", "RFC 4180", {})
        for example in ("RFC" + " 0003", "RFC\n  0005", "RFC\n//! 0008", "docs/" + "plans/file.md"):
            with self.subTest(reference=example), self.assertRaisesRegex(ValueError, "old contract"):
                validate("note.md", example, {})

    def test_include(self):
        include = CHECK["validate_includes"]
        binary = {"crates/allocx-tail/src/known.bin"}
        include(SRC, 'include_bytes!("known.bin")', {}, binary)
        with self.assertRaisesRegex(ValueError, "missing include"):
            include(SRC, 'include_str!("known.bin")', {}, binary)
        with self.assertRaisesRegex(ValueError, "missing include"):
            include(SRC, 'include_bytes!("absent.bin")', {}, binary)
        with self.assertRaisesRegex(ValueError, "leaves the package"):
            include(SRC, 'include_bytes!("../../../outside.bin")', {}, {"outside.bin"})
        include(SRC, 'include_str!("inside.md")', {"crates/allocx-tail/src/inside.md": "ok"})
        with self.assertRaisesRegex(ValueError, "missing include"):
            include(SRC, 'include_str!("lost.md")', {})
        with self.assertRaisesRegex(ValueError, "leaves the package"):
            include(SRC, 'include_str!("../../../outside.md")', {"outside.md": "wrong scope"})

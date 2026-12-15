#!/usr/bin/env python3
"""Recheck a completed local run from raw samples without compiling or timing again."""

import argparse
import json
from pathlib import Path
from types import SimpleNamespace

from hash_bench import machine, report, validate as v


def verify(directory):
    def read(name):
        path = directory / name
        v.require(path.is_file() and not path.is_symlink() and path.parent == directory, "not a run file")
        return path.read_bytes()

    result = json.loads(read("summary.json"))
    plan = json.loads(read("plan.json"))
    v.require(plan["format"] == 1 and result["driver"] == plan["driver"] == machine.driver(),
              "use the driver revision that generated this run")
    recorded = result["hash_files"]
    v.require(recorded["plan.json"] == result["plan_hash"], "plan hash mismatch")
    for name, checksum in recorded.items():
        v.require(machine.digest(read(name)) == checksum, f"artifact changed: {name}")

    def rows(name):
        v.require(name + ".csv" in recorded, f"unrecorded: {name}")
        return machine.rows(directory / (name + ".csv"))

    for key in ("backend", "part", "size", "working_set", "host", "baseline", "revision"):
        v.require(plan[key] == result[key], f"different {key}")
    s = SimpleNamespace(**plan)
    frozen = s.cells
    v.check_plan(frozen, s)
    order = report.ORDER if s.baseline else ("candidate",)
    core = [r for r in frozen if r["id"].startswith("core.")]
    collect = s.part in ("api", "all")
    for role in sorted(set(order)):
        if frozen:
            found = rows(role + "-verify")
            if collect:
                found.extend(rows(role + "-collect-verify"))
            v.require(found == frozen, "preflight changed")
        if core:
            space = rows(role + "-space")
            v.space(space, core)
            v.diagnostics(rows(role + "-structure"), core)
            if result["selected_attempt"] is not None:
                v.diagnostics(rows(role + "-tail"), core, space=space)
        if core or s.part == "maintenance":
            v.failures(rows(role + "-failure"))
        if s.part in ("maintenance", "all"):
            v.rehash(rows(role + "-rehash"))
            for name in ("reserve", "growth", "equal", "growth-equal"):
                v.replay(rows(role + "-" + name), name, s.legacy_rounds)
    selected = result["selected_attempt"]
    scores = {}
    if selected is not None:
        v.require(selected == 0 or (selected == 1 and not s.quick), "bad retry")
        for attempt in range(selected + 1):
            runs = []
            floor = s.floor_ms * 1_000_000 * (2 ** attempt)
            for i, variant in enumerate(order):
                suffix = f"{attempt}-{i}-{variant}"
                data = rows("time-" + suffix)
                if collect:
                    data.extend(rows("collect-" + suffix))
                runs.append(v.timing(data, frozen, s.cycles, floor))
            scores = json.loads(json.dumps(report.summarize(runs, order)))
            attempt_data = json.loads(read(f"attempt-{attempt}.json"))
            v.require(attempt_data == {"floor_ns": floor, "timing": scores}, "incorrect attempt")
            if attempt == 0 and not s.quick:
                v.require(report.noisy(scores) == (selected == 1), "retry must follow controls")
    v.require(scores == result["timing"] and report.counts(scores) == result["counts"], "incorrect scores")
    print(f"verified: {len(recorded)} artifacts, {len(frozen)} traces, {len(scores)} timed cases")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    try:
        verify(parser.parse_args().directory.resolve())
    except (ValueError, KeyError, OSError, TypeError) as error:
        parser.exit(2, f"invalid hash run: {error}\n")

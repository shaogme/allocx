"""Rebuild and compare archived summaries without changing the evidence."""
import argparse
import csv
import json
import shutil
import tempfile
from pathlib import Path

import policy
import score
import search
from build import DEGREES, FROZEN, HERE, SELECT, sha


def validate_manifest(directory):
    manifest = json.loads((directory / "manifest.json").read_text())
    if manifest["sources"] != FROZEN:
        raise ValueError("wrong production snapshot")
    scripts = {p.name: sha(p) for p in HERE.iterdir() if p.suffix in (".rs", ".py")}
    for name, digest in manifest["files"].items():
        if scripts.get(name) != digest:
            raise ValueError(f"probe changed: {name}")


def compare(before, after):
    if sha(before) != sha(after):
        raise ValueError(f"summary does not match: {before.name}")


def export_tables(data, dest, phases):
    dest.mkdir()
    with (dest / "degrees.csv").open("x", newline="") as f:
        writer = csv.writer(f, lineterminator="\n")
        for phase in phases:
            with (data / f"g1/{phase}-summary.csv").open(newline="") as source:
                reader = csv.reader(source)
                header = next(reader)
                if phase == "screen":
                    writer.writerow(["phase", *header])
                writer.writerows([phase, *row] for row in reader if row[3].isdigit())
    with (data / "g2/summary.csv").open(newline="") as src, (
            dest / "search.csv").open("x", newline="") as dst:
        reader, writer = csv.reader(src), csv.writer(dst, lineterminator="\n")
        writer.writerow(next(reader))
        writer.writerows(r for r in reader if r[4] in ("hit", "gap") or r[5] == "avx2")
    shutil.copyfile(data / "contracts/policy.csv", dest / "policy.csv")


def replay(data, export=None):
    for name in ("g1", "g2"):
        validate_manifest(data / name)
    with tempfile.TemporaryDirectory(prefix="allocx-replay-") as tmp:
        root = Path(tmp)
        g1 = shutil.copytree(data / "g1", root / "g1")
        g2 = shutil.copytree(data / "g2", root / "g2")
        checks = shutil.copytree(data / "contracts", root / "contracts")
        degrees = (*DEGREES, 128)
        records = (g1 / "verify.txt").read_text().splitlines()
        if records != [f"degree={d},leaf_gaps={2*d},child_edges={2*d},rollbacks={10*d}"
                       for d in degrees]:
            raise ValueError("incomplete G0 exercise")
        policy.report(checks / "caps.csv", g1)
        compare(data / "contracts/policy.csv", checks / "policy.csv")
        selection = score.choose(score.summarize(g1, "screen", SELECT))
        if selection != json.loads((g1 / "selection.json").read_text()):
            raise ValueError("selection differs")
        phases = ["screen"]
        if selection:
            summary = score.summarize(g1, "confirm", selection)
            phases.append("confirm")
            if score.noisy(summary):
                summary = score.summarize(g1, "long", selection)
                phases.append("long")
            score.verdict(summary, selection)
        for phase in phases:
            filename = f"{phase}-summary.csv"
            compare(data / "g1" / filename, g1 / filename)
        search.summarize(g2)
        compare(data / "g2/summary.csv", g2 / "summary.csv")
        if export:
            export_tables(root, export, phases)
        print("Validated geometry, cap, degree, and search summaries")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path, help="directory containing g1/, g2/, and contracts/")
    parser.add_argument("--export", type=Path, help="new directory for the compact tables")
    args = parser.parse_args()
    replay(args.data, args.export)

"""Check private-degree rollback, lifetimes, small requests and rounding."""
import argparse
import os
import subprocess
import tempfile
from pathlib import Path

from build import DEGREES, FLAGS, HERE, library, snapshot, variant

CORE = """[package]
name = "allocx-core"
version = "0.0.0"
edition = "2024"
"""
TREE = """[package]
name = "allocx-btree"
version = "0.0.0"
edition = "2024"

[features]
diagnostics = []
panic-api = []

[dependencies]
allocx-core = { path = "../allocx-core" }

[[bin]]
name = "contracts"
path = "contracts.rs"
"""


def run_checks(root, output, miri):
    src = snapshot(root)
    if miri:
        (src / "allocx-core/Cargo.toml").write_text(CORE)
    else:
        core = library(root, "core", src / "allocx-core/src", [])
        print("degree,family,limit,granule,inserted,backing", file=output, flush=True)
    for t in ((2, 32, 128) if miri else (*DEGREES, 128)):
        d = src / f"case{t}"
        variant(src / "allocx-btree/src", d / "src", t)
        with (d / "src/map.rs").open("a") as f:
            f.write("\n" + (HERE / "lookup.rs").read_text())
        program = HERE / "contracts.rs"
        if miri:
            (d / "Cargo.toml").write_text(TREE)
            (d / "contracts.rs").write_bytes(program.read_bytes())
            env = dict(os.environ, CARGO_TARGET_DIR=str(root / "target"),
                       MIRIFLAGS="-Zmiri-strict-provenance")
            subprocess.run(["cargo", "+nightly", "miri", "run", "--offline",
                            "--bin", "contracts", "--", str(t)], cwd=d, env=env, check=True)
            print(f"strict provenance: t={t} ok", file=output, flush=True)
        else:
            tree = library(root, "btree", d / "src", core)
            binary = root / "contracts"
            subprocess.run(FLAGS + [*core, *tree, "-L", root, program, "-o", binary], check=True)
            subprocess.run([binary, str(t), "caps"], stdout=output, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path, help="new file: cap CSV or Miri log")
    parser.add_argument("--miri", action="store_true", help="strict provenance on t=2,32,128")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="allocx-edges-") as tmp, args.out.open("x") as f:
        run_checks(Path(tmp), f, args.miri)

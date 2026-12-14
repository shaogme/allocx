"""Build pinned private-degree lab crates outside the checkout, never edit crate sources."""
import hashlib
import json
import os
from pathlib import Path
from subprocess import check_output, run

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
FROZEN = "85f6f2f9725fc6eab041cb367ce377b7fe2abb332959f83a20c9dcfa63040110"
SELECT = {"s": (8, 12, 16, 21, 32, 42), "m": (8, 10, 12, 16, 21),
          "b": (8, 4, 2), "a": (8, 4, 2)}
DEGREES = sorted({t for ts in SELECT.values() for t in ts})
FLAGS = ["rustc", "--edition=2024", "-Dwarnings", "-Copt-level=3", "-Ccodegen-units=1"]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def snapshot(out):
    paths = sorted(p for name in ("btree", "core")
                   for p in (ROOT / "crates" / f"allocx-{name}" / "src").rglob("*.rs"))
    paths.append(ROOT / "docs/safety/core-allocation-contracts.md")
    h = hashlib.sha256()
    for path in paths:
        rel = path.relative_to(ROOT)
        raw = path.read_bytes()
        h.update(rel.as_posix().encode() + b"\0" + hashlib.sha256(raw).digest())
        dest = out / rel
        dest.parent.mkdir(exist_ok=True, parents=True)
        dest.write_bytes(raw)
    if h.hexdigest() != FROZEN:
        raise ValueError("unrecognized btree/core sources: review and re-pin before measuring")
    return out / "crates"


def variant(src, dest, t):
    for path in src.rglob("*.rs"):
        copy = dest / path.relative_to(src)
        copy.parent.mkdir(exist_ok=True, parents=True)
        content = path.read_text()
        if path.name == "node.rs":
            before = "const MIN_DEGREE: usize = 8;"
            if content.count(before) != 1 or not 2 <= t <= 128:
                raise ValueError("invalid degree or template")
            content = content.replace(before, f"const MIN_DEGREE: usize = {t};")
            content += "\n" + (HERE / "layout.rs").read_text()
        copy.write_text(content)


def library(path, name, src, flags):
    target = path / f"liballocx_{name}.rlib"
    run(FLAGS + ["--crate-name", f"allocx_{name}", "--crate-type=rlib",
                 src / "lib.rs", *flags, "-o", target], check=True)
    return ["--extern", f"allocx_{name}={target}"]


def build(out, degrees, targets=()):
    src = snapshot(out)
    core = library(out, "core", src / "allocx-core" / "src", [])
    for t in degrees:
        dest = out / f"d{t}"
        variant(src / "allocx-btree" / "src", dest, t)
    for target in targets:
        td = out / target
        td.mkdir()
        opts = ["--target", target]
        tcore = library(td, "core", src / "allocx-core" / "src", opts)
        for t in degrees:
            library(td, "btree", out / f"d{t}", opts + tcore)
    # Compile the baseline twice from the same paths. Independent rustc calls
    # can still emit identical binaries; record rather than assume diversity.
    for t in [*degrees, "repeat"]:
        srcdir = out / f"d{8 if t == 'repeat' else t}"
        for kind in (["time"] if t == "repeat" else ["audit", "time"]):
            opts = ["--cfg", 'feature="diagnostics"'] if kind == "audit" else []
            tree = library(out, "btree", srcdir, core + opts)
            flags = ["--cfg", "audit"] if kind == "audit" else []
            env = dict(os.environ, DEGREE=str(8 if t == "repeat" else t))
            run(FLAGS + [*core, *tree, "-L", out, *flags, HERE / "probe.rs",
                         "-o", out / f"{kind}{t}"], check=True, env=env)
        print("checked and compiled", t, flush=True)
    run(FLAGS + ["--cfg", "standard", HERE / "probe.rs", "-o", out / "timestd"], check=True)
    return {p.name: sha(p) for p in out.glob("time*") if p.is_file()}


def metadata(out, bins, targets):
    artifacts = {p.name: sha(p) for p in sorted(HERE.iterdir()) if p.suffix in (".py", ".rs")}
    info = dict(sources=FROZEN, files=artifacts, binaries=bins, flags=FLAGS[1:],
                compiler=check_output(["rustc", "-Vv"], text=True),
                kernel=os.uname().release, affinity=sorted(os.sched_getaffinity(0)),
                targets=list(targets))
    (out / "manifest.json").write_text(json.dumps(info, indent=2, sort_keys=True) + "\n")

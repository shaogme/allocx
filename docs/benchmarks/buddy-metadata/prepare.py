"""Generate private A0/A1/A2 crates outside the checkout; never patch the library."""

import json
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = "a836e358735486ec330eac93b19b54ef81b3a32c"
WORK = Path(sys.argv[1]).resolve()
SHARED = {
    f"allocx-{name}": REPO / "crates" / f"allocx-{name}"
    for name in ["core", "index", "source"]
}


def baseline(name):
    return subprocess.check_output(
        ["git", "-C", REPO, "show", f"{BASE}:crates/allocx-{name}/src/lib.rs"],
        text=True,
    )


def manifest(dest, name, dependencies, diagnostics=()):
    files = "".join(
        f"{crate} = {{ path = {json.dumps(str(path))} }}\n"
        for crate, path in dependencies.items()
    )
    (dest / "Cargo.toml").write_text(
        f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n'
        f"[features]\ndiagnostics = {json.dumps(diagnostics)}\n"
        f"[dependencies]\n{files}"
    )


def replace(text, old, new):
    if old not in text:
        raise ValueError(f"stage overlay no longer matches: {old!r}")
    return text.replace(old, new)


def wide_index():
    # Same algorithm, enum branches and machine-word stacks as the baseline;
    # pass the storage columns as borrows instead of storing self-pointers.
    legacy = baseline("index")
    types = legacy[legacy.index("#[derive"):legacy.index("/// Binary Patricia")]
    types = replace(types, "struct Branch {", "pub struct Fork {")
    control = """
impl Default for Fork {
    fn default() -> Self {
        Self { bit: 0, child: [Node::Leaf(0); 2] }
    }
}

pub struct Columns<'a> {
    pub keys: &'a mut [usize],
    pub forks: &'a mut [Fork],
    pub leaves_free: &'a mut [usize],
    pub forks_free: &'a mut [usize],
}

pub struct Directory {
    root: Option<Node>,
    len: usize,
}

impl Directory {
    pub const LIMIT: usize = u32::MAX as usize / 2;

    pub fn initialize(c: &mut Columns<'_>) -> Option<Self> {
        for i in 0..c.keys.len() {
            c.leaves_free[i] = i;
            c.forks_free[i] = i;
        }
        Some(Self { root: None, len: 0 })
    }
"""
    body = legacy[legacy.index("    /// Number of keys"):legacy.index("/// K disjoint")]
    body = body[:body.index("    /// Looks up a full")] + body[body.index("    /// Returns the lookup"):]
    for field in ["keys", "forks_free", "leaves_free", "forks"]:
        body = replace(body, f"self.{field}", f"c.{field}")
    for old, new in [
        ("descend(&self,", "descend(&self, c: &Columns,"),
        (".descend(root, key)", ".descend(c, root, key)"),
        ("= Branch {", "= Fork {"),
        ("lookup(&self,", "lookup(&self, c: &Columns,"),
        ("insert(&mut self,", "insert(&mut self, c: &mut Columns,"),
        ("remove(&mut self,", "remove(&mut self, c: &mut Columns,"),
    ]:
        body = replace(body, old, new)
    return types + control + body


def make_stage(stage):
    dest = WORK / stage
    src = dest / "src"
    src.mkdir(parents=True)
    manifest(dest, stage, SHARED)
    if stage == "a0":
        (src / "lib.rs").write_text(baseline("buddy"))
        return
    for rust in (REPO / "crates/allocx-buddy/src").glob("*.rs"):
        text = rust.read_text().replace("use allocx_index::", "use crate::wide::")
        if rust.name == "lib.rs":
            text = replace(text, "mod engine;", "mod wide;\nmod engine;")
        if rust.name == "geometry.rs":
            text = replace(text, "Layout::array::<u32>", "Layout::array::<usize>")
            if stage == "a1":
                text = replace(
                    text,
                    "(self.options.root_order - self.options.min_order + 1) as usize",
                    "usize::BITS as usize",
                )
        if rust.name == "storage.rs":
            text = replace(text, "[u32; N]", "[usize; N]")
        if rust.name == "engine.rs" and stage == "a1":
            text = replace(text, "(order - self.options.min_order) as usize", "order as usize")
        (src / rust.name).write_text(text)
    (src / "wide.rs").write_text(wide_index())


if WORK.is_relative_to(REPO):
    raise SystemExit("use an empty output directory outside the checkout")
WORK.mkdir(exist_ok=True, parents=True)
if any(WORK.iterdir()):
    raise SystemExit("output directory must be empty")
deps = SHARED.copy()
for name in ["a0", "a1", "a2"]:
    make_stage(name)
    deps[name] = WORK / name
for name in ["buddy", "buffer", "vm"]:
    deps[f"allocx-{name}"] = REPO / "crates" / f"allocx-{name}"
manifest(
    WORK, "buddy-matrix", deps,
    ["a0/diagnostics", "a1/diagnostics", "a2/diagnostics", "allocx-buddy/diagnostics"],
)
(WORK / "src").mkdir()
shutil.copy(HERE / "bench.rs", WORK / "src/main.rs")
for name in ["build.rs", "stack.c"]:
    shutil.copy(HERE / name, WORK / name)

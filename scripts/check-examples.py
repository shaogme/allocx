"""Verify the application workspace through the same entry points used by readers."""
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = ROOT / "examples"
FEATURES = {
    "bounded-ingest": {"buddy", "buffer", "quota", "source", "vec"},
    "booking-calendar": {"arena", "buffer", "rangemap", "source"},
    "network-checkpoint": {"arena", "buffer", "graph", "serde", "source"},
}


def run(*args, cwd=EXAMPLES, capture=False):
    print("+", *args, flush=True)
    return subprocess.run(args, cwd=cwd, check=True, text=True,
                          stdout=subprocess.PIPE if capture else None).stdout


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def workspace(cwd):
    return json.loads(run("cargo", "metadata", "--format-version", "1",
                          "--locked", "--no-deps", cwd=cwd, capture=True))


def main():
    production = workspace(ROOT)
    apps = workspace(EXAMPLES)
    require(Path(apps["workspace_root"]) == EXAMPLES, "not a standalone workspace")
    packages = {item["name"]: item for item in apps["packages"]}
    names = {"allocx-example-" + name for name in FEATURES}
    require(set(packages) == names, f"unexpected example packages: {list(packages)}")
    ids = {p["id"] for p in packages.values()}
    for key in ["workspace_members", "workspace_default_members"]:
        require(set(apps[key]) == ids, f"incomplete examples {key}")
        require(ids.isdisjoint(production[key]), f"examples leaked into production {key}")
    for p in production["packages"]:
        require(not any(dep["name"] in names for dep in p["dependencies"]),
                f"example dependency in production {p['name']}")
    require(all(p["publish"] == [] for p in packages.values()), "publishable example")
    run("cargo", "fmt", "--all", "--", "--check")
    run("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")
    run("cargo", "test", "--workspace", "--locked")
    for name, features in FEATURES.items():
        package = "allocx-example-" + name
        tree = run("cargo", "tree", "--locked", "-p", package, "--edges", "normal",
                   "--prefix", "none", "--format", "{p}|{f}", capture=True)
        records = {s.split("|", 1)[0].split()[0]: set(s.split("|", 1)[1].split(","))
                   for s in tree.splitlines() if " (*)" not in s}
        require(records.get("allocx") == features, f"{name}: unexpected facade features")
        forbidden = {"allocx-bench", "allocx-testkit"}
        if name != "network-checkpoint":
            forbidden.update({"serde", "serde_json", "allocx-graph"})
        require(forbidden.isdisjoint(records), f"{name}: undesired ordinary dependency")
        run("cargo", "test", "--locked", "-p", package)
        run("cargo", "run", "--locked", "-p", package)
    run("cargo", "cop", "--workspace", "--all-targets", "--all-features", "--config",
        str(ROOT / "cargo-cop.toml"))


if __name__ == "__main__":
    main()

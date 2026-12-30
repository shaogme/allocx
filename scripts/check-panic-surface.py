"""Independent consumers: check every new method both present and genuinely absent.

Run from the repository root via check-fallible-traits.sh. We expect an E0599
at the *particular expression*, not simply a non-zero cargo exit status.
"""
import json
import os
import re
import signal
import subprocess
from pathlib import Path

MANIFEST = "tests/traits-contract/Cargo.toml"
EXAMPLE = Path("tests/traits-contract/examples/panic_surface.rs")


def checked(args):
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE).stdout


def enabled(f):
    output = checked(["cargo", "tree", "--locked", "--manifest-path", MANIFEST,
                      "--no-default-features", "--features", f,
                      "-e", "normal", "--prefix", "none", "--format", "{p}|{f}"])
    packages = {}
    for line in output.splitlines():
        pkg, _, features = line.partition("|")
        if " v" in pkg:
            packages[pkg.split(" v")[0]] = set(features.removesuffix(" (*)").split(","))
    return packages


def expect_missing(feature, lines):
    args = ["cargo", "check", "--locked", "--manifest-path", MANIFEST, "--example",
            "panic_surface", "--no-default-features", "--features"]
    checked(args + [feature + ",panic-api"])
    probe = subprocess.run(args + [feature, "--message-format=json"], capture_output=True, text=True)
    errors = set()
    for record in probe.stdout.splitlines():
        row = json.loads(record)
        if row.get("reason") != "compiler-message":
            continue
        msg = row["message"]
        if msg["level"] != "error":
            continue
        if (msg.get("code") or {}).get("code") != "E0599":
            raise SystemExit(msg["rendered"])
        for span in msg["spans"]:
            if not span["is_primary"] or Path(span["file_name"]).name != EXAMPLE.name:
                continue
            for no in range(span["line_start"], span["line_end"] + 1):
                name = lines.get(no)
                if name and f"`{name}`" in msg["message"]:
                    errors.add(no)
    if probe.returncode == 0 or errors != lines.keys():
        raise SystemExit(f"{feature}: missing per-method rejection at "
                         f"{sorted(lines.keys() - errors)}\n{probe.stderr}")


def verify_core_edge(feature):
    before = enabled(feature)
    after = enabled(",".join(filter(None, [feature, "panic-api"])))
    if before.keys() != after.keys():
        raise SystemExit(f"panic-api changed dependencies for {feature!r}")
    if "panic-report" in before["allocx-core"] or "panic-report" not in after["allocx-core"]:
        raise SystemExit(f"unexpected core panic-report activation for {feature!r}")
    for name in before:
        delta = (after[name] - before[name]) - {"panic-api", ""}
        if delta != ({"panic-report"} if name == "allocx-core" else set()):
            raise SystemExit(f"unexpected features for {name}: {delta}")


def expect_abort():
    result = checked(["cargo", "build", "--locked", "--manifest-path", MANIFEST,
                      "--config", 'profile.dev.panic="abort"', "--features", "vec,box,panic-api",
                      "--example", "panic_abort", "--message-format=json"])
    exe, = [r["executable"] for r in map(json.loads, result.splitlines())
            if r.get("reason") == "compiler-artifact" and r["target"]["name"] == "panic_abort"]
    # Disable core dumps without installing pre-exec hooks in a threaded child.
    if os.name == "posix":
        import resource
        resource.setrlimit(resource.RLIMIT_CORE, (0, resource.getrlimit(resource.RLIMIT_CORE)[1]))
    for args in ([], ["allocator-drop"]):
        proc = subprocess.run([exe, *args], text=True, capture_output=True, timeout=30)
        message = proc.stderr
        if (proc.returncode in (0, 42) or "panic-adapter-refusal" not in message
                or os.name == "posix" and proc.returncode != -signal.SIGABRT):
            raise SystemExit(f"expected an actual abort, got {proc.returncode}: {message}")
        if args:
            # Reject owns the allocator: its user Drop runs *before* our library raise.
            if "owned-allocator-drop" not in message or "Box::new_in" in message:
                raise SystemExit(f"wrong first panic: {message}")
        else:
            line = re.search(r"direct-caller-line=(\d+)", message)
            if (not line or not all(s in message for s in
                    ["Vec::push", "exhausted", f"panic_abort.rs:{line.group(1)}:"])):
                raise SystemExit(f"lost direct caller or underlying cause: {message}")


def main():
    # Each expression deliberately fits on a single line; reject a new shape
    # rather than silently dropping it from the acceptance matrix.
    groups = {}
    calls = None
    for no, line in enumerate(EXAMPLE.read_text().splitlines(), start=1):
        if match := re.fullmatch(r'#\[cfg\(feature = "([^"]+)"\)\]', line):
            calls = groups.setdefault(match[1], {})
        elif "let _ =" in line:
            match = re.fullmatch(r"\s*let _ = <.+>::(\w+)(?:::.+)?;", line)
            if not match or calls is None:
                raise SystemExit(f"malformed gating assertion on line {no}")
            calls[no] = match[1]
    # No *optional dependency*, collection or not, may appear just for this switch.
    verify_core_edge("")
    if enabled("panic-api").keys() != enabled("").keys():
        raise SystemExit("the facade panic feature alone changed its dependency graph")
    for feature, lines in groups.items():
        if not lines:
            raise SystemExit(f"empty fixture: {feature}")
        verify_core_edge(feature)
        expect_missing(feature, lines)
        selections = enabled(feature + ",panic-api")
        if selections.keys() != enabled(feature).keys():
            raise SystemExit(f"panic-api activated an extra dependency for {feature}")
        if any("panic-api" in flags for flags in enabled(feature + ",serde").values()):
            raise SystemExit(f"serde implicitly activated panic-api for {feature}")
        recipients = {n for n, flags in selections.items() if "panic-api" in flags}
        # allocx-traits-contract mirrors the facade's features.
        expected = {"allocx", "allocx-traits-contract",
                    "allocx-" + ("vec" if feature == "scratch" else feature)}
        if recipients != expected or any("serde" in v for v in selections.values()):
            raise SystemExit(f"wrong feature edges for {feature}: {selections}")
    expect_abort()
    print(f"Verified {sum(map(len, groups.values()))} method gates and isolated forwarding "
          f"across {len(groups)} consumer selections.")


if __name__ == "__main__":
    main()

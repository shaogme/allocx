"""Run the Android lock fatal contract outside the guest's multithreaded libtest."""
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys

from android_host import Failure, Session, install_signals, text_small, text_tail


HELPER = "parking::android_fatal_probe"
CASES = {"default": 70, "record": 70, "custom": 91}
PHASES = ["entered", "installed", "worker-ready", "pre-fatal"]


def select_artifact(lines, package_id):
    matches = []
    finished = False
    for line in lines:
        msg = json.loads(line)
        if msg["reason"] == "build-finished":
            finished = msg["success"]
        if (msg["reason"] == "compiler-artifact" and msg["package_id"] == package_id
                and msg["target"]["name"] == "allocx_lock" and msg["target"]["kind"] == ["lib"]
                and msg["profile"]["test"] and msg["executable"] is not None):
            matches.append(Path(msg["executable"]))
    if not finished or len(matches) != 1 or not matches[0].is_file():
        raise Failure(f"not_run: expected exactly one built allocx-lock libtest, found {matches}")
    return matches[0]


def build():
    pkgid = subprocess.check_output(
        ["cargo", "pkgid", "--locked", "--manifest-path", "crates/allocx-lock/Cargo.toml"],
        text=True).strip()
    output = subprocess.check_output([
        "cargo", "test", "--locked", "--lib", "--no-run", "-p", "allocx-lock",
        "--target", "aarch64-linux-android", "--message-format=json-render-diagnostics",
    ], text=True)
    return select_artifact(output.splitlines(), pkgid)


def verify(token, mode, adb_rc, out, err):
    # No PTY: the probe's stderr is independent of libtest's partially written
    # stdout line. The receipt belongs to the foreground *guest shell*, which
    # waits for the process. A local adb status alone is never an oracle.
    events = [x for x in err.splitlines() if x.startswith("ALLOCX_FATAL ")]
    receipts = [x for x in out.splitlines() if x.startswith("ALLOCX_EXIT ")]
    if len(events) != len(PHASES) or len(receipts) != 1:
        raise Failure(f"incomplete_evidence({mode}): stages={events!r}, receipts={receipts!r}, adb={adb_rc}")
    pid = None
    for event, stage in zip(events, PHASES):
        match = re.fullmatch(rf"ALLOCX_FATAL {token} {mode} ([1-9][0-9]*) {stage}", event)
        if not match or (pid is not None and pid != match[1]):
            raise Failure(f"incomplete_evidence({mode}): inconsistent phase or PID: {event!r}")
        pid = match[1]
    match = re.fullmatch(rf"ALLOCX_EXIT {token} {mode} ([0-9]+)", receipts[0])
    if not match:
        raise Failure(f"incomplete_evidence({mode}): foreign/malformed receipt")
    if adb_rc != int(match[1]):
        raise Failure(f"transport_mismatch({mode}): adb={adb_rc}, guest={match[1]}")
    if adb_rc != CASES[mode]:
        raise Failure(f"unexpected_exit({mode}): guest={adb_rc}, expected={CASES[mode]}")
    return pid


def run_probe(binary, session, timeout=30):
    pending = list(CASES)
    try:
        with session.uploaded(binary):
            _, out, _ = session.shell(
                "list", shlex.join([session.binary, "--ignored", "--exact", HELPER,
                                    "--list", "--format", "terse"]))
            if text_small(out).splitlines() != [HELPER + ": test"]:
                raise Failure("not_run: helper absent or not unique")
            for mode in CASES:
                pending.remove(mode)
                session.mode = mode
                program = shlex.join(["env", "ALLOCX_TEST_FATAL_TOKEN=" + session.token,
                                     "ALLOCX_TEST_FATAL_CHILD=" + mode, session.binary,
                                     "--ignored", "--exact", HELPER, "--nocapture", "--test-threads=1"])
                cmd = (program + '; rc=$?; printf ' +
                       shlex.quote(f"\nALLOCX_EXIT {session.token} {mode} %d\n") + ' "$rc"; exit "$rc"')
                code, stdout, stderr = session.shell(mode, cmd, limit=timeout, expect=None)
                err = text_small(stderr)
                if code != 0 and re.search(r"^adb(?:\.exe)?: (?:error: )?(?:device .*not found|device offline|closed|no devices)", err, re.M):
                    raise Failure(f"transport_lost({mode}): {text_tail(stderr)}")
                pid = verify(session.token, mode, code, text_small(stdout), err)
                session.event(mode, f"guest_exit={code} pid={pid} worker-ready pre-fatal confirmed")
    finally:
        for mode in pending:
            session.event(mode, "not_run")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--device-phase":
        run_probe(Path(sys.argv[2]), Session(total=175))
        return
    if len(sys.argv) != 1:
        raise Failure("usage: android_fatal.py")
    trials = int(os.environ.get("ALLOCX_ANDROID_FATAL_TRIALS", 1))
    if not 1 <= trials <= 30:
        raise Failure("ALLOCX_ANDROID_FATAL_TRIALS must be in 1..30")
    binary = build()
    print(f"Android cargo libtest: {os.fspath(binary)}", flush=True)
    for trial in range(1, trials + 1):
        print(f"Android lock fatal trial {trial}/{trials}", flush=True)
        # Compilation is outside the per-triple deadline. A second host
        # process enforces the wall limit even during spawn/setup/teardown.
        subprocess.run(["timeout", "--kill-after=2s", "178s", sys.executable, "-B",
                        __file__, "--device-phase", str(binary)], check=True)


if __name__ == "__main__":
    install_signals()
    try:
        main()
    except (Failure, OSError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(f"Android lock fatal validation failed: {exc}")

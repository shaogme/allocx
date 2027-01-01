#!/usr/bin/env python3
"""Offline transport fault injection. Actual Android runs belong to test-platform.sh."""
import contextlib
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

from android_fatal import CASES, HELPER, PHASES, run_probe, select_artifact
from android_host import Failure, Session, ordinary


def fake_adb(args):
    root = Path(os.environ["FAKE_ROOT"])
    bug = os.environ.get("FAKE_BUG", "")
    if args == ["version"]:
        print("Android Debug Bridge test fixture")
        return 0
    if args == ["get-serialno"]:
        print("emulator-5554")
        return 0
    if args[:2] != ["-s", "emulator-5554"]:
        return 43
    if args[2] == "push":
        stage = "push"
        def execute():
            shutil.copyfile(args[3], args[4].replace("/data/local/tmp/", str(root) + "/"))
            return 0
    else:
        if args[2:5] != ["shell", "-T", "-n"] or len(args) != 6:
            return 44
        cmd = args[5].replace("/data/local/tmp/", str(root) + "/")
        props = {"getprop ro.build.version.sdk": "35", "getprop ro.product.cpu.abilist": "x86_64,arm64-v8a",
                 "getprop ro.build.fingerprint": "test", "getprop ro.dalvik.vm.native.bridge": "fixture",
                 "uname -a": "test kernel"}
        if cmd in props:
            if bug == "abi-missing" and cmd.endswith("cpu.abilist"):
                print("x86_64")
            else:
                print(props[cmd])
            return 0
        markers = (("umask ", "mkdir"), ("chmod ", "chmod"), ("rm -f ", "cleanup"),
                   (": diagnostic;", "diagnosis"), ("--list", "list"))
        stage = next((key for marker, key in markers if marker in cmd), "test")
        for mode in CASES:
            if "ALLOCX_TEST_FATAL_CHILD=" + mode + " " in cmd:
                stage = mode
        def execute():
            if stage == "list" and bug in ("zero", "duplicate"):
                if bug == "duplicate":
                    print((HELPER + ": test\n") * 2, end="")
                return 0
            if stage == "default":
                if bug == "coincidence":
                    return 70
                if bug == "offline":
                    print("adb: device offline", file=sys.stderr)
                    return 1
                if bug == "lost-receipt":
                    cmd_without_receipt = cmd.split("; rc=$?", 1)[0]
                    return subprocess.call(["sh", "-c", cmd_without_receipt])
                if bug == "transport":
                    subprocess.call(["sh", "-c", cmd])
                    return 1
            return subprocess.call(["sh", "-c", cmd])
    with (root / "calls").open("a") as f:
        print(stage, file=f)
    if "hang-" + stage in bug.split("+"):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        time.sleep(4)
    if "fail-" + stage in bug.split("+"):
        return 42
    if bug == "held-fd" and stage == "custom":
        # A descendant inherits client stdout/stderr. It must not delay the host.
        subprocess.Popen(["sh", "-c",
                          'for i in $(seq 1 60); do if [ -e "$1/release" ]; then touch "$1/fd-done"; exit 0; fi; sleep .1; done; '
                          'touch "$1/fd-timeout" "$1/fd-done"', "sh", str(root)])
    return execute()


def fake_probe(args):
    if "--list" in args:
        print(HELPER + ": test")
        return 0
    t, m, pid = (os.environ["ALLOCX_TEST_FATAL_TOKEN"], os.environ["ALLOCX_TEST_FATAL_CHILD"],
                 os.getpid())
    bug = os.environ.get("FAKE_BUG", "")
    for phase in PHASES:
        actual = m if bug != "foreign-mode" or phase != "pre-fatal" else "other"
        token = t if bug != "foreign-token" else "0" * 32
        ident = pid if bug != "foreign-pid" or phase != "worker-ready" else pid + 1
        if not (bug == "no-ready" and phase == "worker-ready"):
            print(f"ALLOCX_FATAL {token} {actual} {ident} {phase}", file=sys.stderr, flush=True)
    if bug == "only-worker":
        time.sleep(4)
    return {"returned": 0, "wrong-mode-code": 91, "unwound": 98}.get(bug, CASES[m])


def fake_cargo(args):
    root = Path(os.environ["FAKE_ROOT"])
    with (root / "cargo_args").open("a") as f:
        print(shlex.join(args), file=f)
    if args[0] == "pkgid":
        print("fixture-lock")
    elif "--no-run" in args and "--lib" in args:
        print(json.dumps({"reason": "compiler-artifact", "package_id": "fixture-lock",
                          "target": {"name": "allocx_lock", "kind": ["lib"]}, "profile": {"test": True},
                          "executable": str(root / "fixture")}))
        print(json.dumps({"reason": "build-finished", "success": True}))
    return 0


def write_command(file, flag):
    file.write_text("#!/bin/sh\nexec " + shlex.join(
        [sys.executable, "-B", str(Path(__file__).resolve()), flag]) + ' "$@"\n')
    file.chmod(0o700)


class TransportTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.probe = self.dir / "fixture"
        write_command(self.probe, "--probe")
        write_command(self.dir / "adb", "--adb")
        emulator = self.dir / "emulator"
        emulator.write_text("#!/bin/sh" + chr(10) + "echo simulated-emulator" + chr(10))
        emulator.chmod(0o700)
        self.env = patch.dict(os.environ, {
            "PATH": str(self.dir) + os.pathsep + os.environ["PATH"],
            "FAKE_ROOT": str(self.dir), "ANDROID_SERIAL": "emulator-5554",
            "ALLOCX_ANDROID_LOG_DIR": str(self.dir / "logs"), "FAKE_BUG": "",
        })
        self.env.start()
        self.addCleanup(self.env.stop)

    def run_case(self, bug="", binary=None, session=None, exec_limit=2):
        os.environ["FAKE_BUG"] = bug
        self.trace = io.StringIO()
        with contextlib.redirect_stderr(self.trace):
            run_probe(binary or self.probe, session or Session(total=35, step=3), exec_limit)

    def test_actual_linux_worker_through_host_protocol(self):
        pkg = subprocess.check_output(["cargo", "pkgid", "--locked", "-p", "allocx-lock"], text=True).strip()
        built = subprocess.check_output(["cargo", "test", "--locked", "--no-run", "--lib",
                                         "-p", "allocx-lock", "--message-format=json"], text=True)
        self.run_case(binary=select_artifact(built.splitlines(), pkg))
        self.assertEqual((self.dir / "calls").read_text().splitlines(),
                         ["mkdir", "push", "chmod", "list", *CASES, "cleanup"])
        for mode, code in CASES.items():
            self.assertIn(f"{mode} guest_exit={code} ", self.trace.getvalue())

    def test_rejects_false_positives(self):
        for bug, failure in [("zero", "not_run"), ("duplicate", "not_run"),
                ("coincidence", "incomplete_evidence"), ("lost-receipt", "incomplete_evidence"),
                ("no-ready", "incomplete_evidence"), ("foreign-mode", "incomplete_evidence"),
                ("foreign-token", "incomplete_evidence"), ("foreign-pid", "incomplete_evidence"),
                ("returned", "unexpected_exit"), ("unwound", "unexpected_exit"),
                ("wrong-mode-code", "unexpected_exit"), ("offline", "transport_lost"),
                ("transport", "transport_mismatch")]:
            with self.subTest(bug=bug), self.assertRaisesRegex(Failure, failure):
                self.run_case(bug)

    def test_hung_stages_and_cleanup_have_separate_budgets(self):
        for bug, primary, secondary in [
            ("hang-push", "host_timeout(push)", None),
            ("hang-chmod", "host_timeout(chmod)", None),
            ("only-worker", "host_timeout(default)", None),
            ("fail-push+hang-diagnosis", "adb_error(push)", "host_timeout(diagnosis)"),
            ("fail-push+hang-cleanup", "adb_error(push)", "host_timeout(cleanup)"),
            ("hang-cleanup", "cleanup_failed", None),
        ]:
            with self.subTest(bug=bug):
                start = time.monotonic()
                # Keep deadlines generous for normal commands even on a busy CI VM.
                ses = Session(total=40, step=2, diagnosis=1, cleanup=1)
                with self.assertRaises(Failure) as caught:
                    self.run_case(bug, session=ses, exec_limit=2)
                self.assertIn(primary, str(caught.exception))
                if secondary:
                    self.assertIn(secondary, self.trace.getvalue())
                self.assertLess(time.monotonic() - start, 12)

    def test_log_fds_do_not_hold_exit_hostage(self):
        try:
            self.run_case("held-fd", exec_limit=2)
            self.assertFalse((self.dir / "fd-timeout").exists())
            self.assertIn("custom guest_exit=91", self.trace.getvalue())
        finally:
            (self.dir / "release").touch()
            # Keep the temp root until the inherited-log writer sees release.
            limit = time.monotonic() + 2
            while not (self.dir / "fd-done").exists():
                self.assertLess(time.monotonic(), limit)
                time.sleep(.02)

    def test_quoted_cargo_args_are_not_shell_code(self):
        self.probe.write_text('#!/bin/sh\n[ "$#" -eq 2 ] && [ "$1" = "a b" ] && [ "$2" = \'; echo bad\' ]\n')
        ordinary(self.probe, ["a b", "; echo bad"])

    def test_host_cancel_fails_and_cleans_own_directory(self):
        env = dict(os.environ, FAKE_BUG="hang-test")
        driver = Path(__file__).with_name("android_host.py")
        proc = subprocess.Popen([sys.executable, "-B", driver, "run", self.probe],
                                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            limit = time.monotonic() + 10
            calls = self.dir / "calls"
            while not calls.exists() or "test" not in calls.read_text().splitlines():
                self.assertLess(time.monotonic(), limit)
                time.sleep(.02)
            proc.terminate()
            _, log = proc.communicate(timeout=7)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(b"host_cancelled", log)
            self.assertIn("cleanup", calls.read_text().splitlines())
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.communicate(timeout=2)

    def test_platform_entry_requires_host_gate(self):
        write_command(self.dir / "cargo", "--cargo")
        runner = "scripts/runners/android-adb.sh"
        env = dict(os.environ, CARGO_TARGET_AARCH64_LINUX_ANDROID_RUNNER=runner,
                   ALLOCX_ANDROID_FATAL_TRIALS="2", ANDROID_API_LEVEL="21")
        for bug in ("", "lost-receipt", "abi-missing"):
            with self.subTest(bug=bug):
                log = subprocess.run(["sh", "scripts/test-platform.sh", "android", "run"],
                                     env=dict(env, FAKE_BUG=bug), capture_output=True, text=True, timeout=20)
                if not bug:
                    self.assertEqual(log.returncode, 0, log.stderr)
                    for mode, code in CASES.items():
                        self.assertEqual(log.stderr.count(f"{mode} guest_exit={code} "), 2)
                    self.assertIn("allocx-lock -- --skip loom", log.stdout)
                else:
                    self.assertNotEqual(log.returncode, 0)
                    self.assertNotIn("allocx-lock -- --skip loom", log.stdout)
                    self.assertIn("incomplete_evidence" if bug == "lost-receipt" else "ABI", log.stderr)

    def test_ordinary_binary_preserves_nonzero_exit(self):
        self.probe.write_text("#!/bin/sh\nexit 98\n")
        wrapper = Path(__file__).with_name("android-adb.sh")
        result = subprocess.run([wrapper, self.probe], capture_output=True, timeout=8)
        self.assertEqual(result.returncode, 98, result.stderr)

    def test_select_only_exact_libtest(self):
        def artifact(pkg="p", kind="lib", name="allocx_lock", test=True, exe=None):
            return json.dumps({"reason": "compiler-artifact", "package_id": pkg,
                               "target": {"kind": [kind], "name": name}, "profile": {"test": test},
                               "executable": exe})
        correct = artifact(exe=str(self.probe))
        decoys = [artifact("other", exe=str(self.probe)), artifact(kind="test", exe=str(self.probe)),
                  artifact(test=False, exe=str(self.probe)), artifact(), artifact(name="wrong", exe=str(self.probe))]
        end = json.dumps({"reason": "build-finished", "success": True})
        self.assertEqual(select_artifact([*decoys, correct, end], "p"), self.probe)
        for rows in (decoys, [correct, correct, end], [correct], [*decoys, end]):
            with self.assertRaises(Failure):
                select_artifact(rows, "p")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--adb"]:
        sys.exit(fake_adb(sys.argv[2:]))
    if sys.argv[1:2] == ["--probe"]:
        sys.exit(fake_probe(sys.argv[2:]))
    if sys.argv[1:2] == ["--cargo"]:
        sys.exit(fake_cargo(sys.argv[2:]))
    unittest.main()

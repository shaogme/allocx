"""Bounded Linux-host supervision for one selected ADB shell-v2 transport."""
import contextlib
import datetime
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid


class Failure(Exception):
    pass


class TestExit(Failure):
    def __init__(self, code):
        super().__init__(f"test/transport returned {code}")
        self.code = code


class Cancelled(Failure):
    pass


def install_signals():
    def cancel(signum, _frame):
        raise Cancelled(f"host_cancelled signal={signum}")
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, cancel)


class Session:
    def __init__(self, total=180, *, step=20, diagnosis=5, cleanup=5):
        self.deadline = time.monotonic() + total
        self.step = step
        self.diagnosis = diagnosis
        self.cleanup = cleanup
        self.token = uuid.uuid4().hex
        self.remote = "/data/local/tmp/allocx-" + self.token
        self.binary = self.remote + "/probe"
        self.serial = None
        self.mode = None
        root = os.environ.get("ALLOCX_ANDROID_LOG_DIR")
        if root:
            Path(root).mkdir(parents=True, exist_ok=True)
        self.logs = Path(tempfile.mkdtemp(prefix="android-" + self.token + "-", dir=root))
        self.event("start", f"logs={self.logs}")

    def event(self, stage, result):
        now = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds")
        print(f"[android] {now} token={self.token} serial={self.serial or '?'} {stage} {result}",
              file=sys.stderr, flush=True)

    def call(self, stage, argv, *, limit=None, reserve=None, expect=0):
        # Reserve separate budgets for diagnosis, cleanup and local reaping.
        # Neither the guest clock nor EOF on an inherited pipe controls these.
        if reserve is None:
            reserve = self.diagnosis + self.cleanup + 2
        budget = min(self.step if limit is None else limit,
                     self.deadline - time.monotonic() - reserve)
        if budget <= 0:
            raise Failure(f"host_timeout({stage}): no remaining budget")
        self.event(stage, f"begin budget={budget:.2f}s")
        stdout, stderr = (self.logs / (stage + ext) for ext in (".out", ".err"))
        deadline = time.monotonic() + budget
        with stdout.open("xb") as out, stderr.open("xb") as err:
            process = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=out,
                                       stderr=err, start_new_session=True)
            try:
                code = process.wait(timeout=max(0, deadline - time.monotonic()))
            except (subprocess.TimeoutExpired, Cancelled) as exc:
                # Client death alone never proves guest death.
                if process.returncode is None:
                    # Keep the group leader unreaped through both signals:
                    # siblings can ignore TERM even after the leader exits.
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(process.pid, signal.SIGTERM)
                    time.sleep(.15)
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(process.pid, signal.SIGKILL)
                    try:
                        process.wait(timeout=.5)
                    except subprocess.TimeoutExpired:
                        self.event(stage, "local_client_unreaped")
                if isinstance(exc, Cancelled):
                    raise
                raise Failure(f"host_timeout({stage})") from exc
        self.event(stage, f"exit={code}")
        if expect is not None and code != expect:
            raise Failure(f"adb_error({stage}) status={code}: {text_tail(stderr)}")
        return code, stdout, stderr

    def select(self):
        serial = os.environ.get("ANDROID_SERIAL")
        if not serial:
            _, out, _ = self.call("serial", ["adb", "get-serialno"])
            serial = text_small(out).strip()
        if not re.fullmatch(r"[A-Za-z0-9\[][A-Za-z0-9._:\[\]%-]{0,254}", serial) or serial == "unknown":
            raise Failure("invalid or ambiguous Android device serial")
        self.serial = serial

    def adb(self, stage, args, **kwargs):
        if not self.serial:
            raise Failure("no selected device")
        return self.call(stage, ["adb", "-s", self.serial, *args], **kwargs)

    def shell(self, stage, command, **kwargs):
        return self.adb(stage, ["shell", "-T", "-n", command], **kwargs)

    def diagnose(self):
        # Query only a PID actually observed in our mode/token log; never
        # enumerate the device or send a signal based on an old observation.
        script = ": diagnostic; echo 'guest reachable; no verified worker PID'"
        err = self.logs / (str(self.mode) + ".err")
        if self.mode and err.is_file():
            events = re.findall(rf"^ALLOCX_FATAL {self.token} {self.mode} ([1-9][0-9]*) "
                                r"(entered|installed|worker-ready|pre-fatal)$", text_small(err), re.M)
            if events and len({pid for pid, _ in events}) == 1:
                pid, last = events[-1]
                self.event("last_guest_phase", f"mode={self.mode} pid={pid} phase={last}")
                # Pin /proc/PID as the guest shell cwd before checking exe.
                # If the process vanishes we do not follow a reused PID.
                script = (f": diagnostic; cd /proc/{pid} && "
                          f'[ "$(readlink exe)" = {shlex.quote(self.binary)} ] && '
                          'cat status wchan || echo "original process unavailable"')
        self.shell("diagnosis", script, limit=self.diagnosis, reserve=self.cleanup + 1)

    @contextlib.contextmanager
    def uploaded(self, binary):
        self.select()
        try:
            self.shell("mkdir", "umask 077 && mkdir " + self.remote)
        except (Failure, OSError) as exc:
            self.event("mkdir_unconfirmed", f"{exc}; not removing {self.remote}")
            raise
        primary = None
        try:
            self.adb("push", ["push", str(binary), self.binary])
            self.shell("chmod", "chmod 700 " + self.binary)
            yield
        except (Failure, OSError) as exc:
            primary = exc
            self.event("result", str(exc))
            try:
                self.diagnose()
            except (Failure, OSError) as diag:
                self.event("diagnosis_failed", str(diag))
            self.event("quarantine", "guest termination unconfirmed on failure; do not reuse the AVD")
            raise
        finally:
            try:
                # Only remove fixed names inside our exclusively created directory.
                self.shell("cleanup", f"rm -f {self.binary} && rmdir {self.remote}",
                           limit=self.cleanup, reserve=1)
            except (Failure, OSError) as exc:
                self.event("cleanup_failed", str(exc))
                if primary is None:
                    raise Failure(f"cleanup_failed: {exc}") from exc


def text_small(path):
    with path.open("rb") as f:
        content = f.read(128 * 1024 + 1)
    if len(content) > 128 * 1024:
        raise Failure(f"protocol output too large: {path}")
    return content.decode("utf-8", errors="replace")


def text_tail(path):
    with path.open("rb") as f:
        f.seek(max(0, os.fstat(f.fileno()).st_size - 2048))
        return f.read(2048).decode("utf-8", errors="replace").strip()


def replay(path, stream):
    with path.open("rb") as f:
        # Do not chase a growing log or wait for a descendant to close its FD.
        left = os.fstat(f.fileno()).st_size
        while left:
            chunk = f.read(min(left, 65536))
            if not chunk:
                break
            stream.buffer.write(chunk)
            left -= len(chunk)
    stream.flush()


def ordinary(binary, args):
    seconds = int(os.environ.get("ALLOCX_ANDROID_TEST_SECONDS", 300))
    if not 1 <= seconds <= 1800:
        raise Failure("ALLOCX_ANDROID_TEST_SECONDS must be in 1..1800")
    session = Session(total=seconds + 120)
    with session.uploaded(Path(binary)):
        code, out, err = session.shell("test", shlex.join([session.binary, *args]),
                                       limit=seconds, expect=None)
        replay(out, sys.stdout)
        replay(err, sys.stderr)
        if code != 0:
            raise TestExit(code)


def preflight():
    session = Session(total=180)
    for stage, executable, flag in [("adb-version", "adb", "version"),
                                    ("emulator-version", "emulator", "-version")]:
        if stage == "emulator-version" and not shutil.which(executable):
            continue
        _, out, _ = session.call(stage, [executable, flag])
        session.event(stage, (text_small(out).splitlines() or ["unknown"])[0])
    session.select()
    for stage, command in [
        ("api", "getprop ro.build.version.sdk"), ("abi", "getprop ro.product.cpu.abilist"),
        ("fingerprint", "getprop ro.build.fingerprint"), ("kernel", "uname -a"),
        ("bridge", "getprop ro.dalvik.vm.native.bridge"),
    ]:
        _, out, _ = session.shell(stage, command)
        value = text_small(out).strip()
        session.event(stage, value or "unknown")
        if stage == "abi" and "arm64-v8a" not in value.split(","):
            raise Failure("required arm64-v8a ABI not advertised")
        if stage == "api" and (not value.isdecimal() or int(value) < int(os.environ.get("ANDROID_API_LEVEL", 21))):
            raise Failure("Android API level missing or below target")
    # All following clients pin this serial, including Cargo runners.
    print(session.serial)


if __name__ == "__main__":
    install_signals()
    try:
        if sys.argv[1:] == ["preflight"]:
            preflight()
        elif len(sys.argv) >= 3 and sys.argv[1] == "run":
            ordinary(sys.argv[2], sys.argv[3:])
        else:
            raise Failure("usage: android_host.py preflight | run BINARY [ARG...]")
    except TestExit as exc:
        print(str(exc), file=sys.stderr)
        sys.exit(exc.code if 0 < exc.code < 256 else 1)
    except (Failure, OSError, ValueError) as exc:
        sys.exit(f"android runner: {exc}")

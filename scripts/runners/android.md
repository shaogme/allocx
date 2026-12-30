# Android host test runner

The Cargo target is **aarch64-linux-android**. CI runs it on an API 35 Google
APIs **x86_64** AVD advertising arm64-v8a; this is not a physical ARM64 kernel.
For an already configured SDK/NDK and device, set the existing target linker
and runner from CI and run the unchanged entry point:

    bash scripts/test-platform.sh android

The preflight pins one ADB serial (set ANDROID_SERIAL to disambiguate), checks
API and advertised ABI, and records the fingerprint, kernel and native bridge
property. The cargo test runner quotes arguments for the remote shell.
Ordinary binaries have 300 seconds each, configurable with
ALLOCX_ANDROID_TEST_SECONDS (1..1800). For the lock fatal probe:

1. Cargo identifies the exact library test executable by package ID, target
   name, kind, test profile and executable. Build time is outside the device
   watchdog. The host uploads the binary once to a new private directory and
   requires exactly one matching ignored test in the guest list.
2. The host starts three fresh guest processes: default, record, custom. No
   multithreaded Android test forks or waits on another copy of itself.
   Each test still calls the real backend on a worker thread with an unwind
   canary. The guest shell waits for it and returns its status. The host checks
   a per-run token, mode, the same guest PID at entered/installed/worker-ready/
   pre-fatal, a guest receipt, and the independent shell-v2 client status.
   **Only 70 / 70 / 91 pass.** A timeout, signal, dropped transport, return 0,
   unwind 98, missing evidence or a cleanup error fails the gate.
3. Each triple has a 180-second host monotonic budget: individual setup
   commands at most 20 seconds, each mode 30, and diagnosis/cleanup 5 each.
   An independent GNU timeout supervisor caps the device-phase process including termination grace; compilation is outside that cap. CI also caps the whole Android job at 45 minutes (including installation,
   compilation and boot). Raw per-stage stdout/stderr go to regular files,
   not pipes; the runner prints their directory. ALLOCX_ANDROID_LOG_DIR
   chooses the log root. CI uploads these logs on failure where possible.
4. A local ADB client is not the guest process. On lost evidence, inspect the
   stage logs, including errors from diagnosis/cleanup. Do not reuse a failed
   AVD: the CI action tears down its disposable device. On shared devices no
   PID is guessed, signalled or claimed reaped; the operator must check the
   private directory and any residual process before reuse. The last logged
   phase is not proof of the next syscall or an explanation of a historical
   hang.

Regular tests run one triple per Rust version. For a first qualification or
a change to the harness, manually choose the CI workflow dispatch input
**android_fatal_qualification**: three independent no-snapshot boots per
toolchain, ten triples per boot. ALLOCX_ANDROID_FATAL_TRIALS (1..30) is
also available locally on a disposable, already booted device. A failed trial
ends that run; later successes on another run never erase its first result.

    python3 -B scripts/runners/test_android_host.py -v

This offline suite includes a real **Linux** worker via a simulated ADB
transport and injected transport, timeout, evidence and cancellation failures.
It validates the supervisor, not Android execution. Neither Android cross-
compilation nor a Linux run substitutes for the device gate.

#!/bin/sh
set -eu

usage() {
    echo "usage: $0 <linux-host|aarch64-linux|aarch64-linux-native|android|windows-gnu|windows-msvc> [all|check|link|run|no-alloc]" >&2
    exit 2
}

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    usage
fi

platform=$1
stage=${2:-all}
case "$platform" in
    linux-host)
        target=x86_64-unknown-linux-gnu
        runner=native
        runner_kind=native-linux
        ;;
    aarch64-linux)
        target=aarch64-unknown-linux-gnu
        runner=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER:-unconfigured}
        runner_kind=qemu-user
        ;;
    aarch64-linux-native)
        target=aarch64-unknown-linux-gnu
        runner=native
        runner_kind=native-linux-aarch64
        ;;
    android)
        target=aarch64-linux-android
        runner=${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUNNER:-unconfigured}
        runner_kind=android-emulator-or-device
        ;;
    windows-gnu)
        target=x86_64-pc-windows-gnu
        runner=${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER:-unconfigured}
        runner_kind=wine
        ;;
    windows-msvc)
        target=x86_64-pc-windows-msvc
        runner=native
        runner_kind=native-windows
        ;;
    *)
        usage
        ;;
esac

case "$stage" in
    all|check|link|run|no-alloc) ;;
    *) usage ;;
esac

echo "rustc:"
rustc -Vv
echo "target: $target"
echo "features: allocx/quota-stats-lanes allocx-sync/parking-mutex allocx-cache/thread-local allocx-cache/managed-retire"
echo "runner_kind: $runner_kind"
echo "runner: $runner"
if command -v uname >/dev/null 2>&1; then
    echo "host_os: $(uname -a)"
fi
if [ -n "${ALLOCX_NIXPKGS_REVISION:-}" ]; then
    echo "nixpkgs: $ALLOCX_NIXPKGS_REVISION"
fi
if [ -n "${ALLOCX_NIXPKGS_NAR_HASH:-}" ]; then
    echo "nixpkgs_nar_hash: $ALLOCX_NIXPKGS_NAR_HASH"
fi
if [ -n "${ANDROID_API_LEVEL:-}" ]; then
    echo "android_target_api: $ANDROID_API_LEVEL"
fi
if [ -n "${ANDROID_NDK_VERSION:-}" ]; then
    echo "android_ndk_version: $ANDROID_NDK_VERSION"
fi
if [ -n "${ANDROID_NDK_ARCHIVE_SHA1:-}" ]; then
    echo "android_ndk_archive_sha1: $ANDROID_NDK_ARCHIVE_SHA1"
fi
if [ -n "${ALLOCX_ANDROID_NDK_TREE_SHA256:-}" ]; then
    echo "android_ndk_tree_sha256: $ALLOCX_ANDROID_NDK_TREE_SHA256"
fi
case "$target" in
    aarch64-unknown-linux-gnu)
        linker=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-}
        ;;
    aarch64-linux-android)
        linker=${CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER:-}
        ;;
    x86_64-pc-windows-gnu)
        linker=${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-}
        ;;
    x86_64-pc-windows-msvc)
        linker=${CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER:-link.exe}
        ;;
    *)
        linker=
        ;;
esac
if [ -n "$linker" ]; then
    echo "target_linker: $linker"
    if [ -x "$linker" ] || command -v "$linker" >/dev/null 2>&1; then
        "$linker" --version 2>&1 | sed -n '1p' || true
    fi
fi
if [ "$stage" = all ] || [ "$stage" = run ]; then
    case "$runner_kind" in
        qemu-user)
            qemu-aarch64 --version | sed -n '1p'
            ;;
        wine)
            wine --version
            ;;
        android-emulator-or-device)
            adb version | sed -n '1p'
            if command -v emulator >/dev/null 2>&1; then
                emulator -version | sed -n '1p'
            fi
            ;;
    esac
fi
if [ "$platform" = android ] && { [ "$stage" = all ] || [ "$stage" = run ]; }; then
    android_device_api=$(adb shell getprop ro.build.version.sdk | tr -d '\r')
    android_abi_list=$(adb shell getprop ro.product.cpu.abilist | tr -d '\r')
    echo "android_device_api=$android_device_api"
    echo "android_build_fingerprint=$(adb shell getprop ro.build.fingerprint)"
    echo "android_abi_list=$android_abi_list"
    echo "android_kernel=$(adb shell uname -a)"
    case ",$android_abi_list," in
        *,arm64-v8a,*) ;;
        *)
            echo "the Android runner does not advertise the required arm64-v8a ABI" >&2
            exit 1
            ;;
    esac
    if [ -n "${ANDROID_API_LEVEL:-}" ] && [ "$android_device_api" -lt "$ANDROID_API_LEVEL" ]; then
        echo "the Android runner API level is below the target minimum API level $ANDROID_API_LEVEL" >&2
        exit 1
    fi
fi
if [ "$platform" = windows-msvc ] && [ "$stage" != check ]; then
    host_os=$(uname -s)
    case "$host_os" in
        MINGW*|MSYS*|CYGWIN*) ;;
        *)
            echo "Windows MSVC link and run stages require a native Windows runner; use the check stage for Linux preflight" >&2
            exit 1
            ;;
    esac
    cmd.exe /c ver
fi

run() {
    printf '+'
    printf ' %s' "$@"
    printf '\n'
    if "$@"; then
        echo "exit_code: 0"
    else
        status=$?
        echo "exit_code: $status"
        return "$status"
    fi
}

run_check() {
    run cargo check --target "$target" -p allocx-sys -p allocx-simd --all-features
    run cargo check --target "$target" -p allocx --no-default-features --features quota-stats-lanes,shared-book,managed-retire,vm
    for package in allocx-lock allocx-sync allocx-tls allocx-cache allocx-vm allocx-numa; do
        echo "[target-check] $target $package --no-default-features"
        run cargo check --target "$target" -p "$package" --no-default-features
    done

    echo "[target-check] $target allocx-sync parking-mutex"
    run cargo check --target "$target" -p allocx-sync --no-default-features --features parking-mutex
    echo "[target-check] $target allocx-cache thread-local"
    run cargo check --target "$target" -p allocx-cache --no-default-features --features thread-local
    echo "[target-check] $target allocx-cache managed-retire"
    run cargo check --target "$target" -p allocx-cache --no-default-features --features managed-retire
}

run_link() {
    run cargo test --lib --tests --no-run --target "$target" -p allocx-sys -p allocx-simd --all-features
    run cargo test --target "$target" -p allocx --no-default-features --features quota-stats-lanes,shared-book,managed-retire,vm --test accounting --test layered_budgets --test budget_vm --no-run
    echo "[cross-link] $target M4 test binaries"
    run cargo test --target "$target" -p allocx-lock --no-run
    run cargo test --target "$target" -p allocx-sync --no-default-features --features parking-mutex --no-run
    run cargo test --target "$target" -p allocx-tls --no-run
    run cargo test --target "$target" -p allocx-cache --no-default-features --features thread-local,managed-retire --no-run
    run cargo test --target "$target" -p allocx-vm --no-run
    run cargo test --target "$target" -p allocx-numa --no-run
}

run_tests() {
    run cargo test --lib --tests --target "$target" -p allocx-sys -p allocx-simd --all-features
    run cargo test --target "$target" -p allocx --no-default-features --features quota-stats-lanes,shared-book,managed-retire,vm --test accounting --test layered_budgets --test budget_vm
    echo "[$runner_kind-run] $target M4 integration tests"
    if [ "$runner_kind" = qemu-user ] || [ "$runner_kind" = wine ] || [ "$runner_kind" = android-emulator-or-device ]; then
        echo "[emulator-scope] Loom models are covered by the native Linux workspace job"
        if [ "$runner_kind" = qemu-user ] || [ "$runner_kind" = wine ]; then
            # A guest re-exec need not have a binfmt handler, and Wine is not
            # the Windows fast-fail ABI. Keep the mock status tests here.
            echo "[emulator-scope] process termination is checked on native Linux and Windows"
            run cargo test --target "$target" -p allocx-lock -- --skip loom --skip parking::fatal_terminates_entire_process
        else
            run cargo test --target "$target" -p allocx-lock -- --skip loom
        fi
        run cargo test --target "$target" -p allocx-sync --no-default-features --features parking-mutex -- --skip loom
        run cargo test --target "$target" -p allocx-tls -- --skip loom
        run cargo test --target "$target" -p allocx-cache --no-default-features --features thread-local,managed-retire -- --skip loom
        run cargo test --target "$target" -p allocx-vm -- --skip loom
        run cargo test --target "$target" -p allocx-numa -- --skip loom
        return
    fi

    run cargo test --target "$target" -p allocx-lock
    run cargo test --target "$target" -p allocx-sync --no-default-features --features parking-mutex
    run cargo test --target "$target" -p allocx-tls
    run cargo test --target "$target" -p allocx-cache --no-default-features --features thread-local,managed-retire
    run cargo test --target "$target" -p allocx-vm
    run cargo test --target "$target" -p allocx-numa
}

run_no_alloc() {
    if [ "$platform" = linux-host ]; then
        run sh scripts/check-no-alloc-link.sh
    else
        run sh scripts/check-no-alloc-link.sh "$target"
    fi
}

if { [ "$stage" = all ] || [ "$stage" = run ]; } && [ "$runner" = unconfigured ]; then
    echo "a runner is required for $target; configure its Cargo runner or run a compile-only stage" >&2
    exit 1
fi

case "$stage" in
    all)
        run_check
        run_link
        run_tests
        run_no_alloc
        ;;
    check) run_check ;;
    link) run_link ;;
    run) run_tests ;;
    no-alloc) run_no_alloc ;;
esac

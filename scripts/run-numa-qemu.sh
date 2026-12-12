#!/usr/bin/env bash
set -euo pipefail

toolchain=${ALLOCX_NUMA_TOOLCHAIN:-1.100.1}
if [[ ! "$toolchain" =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "invalid Rust toolchain name: $toolchain" >&2
    exit 2
fi

for command_name in git nix; do
    if ! command -v "$command_name" >/dev/null 2>&1; then
        echo "required command is missing: $command_name" >&2
        exit 2
    fi
done

workspace=$(git rev-parse --show-toplevel)
mkdir -p artifacts
work_directory=$(mktemp -d "${TMPDIR:-/tmp}/allocx-numa-qemu.XXXXXX")
result_directory="$work_directory/results"
console_log="$work_directory/console.log"
mkdir -m 0777 "$result_directory"
touch "$console_log"
printf '%s\n' "$toolchain" > "$result_directory/toolchain"
printf '%s\n' "${ALLOCX_NIXPKGS_REVISION:-unavailable}" > "$result_directory/nixpkgs-revision"
printf '%s\n' "${ALLOCX_NIXPKGS_NAR_HASH:-unavailable}" > "$result_directory/nixpkgs-nar-hash"
printf '%s\n' "kvm-with-tcg-fallback" > "$result_directory/qemu-accelerator"

cleanup() {
    status=$?
    trap - EXIT
    if [ -f "$result_directory/numa-report.txt" ]; then
        cp "$result_directory/numa-report.txt" artifacts/numa-report.txt
    fi
    if [ -f "$result_directory/vm.log" ]; then
        cp "$result_directory/vm.log" artifacts/numa-qemu-guest.log
    fi
    if [ -f "$console_log" ]; then
        cp "$console_log" artifacts/numa-qemu-console.log
    fi
    rm -rf "$work_directory"
    exit "$status"
}
trap cleanup EXIT

vm_output="$work_directory/vm"
nix build .#numa-qemu-vm \
    --no-update-lock-file \
    --no-write-lock-file \
    --out-link "$vm_output"

export ALLOCX_NUMA_WORKSPACE="$workspace"
export ALLOCX_NUMA_RESULTS="$result_directory"
NIX_DISK_IMAGE= "$vm_output/bin/run-allocx-numa-qemu-vm" > "$console_log" 2>&1

cat "$console_log"
guest_status=$(cat "$result_directory/exit-code")
if [ "$guest_status" != 0 ]; then
    echo "NUMA guest failed with exit code $guest_status" >&2
    exit "$guest_status"
fi
if [ ! -f "$result_directory/numa-report.txt" ]; then
    echo "NUMA guest did not produce a report" >&2
    exit 1
fi

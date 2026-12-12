#!/bin/sh
set -eu

: "${ALLOCX_AARCH64_SYSROOT:?enter the Nix development shell before running AArch64 tests}"
exec qemu-aarch64 -L "$ALLOCX_AARCH64_SYSROOT" "$@"

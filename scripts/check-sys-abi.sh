#!/bin/sh
# Compiles assertions against the specified target headers; never links or runs target binaries.
# Accepts GCC-compatible C compilers (including cross compilers and optional sysroot flags).
set -eu

usage() {
    echo "usage: $0 <x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-pc-windows-gnu> <cc> [cc-args...]" >&2
    exit 2
}

[ "$#" -ge 2 ] || usage
target=$1
compiler=$2
shift 2

case "$target" in
    x86_64-unknown-linux-gnu) fixture=linux-gnu.c; define=ALLOCX_ABI_X86_64 ;;
    aarch64-unknown-linux-gnu) fixture=linux-gnu.c; define=ALLOCX_ABI_AARCH64 ;;
    x86_64-pc-windows-gnu) fixture=windows-gnu.c; define=ALLOCX_ABI_X86_64 ;;
    *) usage ;;
esac
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
source_file="$root/tests/platform-abi/$fixture"

printf 'target: %s\nfixture: tests/platform-abi/%s\n' "$target" "$fixture"
"$compiler" "$@" -dumpmachine
"$compiler" "$@" --version | sed -n '1p'
"$compiler" "$@" -D"$define" -std=c11 -Wall -Werror -fsyntax-only "$source_file"
# Record the actual target headers' version macros rather than the host SDK version.
macros=$("$compiler" "$@" -D"$define" -std=c11 -E -dM "$source_file")
printf '%s\n' "$macros" | grep -E '^#define (__GLIBC__|__GLIBC_MINOR__|__MINGW64_VERSION_(MAJOR|MINOR|BUGFIX)) '
printf '%s: C header static assertions passed (compile-only)\n' "$target"

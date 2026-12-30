#!/bin/sh
set -eu

if [ "$#" -gt 1 ]; then
    echo "usage: $0 [target-triple]" >&2
    exit 2
fi

target=${1:-}
manifest=tests/no-alloc-link/Cargo.toml

target_root=$(cargo metadata --manifest-path "$manifest" --format-version 1 --no-deps \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
case "$target" in
    *windows*) binary_suffix=.exe ;;
    *) binary_suffix= ;;
esac
# Explicit native target keeps the freestanding linker flags off host build scripts
# (serde and serde_core both run ordinary hosted build-time programs).
build_target=${target:-$(rustc -vV | sed -n 's/^host: //p')}
binary="$target_root/$build_target/debug/allocx-no-alloc-link$binary_suffix"

if [ "$target" = x86_64-pc-windows-msvc ]; then
    symbol_tool=${ALLOCX_NM:-llvm-nm}
else
    symbol_tool=${ALLOCX_NM:-nm}
fi
if ! command -v "$symbol_tool" >/dev/null 2>&1; then
    sysroot=$(rustc --print sysroot)
    host=$(rustc -vV | sed -n 's/^host: //p')
    if command -v cygpath >/dev/null 2>&1; then
        case "$sysroot" in
            [A-Za-z]:\\*) sysroot=$(cygpath -u "$sysroot") ;;
        esac
    fi
    symbol_tool="$sysroot/lib/rustlib/$host/bin/llvm-nm"
    if [ -x "$symbol_tool.exe" ]; then
        symbol_tool="$symbol_tool.exe"
    fi
fi
if ! command -v "$symbol_tool" >/dev/null 2>&1 && [ ! -x "$symbol_tool" ]; then
    echo "no symbol inspection tool found for $binary" >&2
    exit 1
fi

symbol_file=$(mktemp)
trap 'rm -f "$symbol_file"' EXIT

build_and_inspect() {
    mode=$1
    shift
    set -- --target "$build_target" "$@"
    case "$target" in
        ""|x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|aarch64-linux-android)
            RUSTFLAGS="-C link-arg=-nostartfiles -C link-arg=-Wl,-e,_start" \
                cargo build --locked --manifest-path "$manifest" "$@"
            ;;
        x86_64-pc-windows-gnu)
            cargo build --locked --manifest-path "$manifest" "$@"
            ;;
        x86_64-pc-windows-msvc)
            RUSTFLAGS="-C link-arg=/ENTRY:_start \
                -C link-arg=/SUBSYSTEM:CONSOLE \
                -C link-arg=/DEFAULTLIB:vcruntime.lib \
                -C link-arg=/DEFAULTLIB:ucrt.lib" \
                cargo build --locked --manifest-path "$manifest" "$@"
            ;;
        *)
            echo "no-alloc link check is not defined for target $target" >&2
            exit 2
            ;;
    esac

    "$symbol_tool" --defined-only --demangle "$binary" >"$symbol_file"
    if rg -q '__rust_(alloc|dealloc|realloc|alloc_zeroed|alloc_error_handler)|(^|[[:space:]])(alloc|std)::' "$symbol_file"; then
        echo "no-alloc link contains Rust alloc or std symbols: $binary" >&2
        rg '__rust_(alloc|dealloc|realloc|alloc_zeroed|alloc_error_handler)|(^|[[:space:]])(alloc|std)::' "$symbol_file" >&2
        exit 1
    fi

    # The native fixture retains demangled names; PE images may discard them.
    if [ -z "$target" ] && ! rg -q 'allocx_simd::.*count_byte' "$symbol_file"; then
        echo "no-alloc fixture did not retain the SIMD count path" >&2
        exit 1
    fi

    if [ -z "$target" ] && ! rg -q 'allocx::try_with_vec' "$symbol_file"; then
        echo "no-alloc fixture did not link the temporary Arena vector" >&2
        exit 1
    fi

    if [ -z "$target" ]; then
        for probe in 'allocx_quota::.*Book' 'allocx_quota::.*Overlap' 'allocx_shard::.*FixedPools' 'allocx_shard::.*OwnerTable'; do
            if ! rg -q "$probe" "$symbol_file"; then
                echo "no-alloc fixture did not link the allocator probe: $probe" >&2
                exit 1
            fi
        done
    fi

    if [ -z "$target" ]; then
        for probe in 'regex_paths::exercise' 'allocx_regex::.*try_compile_in' 'allocx_regex::.*try_captures_at' 'allocx_regex::.*FindCursor.*next_into'; do
            if ! rg -q "$probe" "$symbol_file"; then
                echo "no-alloc fixture did not retain the Regex path: $probe" >&2
                exit 1
            fi
        done
    fi

    if [ -z "$target" ] && ! rg -q 'allocx_graph::' "$symbol_file"; then
        echo "no-alloc fixture did not link the graph edit or traversal probe" >&2
        exit 1
    fi

    if [ -z "$target" ] && ! rg -q 'capability_roundtrip' "$symbol_file"; then
        echo "no-alloc fixture did not retain the collection capability probe" >&2
        exit 1
    fi

    if [ -z "$target" ] && ! rg -q 'allocx_hash::' "$symbol_file"; then
        echo "no-alloc fixture did not link the hash collection probes" >&2
        exit 1
    fi

    if [ -z "$target" ] && ! rg -q 'allocx_indexmap::' "$symbol_file"; then
        echo "no-alloc fixture did not link the ordered hash probes" >&2
        exit 1
    fi

    if [ -z "$target" ]; then
        for probe in 'allocx_interop::import::' 'allocx_interop::export::'; do
            if ! rg -q "$probe" "$symbol_file"; then
                echo "no-alloc fixture did not link the allocator bridge: $probe" >&2
                exit 1
            fi
        done
    fi

    if [ -z "$target" ] && ! rg -q 'allocx_deque::.*try_splice_range' "$symbol_file"; then
        echo "no-alloc fixture did not link the domain transfer probe" >&2
        exit 1
    fi

    if [ -z "$target" ] && [ "$mode" = "inspect-ext" ]; then
        for probe in 'allocx_core::.*with_diagnostics' 'allocx_lock::.*ProfiledFifoRawMutex' 'allocx_cache::.*ClassEvents'; do
            if ! rg -q "$probe" "$symbol_file"; then
                echo "no-alloc fixture did not link the diagnostic probe: $probe" >&2
                exit 1
            fi
        done
    fi

    if [ -z "$target" ]; then
        for probe in 'indextree_paths::exercise' 'allocx_indextree::.*erase_live_subtree'; do
            if ! rg -q "$probe" "$symbol_file"; then
                echo "no-alloc fixture did not link the ordered forest probe: $probe" >&2
                exit 1
            fi
        done
    fi

    if [ -z "$target" ]; then
        if [ "$mode" = panic-api ]; then
            for probe in 'panic_paths::exercise' 'panic_paths::record' 'allocx_core::.*PanicReport>?::raise'; do
                rg -q "$probe" "$symbol_file" || { echo "missing panic report: $probe" >&2; exit 1; }
            done
        elif rg -q 'allocx_core::.*PanicReport>?::' "$symbol_file"; then
            echo "unexpected panic report in $mode" >&2; exit 1
        fi
    fi

    if [ -z "$target" ] && [ "$mode" = serde ]; then
        for probe in "serde_paths::exercise" "serde_coverage::exercise" "allocx_graph::snapshot" "allocx_indextree::snapshot" "allocx_btree::serde_impl" "allocx_hash::serde_impl" "allocx_deque::serde_impl" "allocx_binary_heap::serde_impl"; do
            rg -q "$probe" "$symbol_file" || { echo "missing real no-alloc serde path: $probe" >&2; exit 1; };
        done
        # Require both bit wire versions and the graph encoder with the concrete fixture writer.
        for probe in 'allocx_bitvec::BitVec.*::serialize.*serde_coverage::writer::Writer' \
            'allocx_bitvec::.*BitWireV2.*::serialize.*serde_coverage::writer::Writer' \
            'allocx_graph::snapshot::GraphSnapshot.*::serialize.*serde_coverage::writer::Writer'; do
            if ! rg -q "$probe" "$symbol_file"; then
                echo "missing real no-alloc serde encode path: $probe" >&2
                exit 1
            fi
        done
    fi

    echo "no-alloc link passed: mode=$mode target=${target:-host} binary=$binary symbols=$symbol_tool"
}

build_and_inspect default
build_and_inspect panic-api --features panic-api
build_and_inspect inspect-ext --features inspect-ext
build_and_inspect serde --features serde

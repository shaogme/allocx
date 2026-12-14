#!/usr/bin/env bash
# Run from the repository root. No timing builds include diagnostics.
set -euo pipefail
base=ecb2bc737ff7ed3a985c2c3c9f05a6b34dbd76c8
doc=docs/benchmarks/btree-range-fork
d=$(realpath -m "${1:?scratch path}")
shift
export CARGO_INCREMENTAL=0
unset RUSTFLAGS
mkdir -p "$d"
for side in "$@"; do
    tree="$d/src-$side"
    mkdir "$tree"
    git archive "$base" | tar x -C "$tree"
    cp crates/allocx/benches/collections/common.rs "$tree/crates/allocx/benches/collections/"
    lib=crates/allocx-btree/src
    case "$side" in
        A|A2) ;;
        F1|F2|E1)
            python3 -B "$doc/variants.py" "$tree/$lib" "$side"
            ;;
        *) exit 2 ;;
    esac
    export CARGO_TARGET_DIR="$d/target-$side"
    build=(cargo build --release --locked --manifest-path "$tree/Cargo.toml")
    "${build[@]}" -p allocx-btree --example lookup
    cp "$CARGO_TARGET_DIR/release/examples/lookup" "$d/$side.lookup"
    if [[ $side == A || $side == A2 ]]; then
        "${build[@]}" -p allocx --features benchmark-collections --bench collections --example btree_probe
        cp "$(find "$CARGO_TARGET_DIR/release" -executable -type f -name 'collections-*' -print -quit)" "$d/$side.collections"
        cp "$CARGO_TARGET_DIR/release/examples/btree_probe" "$d/$side.probe"
    fi
    if [[ $side == A ]]; then
        "${build[@]}" -p allocx-btree --example lookup --features diagnostics
        cp "$CARGO_TARGET_DIR/release/examples/lookup" "$d/$side.classify"
        for n in 32768 33911; do
            for seed in 5363638864401797641 2611923443488327891 11400714819323198485; do
                "$d/$side.classify" "$n" "$seed" "$d/$n-$seed.keys" > "$d/$n-$seed.profile"
            done
        done
    fi
done

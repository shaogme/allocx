#!/usr/bin/env bash
set -euo pipefail
d=$(realpath "${1:?scratch path}")
doc=docs/benchmarks/btree-range-fork
for side in A F1 F2 E1; do
    tree="$d/count-$side"
    mkdir "$tree"
    git archive ecb2bc737ff7ed3a985c2c3c9f05a6b34dbd76c8 | tar x -C "$tree"
    lib="$tree/crates/allocx-btree"
    cp "$d/src-$side/crates/allocx-btree/src/"{iter,search}.rs "$lib/src/"
    python3 -B "$doc/instrument.py" "$lib"
    export CARGO_TARGET_DIR="$d/counter-target-$side"
    cargo build --release --locked --manifest-path "$tree/Cargo.toml" -p allocx-btree --example cost --features diagnostics
    for n in 32768 33911; do
        for seed in 5363638864401797641 2611923443488327891 11400714819323198485; do
            "$CARGO_TARGET_DIR/release/examples/cost" "$n" "$seed" > "$d/$side-$n-$seed.cost"
        done
    done
done

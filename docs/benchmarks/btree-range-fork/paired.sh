#!/usr/bin/env bash
set -euo pipefail
d=$(realpath "${1:?scratch path}")
doc=docs/benchmarks/btree-range-fork
export CARGO_INCREMENTAL=0
unset RUSTFLAGS
for side in A A2 F1 F2; do
    tree="$d/src-$side"
    ex="$tree/crates/allocx-btree/examples"
    python3 -B "$doc/paired.py" "$ex"
    export CARGO_TARGET_DIR="$d/target-$side"
    cargo build --release --locked --manifest-path "$tree/Cargo.toml" -p allocx-btree --example paired
    cp "$CARGO_TARGET_DIR/release/examples/paired" "$d/$side.paired"
done

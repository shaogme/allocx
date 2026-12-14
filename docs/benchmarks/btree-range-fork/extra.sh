#!/usr/bin/env bash
set -euo pipefail
d=$(realpath "${1:?scratch path}")
kind=${2:?example name}
shift 2
doc=docs/benchmarks/btree-range-fork
unset RUSTFLAGS
export CARGO_INCREMENTAL=0
for side in "$@"; do
    tree="$d/src-$side"
    ex="$tree/crates/allocx-btree/examples"
    mkdir -p "$ex/$kind"
    cp "$ex/lookup/input.rs" "$ex/$kind/input.rs"
    cp "$doc/$kind.rs" "$ex/$kind/main.rs"
    export CARGO_TARGET_DIR="$d/target-$side"
    cmd=(cargo build --release --locked --manifest-path "$tree/Cargo.toml" -p allocx-btree --example "$kind")
    "${cmd[@]}"
    cp "$CARGO_TARGET_DIR/release/examples/$kind" "$d/$side.$kind"
    if [[ $kind == guard ]]; then
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 "${cmd[@]}"
        cp "$CARGO_TARGET_DIR/release/examples/$kind" "$d/$side.single"
    fi
done

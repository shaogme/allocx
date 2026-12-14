#!/usr/bin/env bash
set -euo pipefail
d=$(realpath "${1:?scratch path}")
shift
unset RUSTFLAGS
export CARGO_INCREMENTAL=0
for side in "$@"; do
    tree="$d/src-$side"
    export CARGO_TARGET_DIR="$d/target-$side"
    cmd=(cargo build --release --locked --manifest-path "$tree/Cargo.toml" -p allocx --features benchmark-collections --example btree_probe)
    if [[ $side != E1 ]]; then cmd+=(--bench collections); fi
    "${cmd[@]}"
    cp "$CARGO_TARGET_DIR/release/examples/btree_probe" "$d/$side.probe"
    if [[ $side != E1 ]]; then
        cp "$(find "$CARGO_TARGET_DIR/release" -executable -type f -name 'collections-*' -print -quit)" "$d/$side.collections"
    fi
done

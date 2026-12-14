#!/usr/bin/env bash
set -euo pipefail
d=$(realpath "${1:?scratch path}")
doc=docs/benchmarks/btree-range-fork
cp "$doc/std.rs" "$d/standalone.rs"
sed -n -e '/^pub const BATCH/p' -e '/^pub struct Rng/p' -e '/^pub type Queries/p' -e '/^impl Rng {/,/^}$/p' \
    crates/allocx-btree/examples/lookup/input.rs > "$d/rng.rs"
rustc --edition 2024 -O "$d/standalone.rs" -o "$d/reference"

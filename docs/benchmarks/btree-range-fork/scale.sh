#!/usr/bin/env bash
# Amplify only the predefined gap/one/eight measurements in scratch copies.
set -euo pipefail
d=$(realpath "${1:?scratch path}")
shift
unset RUSTFLAGS
export CARGO_INCREMENTAL=0
for side in "$@"; do
    tree="$d/src-$side"
    ex="$tree/crates/allocx-btree/examples"
    cp -r "$ex/lookup" "$ex/scaled"
    python3 - "$ex/scaled/timing.rs" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
s = p.read_text().replace('    standard();', '''    if !["gap", "one", "eight"].iter().any(|kind| name.ends_with(&format!("/{kind}/consume"))) { return; }
    standard();''').replace('    f();', '    for _ in 0..64 { f(); }')
assert '0..64' in s and '/consume"' in s
p.write_text(s)
PY
    export CARGO_TARGET_DIR="$d/target-$side"
    cargo build --release --locked --manifest-path "$tree/Cargo.toml" -p allocx-btree --example scaled
    cp "$CARGO_TARGET_DIR/release/examples/scaled" "$d/$side.scaled"
done

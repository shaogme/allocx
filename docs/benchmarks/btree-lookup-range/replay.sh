#!/usr/bin/env bash
# Run from the repository root. Build and timing can be separated to keep the CPU idle.
set -eu
base=2872830154a419892ac7f7f5ffbe9e11210807dd
doc=docs/benchmarks/btree-lookup-range
d=$(realpath -m "${1:?first argument: fresh scratch path}")
cpu=${2:?second argument: logical CPU ID}
mode=${3:-all}
case "$mode" in all|build|screen|compat) ;; *) exit 2 ;; esac
export CARGO_INCREMENTAL=0
if [[ "$mode" == all || "$mode" == build ]]; then
    mkdir "$d"
    for side in A B; do
        tree="$d/source-$side"
        mkdir "$tree"
        git archive "$base" | tar x -C "$tree"
        btree="$tree/crates/allocx-btree"
        cp -R crates/allocx-btree/examples "$btree/"
        if [[ "$side" == B ]]; then
            cp crates/allocx-btree/src/*.rs "$btree/src/"
        fi
        # The existing harness probes sysfs even with --llc-bytes. Bypass just
        # that query in both scratch copies; do not change the repository runner.
        sed -i '/^    let root = format!("\/sys\/devices\/system\/cpu\/cpu{cpu}\/cache");/,/^    (0, cpu, single_cpu_affinity)$/c\    (0, cpu, single_cpu_affinity)' \
            "$tree/crates/allocx/benches/collections/common.rs"
        export CARGO_TARGET_DIR="$d/target-$side"
        build=(cargo build --release --locked --manifest-path "$tree/Cargo.toml")
        "${build[@]}" -p allocx-btree --example lookup
        cp "$CARGO_TARGET_DIR/release/examples/lookup" "$d/$side"
        "${build[@]}" -p allocx --features benchmark-collections --bench collections --example btree_probe
        cp "$(find "$CARGO_TARGET_DIR/release" -executable -type f -name 'collections-*' -print -quit)" "$d/$side.collections"
        cp "$CARGO_TARGET_DIR/release/examples/btree_probe" "$d/$side.probe"
        if [[ "$side" == A ]]; then
            # Add the diagnostic entry point only AFTER freezing A. Classify
            # with the old search loop, retaining A's original cursor code.
            cp crates/allocx-btree/src/{lib,map,diagnostics}.rs "$btree/src/"
            python3 - "$btree/src/search.rs" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
src = Path('crates/allocx-btree/src/search.rs').read_text()
begin = src.index('    #[cfg(feature = "diagnostics")]\n    pub fn inspect')
end = src.index('    pub fn find', begin)
method = src[begin:end].replace('Self::read_node(', 'Self::search_node(')
header = '#[cfg(feature = "diagnostics")]\nuse crate::diagnostics::BTreeSearchStep;\n'
p.write_text(header + p.read_text().replace('    pub fn find', method + '    pub fn find'))
PY
        fi
        "${build[@]}" -p allocx-btree --example lookup --features diagnostics
        cp "$CARGO_TARGET_DIR/release/examples/lookup" "$d/$side.classify"
    done
    for n in 32768 33911; do
        for seed in 5363638864401797641 2611923443488327891 11400714819323198485; do
            for side in A B; do
                "$d/$side.classify" "$n" "$seed" "$d/$side.keys" > "$d/$side.profile"
            done
            cmp "$d/A.keys" "$d/B.keys"
            cmp "$d/A.profile" "$d/B.profile"
            cp "$d/B.keys" "$d/$n-$seed.keys"
            cp "$d/B.profile" "$d/$n-$seed.profile"
        done
    done
fi
if [[ "$mode" == all || "$mode" == screen ]]; then
    for n in 32768 33911; do
        python3 -B "$doc/screen.py" "$d/AA-$n" "$d/A" "$d/A" "$d" --cpu "$cpu" --items "$n"
        python3 -B "$doc/screen.py" "$d/B-$n" "$d/A" "$d/B" "$d" --cpu "$cpu" --items "$n" \
            --noise "$d/AA-$n/summary.csv"
    done
fi
if [[ "$mode" == all || "$mode" == compat ]]; then
    python3 -B "$doc/compat.py" "$d/raw" "$d" --cpu "$cpu" --binaries "$d"
fi

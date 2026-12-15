#!/bin/sh
set -eu

cargo test --locked -p allocx-hash
cargo test --locked -p allocx-hash --features tpht-chained,diagnostics
cargo test --locked -p allocx-hash --all-features
cargo check --locked -p allocx-hash --target thumbv6m-none-eabi --all-features
export MIRIFLAGS="${MIRIFLAGS:-} -Zmiri-strict-provenance"
cargo +nightly miri test --locked -p allocx-hash --all-features --lib \
    scratch_uses_the_whole_unsigned_slot_domain
cargo +nightly miri test --locked -p allocx-hash --all-features \
    --test semantics --test ownership --test boundaries --test rehash --test rebuild_budget

# The hosted measurement controller requires Linux affinity and taskset.
# Its verification path runs no throughput or latency sampling; it still builds
# the exact, isolated release targets used by each backend.
if [ "$(uname -s)" = Linux ]; then
    python3 scripts/test-bench-hash.py
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    for backend in swiss chained; do
        python3 scripts/bench-hash.py --quick --verify-only --part all --backend "$backend" \
            --seed 1 --output-dir "$tmp/$backend"
    done
    if [ "$(uname -m)" = x86_64 ]; then
        python3 scripts/bench-hash.py --quick --verify-only --part all --backend swiss-simd \
            --seed 1 --output-dir "$tmp/swiss-simd"
    fi
fi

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

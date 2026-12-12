#!/bin/sh
set -eu

manifest=tests/traits-contract/Cargo.toml
target=thumbv6m-none-eabi
diagnostic_file=$(mktemp)
trap 'rm -f "$diagnostic_file"' EXIT

check() {
    cargo check --quiet --locked --manifest-path "$manifest" "$@"
}

reject() {
    example=$1
    expected=$2
    shift 2
    if check --example "$example" "$@" 2>"$diagnostic_file"; then
        echo "unexpectedly accepted $example" >&2
        exit 1
    fi
    if ! rg -qF "$expected" "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$example failed for the wrong reason" >&2
        exit 1
    fi
}

check
check --no-default-features --features panic-api
for feature in vec string box binary-heap deque cow rc arc btree bplus hash hash-tpht hash-simd hash-diagnostics; do
    check --no-default-features --features "$feature"
    check --no-default-features --features "$feature,panic-api"
done
check --no-default-features --features vec,string,serde
check --no-default-features --features btree,bplus
check --all-features
check --example arc_without_atomics --features arc
check --all-features --target "$target"

panic_tree=$(cargo tree --locked --manifest-path "$manifest" --features panic-api -e normal,features)
if printf '%s\n' "$panic_tree" | rg 'allocx-(vec|string|box|deque|binary-heap|btree|bplus|hash|cow|rc|arc) v'; then
    echo "panic-api pulled an optional collection into the dependency graph" >&2
    exit 1
fi
duplicates=$(cargo tree --quiet --locked --manifest-path "$manifest" --all-features -e normal -d)
if printf '%s\n' "$duplicates" | rg '^allocx-core v'; then
    echo "multiple Core identities" >&2
    exit 1
fi

reject foreign_clone E0210
reject reverse_blanket E0119 --features rc,panic-api
reject foreign_mapping E0210 --features cow,string
reject escaped_destination 'lifetime may not live long enough' --features vec
reject rc_without_panic E0277 --features rc
reject wrapper_without_panic E0277
reject deep_clone E0277 --features vec,panic-api
reject arc_without_atomics E0432 --target "$target" --features arc

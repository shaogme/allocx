#!/bin/sh
set -eu
export CARGO_TERM_COLOR=never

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
for feature in vec string box binary-heap deque cow rc arc btree hash hash-tpht hash-simd hash-diagnostics; do
    check --no-default-features --features "$feature"
    check --no-default-features --features "$feature,panic-api"
done
check --no-default-features --features vec,string,serde
check --all-features
check --example arc_without_atomics --features arc
check --all-features --target "$target"

# The panic-surface consumer below checks the complete isolated dependency tree.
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
reject unprojected_clone DescribePanic --features panic-api
reject deep_clone E0277 --features vec,panic-api
reject arc_without_atomics E0432 --target "$target" --features arc

# These capabilities do not require panic-api or implicit default handles.
for feature in thinvec slotmap indextree indexmap; do
    check --no-default-features --features "$feature"
    check --no-default-features --features "$feature,panic-api"
done
reject map_escape 'lifetime may not live long enough' --features vec
reject default_conflict E0119
rg -qF 'conflicting implementation in crate `allocx_core`' "$diagnostic_file"
reject default_missing_allocator E0277 --features vec
rg -qF 'A: Default' "$diagnostic_file"
reject default_missing_builder E0277 --features hash
rg -qF 'S: Default' "$diagnostic_file"
test "$(rg -c '^error\[E0277\]' "$diagnostic_file")" -eq 2
for feature in indextree graph; do
    reject identity_stream_absent E0277 --features "$feature"
    rg -qF 'TryFromIterIn' "$diagnostic_file"
done

# A workspace --all-features run cannot detect accidentally unified feature flags.
for feature in vec string deque binary-heap btree hash indexmap thinvec bitvec; do
    check --example iterator_standard --features "$feature,panic-api"
    reject iterator_standard E0277 --features "$feature"
    case "$feature" in
        vec|string|binary-heap|thinvec|bitvec) expected_failures=2 ;;
        btree) expected_failures=8 ;; # Map and Set for each static backend.
        *) expected_failures=4 ;;
    esac
    if [ "$(rg -c '^error\[E0277\]' "$diagnostic_file")" -ne "$expected_failures" ] \
        || ! rg -q 'trait .FromIterator<' "$diagnostic_file" \
        || ! rg -q 'trait .Extend<' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "missing independent FromIterator or Extend rejection for $feature" >&2
        exit 1
    fi
done
check --features string,serde
check --features string,serde,panic-api
check --example iterator_standard --features string,serde,panic-api
reject iterator_standard FromIterator --features string,serde
for feature in thinvec bitvec; do
    check --example extend_in_place --features "$feature,panic-api"
done
for feature in deque thinvec bitvec; do
    reject iterator_missing_allocator_default 'A: Default' --features "$feature,panic-api"
done
reject iterator_missing_builder_default 'S: Default' --features hash,panic-api
rg -qF 'FromIterator' "$diagnostic_file"
reject iterator_string IntoIterator --features string,panic-api
reject iterator_heap_mut IntoIterator --features binary-heap,panic-api
reject iterator_borrowed E0502 --features deque
rg -qF E0499 "$diagnostic_file"
reject iterator_escape E0515 --features deque

string_tree=$(cargo tree --locked --manifest-path "$manifest" --features string,panic-api -e normal,features -i allocx-vec)
if printf '%s\n' "$string_tree" | rg -q 'allocx-vec feature "panic-api"'; then
    echo "String enabled the Vec panic API" >&2
    exit 1
fi

for feature in string deque binary-heap; do
    reject sequence_negative 'no method named `capacity`' --features "$feature"
    if [ "$feature" = deque ]; then
        rg -qF 'the trait bound `T: Copy` is not satisfied' "$diagnostic_file"
    fi
done

# Each newly added inherent method must fail for the intended reason *at its own call site*.
python3 scripts/check-panic-surface.py

# External crates see the defining leaf even through a renamed facade and without
# an implicit prelude. Run feature combinations separately to avoid unification.
for feature in vec string; do
    check --example literal_hygiene --features "$feature"
    check --example literal_hygiene --features "$feature,panic-api"
done
reject literal_panic_hidden 'could not find `vec`' --features vec
reject literal_panic_hidden 'could not find `format`' --features string
reject literal_inference 'type annotations needed' --features vec
reject no_implicit_seed E0277 --features btree,serde

serde_tree=$(cargo tree --locked --manifest-path "$manifest" --features serde -e normal,features)
if printf '%s\n' "$serde_tree" | rg 'allocx-(vec|string|deque|binary-heap|btree|hash|box|thinvec|bitvec|indexmap|rangemap|cow|rc|arc|slotmap|indextree|graph) v'; then
    echo "serde alone activated a collection" >&2
    exit 1
fi
for feature in btree hash hash-tpht deque binary-heap string vec bitvec thinvec box indexmap rangemap cow rc arc slotmap indextree graph; do
    check --features "$feature,serde" --lib --target "$target"
    if cargo tree --locked --manifest-path "$manifest" --features "$feature,serde" -e normal,features | rg 'serde(_core)? feature "(std|alloc)"'; then
        echo "production serde edge activated Rust std/alloc in $feature" >&2
        exit 1
    fi
done
if cargo tree --locked --manifest-path "$manifest" --features string,serde -e normal,features -i allocx-vec | rg 'allocx-vec feature "serde"'; then
    echo "String serde activated its Vec representation's serde" >&2
    exit 1
fi
reject nested_seed_required E0599 --features btree,string,serde


# Distinct target resources are required even if A implements Default.
for feature in bitvec thinvec box indexmap rangemap cow rc arc slotmap indextree graph; do
    reject serde_explicit_domain E0277 --features "$feature,serde"
    case "$feature" in
        rangemap|indexmap) failures=2 ;;
        *) failures=1 ;;
    esac
    if [ "$(rg -c '^error\[E0277\]' "$diagnostic_file")" -ne "$failures" ]; then
        cat "$diagnostic_file" >&2
        echo "expected one missing Deserialize per public owner of $feature" >&2
        exit 1
    fi
done
for feature in slotmap indextree graph rc arc; do
    reject serde_no_identity E0277 --features "$feature,serde"
    case "$feature" in
        graph) failures=5 ;;
        *) failures=3 ;;
    esac
    if [ "$(rg -c '^error\[E0277\]' "$diagnostic_file")" -ne "$failures" ]; then
        cat "$diagnostic_file" >&2
        echo "incomplete isolation of $feature identities" >&2
        exit 1
    fi
done
for pair in 'indextree slotmap' 'graph slotmap' 'indexmap hash' 'rangemap btree' 'cow string' 'bitvec vec'; do
    set -- $pair
    edges=$(cargo tree --locked --manifest-path "$manifest" --features "$1,serde" -e normal,features -i "allocx-$2")
    if printf '%s\n' "$edges" | rg -q "allocx-$2 feature \"serde\""; then
        echo "$1 activated the internal representation's serde" >&2
        exit 1
    fi
done

# A downstream provider can implement the unsafe port/driver ABI, but safe
# callers cannot manufacture, extract, replay or swap its authority.
cargo test --quiet --locked --manifest-path "$manifest" --test budget_driver
reject budget_clone E0277
reject budget_forge E0423
reject budget_reuse E0382
reject budget_swap E0616
reject budget_finish E0133
reject budget_terminal_copy E0382

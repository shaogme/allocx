#!/bin/sh
set -eu

# The SIMD library is extractable; even optional production/build edges
# on a non-host target would break that property.
simd_tree=$(cargo tree --all-features --target all -e normal,build --prefix none -p allocx-simd)
if printf '%s\n' "$simd_tree" | rg -qv '^allocx-simd v'; then
    echo "unexpected SIMD dependency: $simd_tree" >&2
    exit 1
fi

for package in allocx-observe allocx-index allocx-core allocx-interop allocx-source allocx-buffer allocx-arena allocx-buddy allocx-slab allocx-classes allocx-quota allocx-lock allocx-sync allocx-tls allocx-shard allocx-route allocx-stats allocx-cache allocx-vec allocx-string allocx-deque allocx-binary-heap allocx-box allocx-btree allocx-cow allocx-rc allocx-arc allocx-numa allocx; do
    normal_tree=$(cargo tree --all-features -e normal,features -p "$package")
    if printf '%s\n' "$normal_tree" | rg -q '(^| )(allocx-testkit|loom|std|alloc) v'; then
        echo "a forbidden dependency appeared in the $package normal dependency graph" >&2
        exit 1
    fi
done

# Rust Allocator interop is Core-only, and the facade exposes it only with
# an explicit feature. The link fixture separately checks actual symbols.
bridge_tree=$(cargo tree --all-features --target all -e normal,build --prefix none -p allocx-interop)
if printf '%s\n' "$bridge_tree" | rg -qv '^allocx-(interop|core) v'; then
    echo "unexpected interop dependency: $bridge_tree" >&2
    exit 1
fi
no_bridge=$(cargo tree --no-default-features -e normal --prefix none -p allocx)
with_bridge=$(cargo tree --no-default-features --features interop -e normal --prefix none -p allocx)
if printf '%s\n' "$no_bridge" | rg -q '^allocx-interop v' ||
    ! printf '%s\n' "$with_bridge" | rg -q '^allocx-interop v'; then
    echo "wrong facade dependency boundary for interop" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features interop --target thumbv6m-none-eabi

# The portable sharding route must stay Core-only. Neither fixed locking
# pools nor the dynamic directory may leak into this feature.
shard_tree=$(cargo tree --no-default-features -e normal --prefix none -p allocx-shard)
if printf '%s\n' "$shard_tree" | rg -qv '^allocx-(shard|core) v'; then
    echo "unexpected default sharding dependency: $shard_tree" >&2
    exit 1
fi
for feature in sharded-allocator sharded-pools shard-owner-table; do
    cargo check -p allocx --no-default-features --features "$feature"
done
cargo check -p allocx --target thumbv6m-none-eabi --no-default-features --features sharded-allocator

# Inspect all target-specific edges of our crates. Serde itself has an intentionally
# unreachable cfg(any()) edge to serde_derive, which cargo tree --target all expands.
# Prune only that third-party subtree here and separately check the actual feature
# graph on both a hosted and a freestanding target; do not whitelist proc macros.
for serde_leaf in allocx-box allocx-thinvec allocx-bitvec allocx-indexmap allocx-rangemap allocx-cow allocx-rc allocx-arc allocx-slotmap allocx-indextree allocx-graph; do
    for target in x86_64-unknown-linux-gnu thumbv6m-none-eabi; do
        serde_tree=$(cargo tree --locked --no-default-features --features serde --target "$target" -e normal,features --prefix none -p "$serde_leaf")
        if printf '%s\n' "$serde_tree" | rg -q '^serde(_core)? feature "(alloc|std|derive|rc)"|^serde_derive v'; then
            echo "unexpected Serde feature for $serde_leaf on $target" >&2
            exit 1
        fi
    done
done

regex_tree=$(cargo tree --locked --all-features --target all -e normal,build --prefix none -p allocx-regex)
if printf '%s\n' "$regex_tree" | rg -qv '^allocx-(regex|vec|core) v'; then
    echo "unexpected Regex production dependency: $regex_tree" >&2
    exit 1
fi
if cargo tree --locked --no-default-features -e normal --prefix none -p allocx | rg -q '^allocx-regex v'; then
    echo "Regex must be opt-in" >&2
    exit 1
fi
cargo check --locked -p allocx --no-default-features --features regex --target thumbv6m-none-eabi

# BitVec must not give the hosted comparator or allocator a production edge.
bitvec_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-bitvec)
if printf '%s\n' "$bitvec_tree" | rg -qv '^(allocx-(bitvec|core|vec)|serde(_core)?) v'; then
    echo "unexpected BitVec dependency: $bitvec_tree" >&2
    exit 1
fi
no_bitvec=$(cargo tree --no-default-features -e normal --prefix none -p allocx)
with_bitvec=$(cargo tree --no-default-features --features bitvec -e normal --prefix none -p allocx)
if printf '%s\n' "$no_bitvec" | rg -q '^allocx-bitvec v' ||
    ! printf '%s\n' "$with_bitvec" | rg -q '^allocx-bitvec v'; then
    echo "wrong facade dependency boundary for BitVec" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features bitvec --target thumbv6m-none-eabi

# SlotMap must not give the hosted comparator or allocator a production edge.
thin_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-thinvec)
if printf '%s\n' "$thin_tree" | rg -qv '^(allocx-(thinvec|core)|serde(_core)?) v'; then
    echo "unexpected ThinVec production dependency: $thin_tree" >&2
    exit 1
fi
if cargo tree --no-default-features -e normal --prefix none -p allocx | rg -q '^allocx-thinvec v'; then
    echo "ThinVec must be opt-in in the facade" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features thinvec --target thumbv6m-none-eabi

slotmap_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-slotmap)
if printf '%s\n' "$slotmap_tree" | rg -qv '^(allocx-(slotmap|core|vec)|serde(_core)?) v'; then
    echo "unexpected SlotMap dependency: $slotmap_tree" >&2
    exit 1
fi
no_slotmap=$(cargo tree --no-default-features -e normal --prefix none -p allocx)
with_slotmap=$(cargo tree --no-default-features --features slotmap -e normal --prefix none -p allocx)
if printf '%s\n' "$no_slotmap" | rg -q '^allocx-slotmap v' ||
    ! printf '%s\n' "$with_slotmap" | rg -q '^allocx-slotmap v'; then
    echo "wrong facade dependency boundary for SlotMap" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features slotmap --target thumbv6m-none-eabi

# The interval table must not import its development-only upstream or host allocator.
range_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-rangemap)
if printf '%s\n' "$range_tree" | rg -qv '^(allocx-(rangemap|btree|core)|serde(_core)?) v'; then
    echo "unexpected RangeMap dependency: $range_tree" >&2
    exit 1
fi
cargo check -p allocx-rangemap --no-default-features --target thumbv6m-none-eabi
cargo check -p allocx --no-default-features --features rangemap --target thumbv6m-none-eabi

# The ordered hash directory shares byte groups but does not select a
# hosted allocator or pull in the upstream benchmark reference.
indexmap_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-indexmap)
if printf '%s\n' "$indexmap_tree" | rg -qv '^(allocx-(indexmap|core|hash|simd)|serde(_core)?) v'; then
    echo "unexpected IndexMap dependency: $indexmap_tree" >&2
    exit 1
fi
no_indexmap=$(cargo tree --no-default-features -e normal --prefix none -p allocx)
with_indexmap=$(cargo tree --no-default-features --features indexmap -e normal --prefix none -p allocx)
if printf '%s\n' "$no_indexmap" | rg -q '^allocx-indexmap v' ||
    ! printf '%s\n' "$with_indexmap" | rg -q '^allocx-indexmap v'; then
    echo "wrong facade dependency boundary for IndexMap" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features indexmap --target thumbv6m-none-eabi

# The ordered forest may reuse SlotMap storage, not its hosted comparator.
forest_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-indextree)
if printf '%s\n' "$forest_tree" | rg -qv '^(allocx-(indextree|slotmap|vec|core)|serde(_core)?) v'; then
    echo "unexpected IndexTree dependency: $forest_tree" >&2
    exit 1
fi
if cargo tree --no-default-features -e normal --prefix none -p allocx | rg -q '^allocx-indextree v'; then
    echo "IndexTree must be opt-in in the facade" >&2
    exit 1
fi
forest_facade=$(cargo tree --no-default-features --features indextree -e normal --prefix none -p allocx)
if ! printf '%s\n' "$forest_facade" | rg -q '^allocx-indextree v'; then
    echo "IndexTree facade feature must enable the leaf package" >&2
    exit 1
fi
forest_features=$(cargo tree --no-default-features --features indextree -e normal,features --prefix none -i allocx)
if printf '%s\n' "$forest_features" | rg -q '^allocx feature "(slotmap|vec)"'; then
    echo "IndexTree must not enable the sibling facade features" >&2
    exit 1
fi
cargo check -p allocx-indextree --no-default-features --target thumbv6m-none-eabi
cargo check -p allocx --no-default-features --features indextree --target thumbv6m-none-eabi

# The graph's storage and scratch have portable, non-hosted production dependencies.
graph_tree=$(cargo tree --all-features --target all -e normal,build --prefix none --prune serde -p allocx-graph)
if printf '%s\n' "$graph_tree" | rg -qv '^(allocx-(graph|bitvec|slotmap|core|vec)|serde(_core)?) v'; then
    echo "unexpected Graph production dependency: $graph_tree" >&2
    exit 1
fi
no_graph=$(cargo tree --no-default-features -e normal --prefix none -p allocx)
with_graph=$(cargo tree --no-default-features --features graph -e normal --prefix none -p allocx)
if printf '%s\n' "$no_graph" | rg -q '^allocx-graph v' ||
    ! printf '%s\n' "$with_graph" | rg -q '^allocx-graph v'; then
    echo "wrong facade dependency boundary for Graph" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features graph --target thumbv6m-none-eabi

# Fixed Swiss groups are an opt-in edge, not permission to probe the CPU.
plain=$(cargo tree --no-default-features --target all -e normal,build --prefix none -p allocx-hash)
fixed=$(cargo tree --no-default-features --features simd --target all -e normal,build --prefix none -p allocx-hash)
if printf '%s\n' "$plain" | rg -q '^allocx-simd v' ||
    ! printf '%s\n' "$fixed" | rg -q '^allocx-simd v' ||
    [ "$(printf '%s\n' "$fixed" | grep -v '^allocx-simd v')" != "$plain" ]; then
    echo "unexpected change in the Hash SIMD dependency boundary" >&2
    exit 1
fi
if cargo tree --no-default-features --features simd -p allocx-hash -e normal,features | rg -q 'allocx-simd feature "runtime-dispatch"'; then
    echo "fixed groups must not enable runtime CPU probes" >&2
    exit 1
fi
cargo check -p allocx --no-default-features --features hash-simd
cargo check -p allocx-hash --target thumbv6m-none-eabi --no-default-features --features simd

hash_tree=$(cargo tree --all-features -e normal,features -p allocx-hash)
if printf '%s\n' "$hash_tree" | rg -q '(^| )(allocx-testkit|loom|std|alloc) v'; then
    echo "a forbidden dependency appeared in the allocx-hash normal dependency graph" >&2
    exit 1
fi

cargo check --manifest-path tests/core-raw-contract/Cargo.toml --no-default-features
fixture_tree=$(cargo tree --manifest-path tests/core-raw-contract/Cargo.toml -e normal)
if printf '%s\n' "$fixture_tree" | rg -q 'allocx-(raw|testkit)| (std|alloc) v'; then
    echo "the Core raw contract fixture has a forbidden normal dependency" >&2
    exit 1
fi

metadata=$(cargo metadata --no-deps --format-version 1)
printf '%s\n' "$metadata" | python3 -c 'import json, sys; packages=json.load(sys.stdin)["packages"]; testkit=next((p for p in packages if p["name"] == "allocx-testkit"), None); sys.exit(0 if testkit is not None and testkit["publish"] == [] else 1)'

printf '%s\n' "$metadata" | python3 -c '
import json
import sys

packages = json.load(sys.stdin)["packages"]
helper = next((package for package in packages if package["name"] == "allocx-bench"), None)
if helper is None or helper["publish"] != []:
    sys.exit("allocx-bench must remain unpublished")
for package in packages:
    for dependency in package["dependencies"]:
        if dependency["name"] == "allocx-bench" and dependency["kind"] != "dev":
            sys.exit("allocx-bench is not a development-only dependency of " + package["name"])
'

for feature in shared-book sharded-quota atomic-stats quota-stats-lanes; do
    cargo check -p allocx --no-default-features --features "$feature"
done
cargo check -p allocx --target thumbv6m-none-eabi --no-default-features --features quota,stats
cargo check -p allocx --target thumbv6m-none-eabi --no-default-features --features shared-book,hash
if cargo tree -p allocx --no-default-features --features composition,stats -e features,normal | rg -q 'allocx-quota feature "shared-book"'; then
    echo "legacy features selected the shared book" >&2
    exit 1
fi
if cargo tree -p allocx --no-default-features --features composition,stats -e normal | rg -q 'allocx-observe'; then
    echo "legacy features selected concurrent accounting" >&2
    exit 1
fi

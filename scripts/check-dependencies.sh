#!/bin/sh
set -eu

# The SIMD library is extractable; even optional production/build edges
# on a non-host target would break that property.
simd_tree=$(cargo tree --all-features --target all -e normal,build --prefix none -p allocx-simd)
if printf '%s\n' "$simd_tree" | rg -qv '^allocx-simd v'; then
    echo "unexpected SIMD dependency: $simd_tree" >&2
    exit 1
fi

for package in allocx-observe allocx-index allocx-core allocx-source allocx-buffer allocx-arena allocx-buddy allocx-slab allocx-classes allocx-quota allocx-lock allocx-sync allocx-tls allocx-shard allocx-route allocx-stats allocx-cache allocx-vec allocx-string allocx-deque allocx-binary-heap allocx-box allocx-btree allocx-bplus allocx-cow allocx-rc allocx-arc allocx-numa allocx; do
    normal_tree=$(cargo tree --all-features -e normal,features -p "$package")
    if printf '%s\n' "$normal_tree" | rg -q '(^| )(allocx-testkit|loom|std|alloc) v'; then
        echo "a forbidden dependency appeared in the $package normal dependency graph" >&2
        exit 1
    fi
done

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

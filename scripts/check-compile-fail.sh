#!/bin/sh
set -eu

sh scripts/check-fallible-traits.sh
sh scripts/check-domain-contract.sh

diagnostic_file=$(mktemp)
trap 'rm -f "$diagnostic_file"' EXIT

if cargo check --quiet --manifest-path tests/compile-fail/accounting/Cargo.toml 2>"$diagnostic_file"; then
    echo "accounting unexpectedly allowed unsupported capabilities" >&2
    exit 1
fi
for assertion in 'lifetime may not live long enough' 'root.lane(0)' 'cannot be shared between threads safely' 'is not satisfied'; do
    if ! rg -qF "$assertion" "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "missing accounting diagnostic: $assertion" >&2
        exit 1
    fi
done
while read -r assertion; do
    case "$assertion" in
        assert_shared::*|assert_trim::*)
            if ! rg -qF "$assertion" "$diagnostic_file"; then
                cat "$diagnostic_file" >&2
                echo "accounting unexpectedly accepted $assertion" >&2
                exit 1
            fi
            ;;
    esac
done < tests/compile-fail/accounting/src/main.rs

if cargo check --quiet --manifest-path tests/compile-fail/private-request/Cargo.toml 2>"$diagnostic_file"; then
    echo "private AllocRequest field unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q 'field `layout` of struct `AllocRequest` is private' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "private-request fixture failed for an unexpected reason" >&2
    exit 1
fi

if cargo check --quiet --manifest-path tests/compile-fail/optional-forwarding/Cargo.toml 2>"$diagnostic_file"; then
    echo "unsupported shared Trim or incomplete Quota Inspect unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q 'the trait bound `&BasicAllocator: Trim` is not satisfied' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "shared Trim fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q 'the trait `allocx_core::Inspect` is not implemented for `BasicAllocator`' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "incomplete Quota Inspect fixture failed for an unexpected reason" >&2
    exit 1
fi

if cargo check --quiet --manifest-path tests/compile-fail/unsafe-multi-backend/Cargo.toml 2>"$diagnostic_file"; then
    echo "safe construction of multi-backend allocators unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q 'call to unsafe function .*ByLayout.*::new.*is unsafe' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "ByLayout safety fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q 'call to unsafe function .*Fallback.*::new.*is unsafe' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "Fallback safety fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q 'call to unsafe function .*SizeClasses.*::try_new.*is unsafe' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "SizeClasses safety fixture failed for an unexpected reason" >&2
    exit 1
fi

arena_fixture=tests/compile-fail/arena-reset/Cargo.toml
cargo check --quiet --locked --manifest-path "$arena_fixture" --bin scratch
cargo check --quiet --locked --manifest-path "$arena_fixture" --bin scratch --features panic-api
for case in view element save-slice save-slice,panic-api expose-allocator extract replace swap reset trim; do
    # GitHub Actions forces color globally; keep captured diagnostics plain for literal checks.
    if cargo check --quiet --color never --locked --manifest-path "$arena_fixture" --bin scratch --features "$case" 2>"$diagnostic_file"; then
        echo "scratch unexpectedly accepted $case" >&2
        exit 1
    fi
    case "$case" in
        view|element) diagnostic='lifetime may not live long enough' ;;
        save-slice|save-slice,panic-api|swap) diagnostic='borrowed data escapes outside of closure' ;;
        expose-allocator) diagnostic='no method named `allocator`' ;;
        extract) diagnostic='field `owner` of struct `ScratchVec` is private' ;;
        replace) diagnostic='found mutable reference `&mut ScratchVec' ;;
        reset|trim) diagnostic='cannot borrow `arena` as mutable more than once at a time' ;;
    esac
    if ! rg -qF "$diagnostic" "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "unexpected scratch diagnostic for $case" >&2
        exit 1
    fi
done

if cargo check --quiet --manifest-path "$arena_fixture" --bin allocx-arena-reset-compile-fail 2>"$diagnostic_file"; then
    echo "arena reset while a collection borrows it unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q 'cannot borrow `arena` as mutable because it is also borrowed as immutable' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "arena-reset fixture failed for an unexpected reason" >&2
    exit 1
fi

for diagnostic in 'lifetime may not live long enough' 'try_scope(|scope| scope)' 'try_scope(|scope| Vec::<u8, _>::new_in(scope))' 'closure requires unique access'; do
    if ! rg -qF "$diagnostic" "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "arena scope did not reject: $diagnostic" >&2
        exit 1
    fi
done

if cargo check --quiet --manifest-path tests/compile-fail/fallback-auto-traits/Cargo.toml 2>"$diagnostic_file"; then
    echo "Fallback unexpectedly remained Sync despite route-local Cell diagnostics" >&2
    exit 1
fi
if ! rg -q '`Cell<FallbackStats>` cannot be shared between threads safely' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "fallback auto-trait fixture failed for an unexpected reason" >&2
    exit 1
fi

if cargo check --quiet --manifest-path tests/compile-fail/mutex-auto-traits/Cargo.toml 2>"$diagnostic_file"; then
    echo "Mutex auto-trait boundary fixture unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q '`Rc<\(\)>` cannot be sent between threads safely' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "Mutex Send boundary fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q 'Mutex<Rc<\(\)>>` to implement `Sync`' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "Mutex Sync boundary fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q '`\*mut \(\)` cannot be sent between threads safely' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "MutexGuard non-Send fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q '`Cell<\(\)>` cannot be shared between threads safely' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "MutexGuard Sync boundary fixture failed for an unexpected reason" >&2
    exit 1
fi

for tree in btree bplus; do
    if cargo check --quiet --manifest-path "tests/compile-fail/${tree}-auto-traits/Cargo.toml" 2>"$diagnostic_file"; then
        echo "$tree auto-trait bounds unexpectedly compiled" >&2
        exit 1
    fi
    if ! rg -q '`Rc<\(\)>` cannot be sent between threads safely' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Send boundary fixture failed for an unexpected reason" >&2
        exit 1
    fi
    if ! rg -q '`Cell<\(\)>` cannot be shared between threads safely' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Sync boundary fixture failed for an unexpected reason" >&2
        exit 1
    fi

    # Every rejected bound must fail independently, not just one Rc or Cell example.
    while read -r assertion; do
        case "$assertion" in
            assert_send::*|assert_sync::*)
                if ! rg -qF "$assertion" "$diagnostic_file"; then
                    cat "$diagnostic_file" >&2
                    echo "$tree unexpectedly accepted $assertion" >&2
                    exit 1
                fi
                ;;
        esac
    done < "tests/compile-fail/${tree}-auto-traits/src/main.rs"

    if cargo check --quiet --manifest-path "tests/compile-fail/${tree}-panic-api-disabled/Cargo.toml" 2>"$diagnostic_file"; then
        echo "$tree panic APIs unexpectedly compiled without the panic-api feature" >&2
        exit 1
    fi
    if ! rg -q 'no method named `insert` found for struct' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree panic-api fixture failed for an unexpected reason" >&2
        exit 1
    fi
    if ! rg -q 'no method named `or_insert` found' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Entry::or_insert unexpectedly compiled without panic-api" >&2
        exit 1
    fi
    if ! rg -q 'no method named `or_insert_with` found' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Entry::or_insert_with unexpectedly compiled without panic-api" >&2
        exit 1
    fi
    if ! rg -q 'no method named `or_default` found' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Entry::or_default unexpectedly compiled without panic-api" >&2
        exit 1
    fi
    if ! rg -q 'cannot index into a value of type' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Index unexpectedly compiled without panic-api" >&2
        exit 1
    fi
    for method in append split_off; do
        count=$(rg -c -F "no method named \`$method\` found" "$diagnostic_file" || true)
        if [ "$count" != 2 ]; then
            cat "$diagnostic_file" >&2
            echo "$tree Map/Set::$method must both require panic-api" >&2
            exit 1
        fi
    done
    if ! rg -q 'no method named `extend` found' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree Extend unexpectedly compiled without panic-api" >&2
        exit 1
    fi
    if ! rg -q 'FromIterator<.*>.*is not implemented for' "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "$tree FromIterator unexpectedly compiled without panic-api" >&2
        exit 1
    fi
done

if cargo check --quiet -p allocx-sync --target thumbv6m-none-eabi --no-default-features --features parking-mutex 2>"$diagnostic_file"; then
    echo "unsupported parking-mutex target unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q 'allocx-sync parking-mutex is unsupported on this target' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "parking-mutex target gate failed for an unexpected reason" >&2
    exit 1
fi

if cargo check --quiet -p allocx-cache --target thumbv6m-none-eabi --no-default-features --features thread-local 2>"$diagnostic_file"; then
    echo "unsupported thread-local cache target unexpectedly compiled" >&2
    exit 1
fi
if ! rg -q 'allocx-cache thread-local is unsupported on this target' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "thread-local cache target gate failed for an unexpected reason" >&2
    exit 1
fi

if cargo check --quiet --manifest-path tests/compile-fail/facade-default/Cargo.toml 2>"$diagnostic_file"; then
    echo "the default facade unexpectedly exposed optional components" >&2
    exit 1
fi
if ! rg -q 'no `raw` in the root|no `vec` in the root' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "facade-default fixture failed for an unexpected reason" >&2
    exit 1
fi
if ! rg -q 'no `shard` in the root' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "sharding unexpectedly appeared in the default facade" >&2
    exit 1
fi
if ! rg -q 'no `composition` in the root' "$diagnostic_file"; then
    cat "$diagnostic_file" >&2
    echo "composition unexpectedly appeared in the default facade" >&2
    exit 1
fi

if cargo check --quiet --locked --manifest-path tests/compile-fail/hash-contract/Cargo.toml 2>"$diagnostic_file"; then
    echo "hash contracts unexpectedly compiled" >&2
    exit 1
fi
for marker in 'lifetime may not live long enough' 'no method named `insert`'; do
    if ! rg -qF "$marker" "$diagnostic_file"; then
        cat "$diagnostic_file" >&2
        echo "missing hash contract failure: $marker" >&2
        exit 1
    fi
done
while read -r assertion; do
    case "$assertion" in
        assert_*::*)
            if ! rg -qF "$assertion" "$diagnostic_file"; then
                cat "$diagnostic_file" >&2
                echo "hash unexpectedly accepted $assertion" >&2
                exit 1
            fi
            ;;
    esac
done < tests/compile-fail/hash-contract/src/main.rs

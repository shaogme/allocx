#!/bin/sh
set -eu

manifest=tests/compile-fail/domain-contract/Cargo.toml
diagnostics=$(mktemp)
trap 'rm -f "$diagnostics"' EXIT

# Ensure all positive controls build, then isolate each attempted capability.
cargo check --quiet --locked --manifest-path "$manifest"
while read -r feature reason; do
    if cargo check --quiet --locked --manifest-path "$manifest" --features "$feature" 2>"$diagnostics"; then
        echo "unexpectedly accepted domain fixture: $feature" >&2
        exit 1
    fi
    if ! rg -qF "$reason" "$diagnostics"; then
        cat "$diagnostics" >&2
        echo "domain fixture $feature failed for the wrong reason; expected $reason" >&2
        exit 1
    fi
done <<'CASES'
lifo Mutex<Leaf>: Allocate
fifo FairMutex<Leaf>: Allocate
lifo-release needs_release::<Mutex<Leaf>>
fifo-release needs_release::<FairMutex<Leaf>>
alias no method named `lock`
fair-alias no method named `try_lock`
inner-lock field `lock` of struct `AllocMutex` is private
alias-lock Mutex<Leaf>: Allocate
forged-handle field `root` of struct `DomainRef` is private
forged-proof of struct `SameDomain` are private
proof-argument this method takes 1 argument but 2 arguments were supplied
erase Release: DomainMember
wrapper : DomainMember
local cannot be shared between threads safely
anchor needs_release::<Domain<Leaf>>
same-list cannot borrow `dst` as mutable more than once
iterator cannot borrow `src` as mutable
sealed domain::Sealed
access module `domain` is private
move cannot move out of `root`
escape cannot return value referencing temporary value
scope lifetime may not live long enough
reset cannot borrow `*arena` as mutable
trim needs_trim::<DomainRef
stamp domain::Access
CASES

#!/bin/sh
# Inspect isolated VM's normal features per target, without installing target std or a linker.
set -eu

check() {
    target=$1
    expected=$2
    graph=$(cargo tree --locked -e normal,features --prefix none -p allocx-vm --target "$target")
    actual=$(printf '%s\n' "$graph" | sed -n 's/^allocx-sys feature "\(.*\)"$/\1/p' | sort -u | paste -sd , -)
    if [ "$actual" != "$expected" ]; then
        printf 'unexpected VM sys features on %s: expected [%s], got [%s]\n' "$target" "$expected" "$actual" >&2
        exit 1
    fi
    if [ -z "$expected" ] && printf '%s\n' "$graph" | grep -q '^allocx-sys v'; then
        echo "unexpected sys dependency on $target" >&2
        exit 1
    fi
    printf '%s: sys features [%s]\n' "$target" "$actual"
}

for target in x86_64-unknown-linux-gnu x86_64-unknown-linux-musl aarch64-unknown-linux-gnu aarch64-unknown-linux-musl; do
    check "$target" numa,vm
done
for target in aarch64-linux-android x86_64-linux-android x86_64-pc-windows-msvc x86_64-pc-windows-gnu; do
    check "$target" vm
done
for target in \
    x86_64-unknown-linux-none x86_64-unknown-linux-gnux32 \
    aarch64-unknown-linux-gnu_ilp32 aarch64_be-unknown-linux-musl \
    aarch64-unknown-linux-ohos x86_64-unikraft-linux-musl \
    x86_64-uwp-windows-msvc x86_64-pc-windows-gnullvm \
    i686-unknown-linux-gnu thumbv6m-none-eabi; do
    check "$target" ""
done

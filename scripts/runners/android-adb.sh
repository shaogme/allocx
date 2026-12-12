#!/bin/sh
set -eu

binary=$1
shift
name=$(basename "$binary")
remote="/data/local/tmp/allocx-$name-$$"
trap 'adb shell rm -f "$remote" >/dev/null 2>&1 || true' EXIT
adb push "$binary" "$remote" >/dev/null
adb shell chmod 700 "$remote"
adb shell "$remote" "$@"

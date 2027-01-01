#!/bin/sh
set -eu
exec python3 -B "$(dirname "$0")/android_host.py" run "$@"

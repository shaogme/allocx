#!/bin/sh
set -eu

: "${ALLOCX_MINGW_LINKER:?enter the Nix development shell before linking Windows GNU targets}"
: "${ALLOCX_MINGW_PTHREADS_LIB:?enter the Nix development shell before linking Windows GNU targets}"
exec "$ALLOCX_MINGW_LINKER" -L "$ALLOCX_MINGW_PTHREADS_LIB" "$@" -lsynchronization

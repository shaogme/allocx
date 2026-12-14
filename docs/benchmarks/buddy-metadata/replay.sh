#!/bin/sh
# Linux x86-64, stable Rust 1.100.1, cc, Python 3 + NumPy, util-linux taskset.
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=${1:?usage: sh replay.sh EMPTY-OUTPUT-DIRECTORY [CPU]}
cpu=${2:-8}
python3 "$here/prepare.py" "$out"
cd "$out"
export CARGO_TARGET_DIR="$PWD/target" OPENBLAS_NUM_THREADS=1
cargo build --release --offline
bench="$CARGO_TARGET_DIR/release/buddy-matrix"
taskset -c "$cpu" "$bench" stack 1 > stack.csv
taskset -c "$cpu" "$bench" tiny 48 > tiny.csv
taskset -c "$cpu" "$bench" extra 48 > extra.csv
taskset -c "$cpu" "$bench" gates 160 a0-tuned,a3-in > gates.csv
taskset -c "$cpu" "$bench" all 48 > matrix.csv
# A second complete matrix, not a selective rerun of disputed metrics.
taskset -c "$cpu" "$bench" all 160 > matrix-160.csv
cargo build --release --features diagnostics --offline
taskset -c "$cpu" "$bench" all 1 a3-in,a3-borrow,a3-pool,a3-sys,a4-16,a4-32 > diagnostics.csv
python3 "$here/analyze.py" gates.csv matrix.csv matrix-160.csv tiny.csv extra.csv

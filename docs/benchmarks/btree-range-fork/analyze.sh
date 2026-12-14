#!/usr/bin/env bash
# Offline, from the repository root. Does not compile or benchmark.
set -euo pipefail
d=$(realpath "${1:?scratch directory with raw/ and *.cost}")
doc=docs/benchmarks/btree-range-fork
python3 -B "$doc/structure.py" "$d" > "$d/structure.csv"
python3 -B "$doc/study.py" "$d" --read > "$d/study.csv"
python3 -B "$doc/replace.py" "$d" --read > "$d/replacement.csv"
python3 -B "$doc/score.py" "$d" lookup:F1 lookup:F2 scaled:F1 scaled:F2 \
  probe:E1 probe:F1 probe:F2 probe:confirm collections:F1 collections:F2 \
  guard:F1 guard:F2 single:F1 single:F2 paired:F1 > "$d/evidence.csv"
python3 - "$d/evidence.csv" <<'PY'
from collections import Counter, defaultdict
from csv import DictReader
import sys

groups = defaultdict(Counter)
with open(sys.argv[1]) as f:
    for r in DictReader(f):
        counts = groups[r['suite'], r['variant']]
        counts[r['verdict']] += 1
        counts['too-wide'] += max(float(r['da']), float(r['dq'])) > 0.15
        if r['verdict'] == 'loss':
            print('STOP:', r['suite'], r['variant'], r['n'], r['case'])
        if r['suite'] == 'paired':
            print('final:', r['n'], r['case'], r['decision'],
                  'faster', r['faster'], 'a', r['a'], 'q', r['q'],
                  'noise', r['da'], r['dq'])
for sample, counts in groups.items():
    print(*sample, dict(counts))
PY

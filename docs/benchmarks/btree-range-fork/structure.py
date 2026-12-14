"""Verify actual cursor writes and movement counters before summarising them."""
import csv
from collections import defaultdict
from pathlib import Path
from statistics import median
import sys

from run import SEEDS

d = Path(sys.argv[1])
out = csv.writer(sys.stdout, lineterminator='\n')
out.writerow('n variant history category case d count lo_or_cmp hi_or_path frames_or_payload_copy_B children_or_allocations items_or_internal_deletes separators_or_internal_updates splits borrows merges root_emptied'.split())
totals = defaultdict(list)
edits = defaultdict(list)
for n in [32768,33911]:
    for seed in SEEDS:
        archive = {}
        for v in ['A', 'F1', 'F2', 'E1']:
            with (d/f'{v}-{n}-{seed}.cost').open() as f:
                archive[v] = list(csv.reader(f))
        assert archive['A'] == archive['E1']
        for rows in zip(*(archive[v] for v in ['A','F1','F2']), strict=True):
            base, trimmed, bounded = rows
            if base[0] != 'range':
                assert base == trimmed == bounded
                if base[0] == 'edit':
                    edits[n,base[1],base[2]].append(list(map(int,base[3:])))
                continue
            assert base[:7] == trimmed[:7] and base[:6] == bounded[:6]
            assert base[9:] == trimmed[9:] == bounded[9:]
            assert trimmed[7:] == bounded[7:]
            depth,count=map(int,base[3:5])
            assert int(base[7]) == int(base[8]) == 8*count
            assert int(trimmed[7]) == (8-2*depth)*count
            assert int(trimmed[8]) == (8-depth)*count
            for v,row in zip(['A','F1','F2'],rows):
                totals[n,v,row[1],row[2],depth].append(list(map(int,row[4:])))
for (n,v,h,k,depth), values in sorted(totals.items()):
    out.writerow([n,v,h,'range',k,depth,*map(sum, zip(*values)),'','','',''])
for (n,h,k),values in sorted(edits.items()):
    out.writerow([n,'all',h,'edit',k,'',*map(median,zip(*values))])

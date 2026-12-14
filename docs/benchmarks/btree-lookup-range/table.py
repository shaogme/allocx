#!/usr/bin/env python3
"""Pack every retained pair (ns / batch) into a reviewable per-case table."""
import csv
import sys
from collections import defaultdict
from pathlib import Path
from statistics import median


def pairs(path):
    by_name = defaultdict(list)
    with (path / 'pairs.csv').open() as stream:
        for row in csv.DictReader(stream):
            data = by_name[row['name']]
            if int(row['round']) != 1 + len(data):
                raise ValueError(f'unordered rows in {path}')
            data.append([float(row[k]) for k in
                         ('base', 'candidate', 'std_in_base', 'std_in_candidate')])
    return by_name


def compact(path, writer):
    for suite, old, new in [
            ('collections', 'collections-AA', 'collections-AB'),
            ('probe', 'probe-AA', 'probe-AB'),
            ('32768', 'AA-32768', 'B-32768'),
            ('33911', 'AA-33911', 'B-33911')]:
        noise = pairs(path / old)
        data = pairs(path / new)
        with (path / new / 'summary.csv').open() as stream:
            for row in csv.DictReader(stream):
                key = row['name']
                aa, ab = noise.pop(key), data.pop(key)
                if len(aa) != 6 or len(ab) != 6:
                    raise ValueError(f'missing rows for {key}')
                writer.writerow([suite, key, row['screen'], row['ratio'], row['AB'], row['BA'],
                                 row['faster'], round(float(row['band']), 5),
                                 round(median(a / s for a, _, s, _ in ab), 5),
                                 round(median(b / s for _, b, _, s in ab), 5),
                                 *(value for pair in aa + ab for value in pair[:2]),
                                 *(value for pair in ab for value in pair[2:])])
        if noise or data:
            raise ValueError(f'incomplete summary for {suite}')


if __name__ == '__main__':
    csv_out = csv.writer(sys.stdout, lineterminator='\n')
    csv_out.writerow(['suite', 'name', 'screen', 'B/A', 'AB', 'BA', 'faster', 'band', 'A/std', 'B/std',
                      *(f'{phase}{i + 1}_{side}' for phase in ('AA', 'AB', 'reference')
                        for i in range(6) for side in ('left', 'right'))])
    compact(Path(sys.argv[1]), csv_out)

#!/usr/bin/env python3
"""Collect or re-read the two uninstrumented, pre-existing small matrices."""
import argparse
import csv
from collections import defaultdict
from pathlib import Path
import subprocess

from screen import SEEDS, report, write_pairs


def read(path, seed, cpu, count):
    profiles, meta, result = [], {}, {}
    with path.open() as stream:
        for row in csv.reader(stream):
            if row[0] == 'meta':
                meta[row[1]] = row[2]
            elif row[0] == 'profile':
                profiles.append(row)
            elif row[0] == 'summary':
                fields = dict(v.split('=', 1) for v in row[2:])
                values = (float(fields['allocx_median_ns']), float(fields['std_median_ns']))
                if (row[1] in result or min(values) <= 0 or fields['samples'] != '10'
                        or fields['status'] != 'not-applicable'):
                    raise ValueError(f'bad summary: {path} {row}')
                result[row[1]] = values
    disabled = (meta.get('benchmark_diagnostics') == 'disabled' if count == 139 else
                meta.get('diagnostics') == 'false' and meta.get('probe_items') == '32768')
    if (int(meta['seed'], 0) != seed or meta['affinity'] != str(cpu)
            or not disabled or meta['gate'] != 'not-applicable'
            or meta['requested_working_set'] != 'small' or len(result) != count):
        raise ValueError(f'unexpected configuration: {path}')
    return profiles, result


def collect(args, suite, count, phase):
    records = defaultdict(list)
    flags = ['--suites', 'btree', '--part', 'all'] if suite == 'collections' else []
    for i in range(6):
        seed = SEEDS[i % 3]
        pair = {}
        for label in ('BA' if i % 2 else 'AB'):
            path = args.raw / f'{suite}-{phase}-{i}-{label}.csv'
            if args.binaries:
                binary = args.binaries / f'{"A" if phase == "AA" else label}.{suite}'
                with path.open('x') as out:
                    subprocess.run(['taskset', '-c', str(args.cpu), binary.resolve(), *flags,
                                    '--working-set', 'small', '--items', '32768',
                                    '--samples', '10', '--seed', hex(seed),
                                    '--llc-bytes', '33554432'], check=True, stdout=out)
            pair[label] = read(path, seed, args.cpu, count)
        (pa, a), (pb, b) = pair['A'], pair['B']
        if pa != pb or a.keys() != b.keys():
            raise ValueError(f'unpaired keys or allocator profile: {suite} {phase} {i}')
        for k in a:
            records[k].append((a[k][0], b[k][0], a[k][1], b[k][1]))
    return records


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('raw', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--binaries', type=Path, help='A.collections, B.collections, A.probe, B.probe')
    parser.add_argument('--cpu', type=int, required=True)
    parser.add_argument('--suite', choices=('collections', 'probe'))
    config = parser.parse_args()
    if config.binaries:
        config.raw.mkdir(parents=True, exist_ok=True)
    out = config.output
    for suite, count in [('collections', 139), ('probe', 81)]:
        if config.suite and config.suite != suite:
            continue
        for phase in ['AA', 'AB']:
            data = collect(config, suite, count, phase)
            config.output = out / f'{suite}-{phase}'
            config.output.mkdir(parents=True, exist_ok=False)
            config.noise = None if phase == 'AA' else out / f'{suite}-AA/summary.csv'
            write_pairs(config.output, data)
            report(config, data)

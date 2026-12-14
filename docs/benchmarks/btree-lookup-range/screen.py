#!/usr/bin/env python3
"""Local screening only: preserve each pair, including reference timings."""
import argparse
import csv
import math
import subprocess
from pathlib import Path
from collections import defaultdict
from statistics import median

SEEDS = (0x4A6F792120261209, 0x243F6A8885A308D3, 0x9E3779B97F4A7C15)
TARGETS = {'stratified', 'shuffled', 'miss', 'random', 'outside/consume', 'equal/consume'}
GUARDS = {'contains', 'get', 'get-mut', 'one/consume', 'eight/consume', 'gap/consume',
          'separator/consume', 'left/consume'}


def sample(path, binary, cpu, n, seed, classes):
    with path.open('x') as out:
        subprocess.run(['taskset', '-c', str(cpu), binary, str(n), str(seed), classes],
                       check=True, stdout=out)


def read(path, n, seed):
    times, refs = defaultdict(list), defaultdict(list)
    sizes, meta = {}, []
    with path.open() as stream:
        for row in csv.reader(stream):
            if row[0] == 'meta':
                meta = row[1:]
            elif row[0] == 'profile':
                sizes[row[1]] = int(row[2])
            elif row[0] == 'sample':
                _, key, i, s, a = row
                if int(i) != len(times[key]) or min(int(a), int(s)) <= 0:
                    raise ValueError(f'bad sample: {path} {row}')
                times[key].append(int(a))
                refs[key].append(int(s))
    if (meta != ['items', str(n), 'seed', str(seed), 'diagnostics', 'false']
            or sizes.keys() != {'ascending', 'random'}
            or any(len(v) != 10 for v in times.values())
            or any(f'{h}/{k}' not in times for h in sizes for k in TARGETS | GUARDS)):
        raise ValueError(f'incomplete or instrumented run: {path}')
    return sizes, {k: (median(v), median(refs[k])) for k, v in times.items()}


def run(args):
    args.output.mkdir(parents=True, exist_ok=False)
    records = defaultdict(list)
    for i in range(6):
        seed = SEEDS[i % 3]
        pair = {}
        classes = args.classes / f'{args.items}-{seed}.keys'
        for label in ('BA' if i % 2 else 'AB'):
            path = args.output / f'{label}-{i}.csv'
            binary = args.base if label == 'A' else args.candidate
            sample(path, binary.resolve(), args.cpu, args.items, seed, classes)
            pair[label] = read(path, args.items, seed)
        (size_a, a), (size_b, b) = pair['A'], pair['B']
        if size_a != size_b or a.keys() != b.keys():
            raise ValueError(f'unpaired inputs for pair {i}')
        for k in a:
            records[k].append((a[k][0], b[k][0], a[k][1], b[k][1]))
    write_pairs(args.output, records)
    return records


def write_pairs(output, records):
    with (output / 'pairs.csv').open('x') as out:
        writer = csv.writer(out, lineterminator='\n')
        writer.writerow(('name', 'round', 'order', 'seed', 'base', 'candidate',
                         'std_in_base', 'std_in_candidate'))
        for k, pairs in records.items():
            for i, pair in enumerate(pairs):
                writer.writerow((k, i+1, 'BA' if i % 2 else 'AB', hex(SEEDS[i % 3]), *pair))


def report(args, records):
    noise = {}
    if args.noise:
        with args.noise.open() as src:
            for r in csv.DictReader(src):
                noise[r['name']] = float(r['deviation'])
    with (args.output / 'summary.csv').open('x') as out:
        writer = csv.writer(out, lineterminator='\n')
        writer.writerow(('name', 'base', 'candidate', 'ratio', 'AB', 'BA', 'faster',
                         'deviation', 'band', 'screen'))
        for name, pairs in sorted(records.items()):
            a, b = zip(*((x[0], x[1]) for x in pairs))
            ratios = [y/x for x, y in zip(a, b)]
            ratio = median(ratios)
            dev = median(abs(q-1) for q in ratios)
            band = max(0.08, 2 * noise.get(name, dev))
            fast = sum(q < 1 for q in ratios)
            slow = sum(q > 1 for q in ratios)
            order = [median(ratios[i::2]) for i in (0, 1)]
            if not args.noise:
                status = 'noise'
            elif name not in noise or not math.isfinite(ratio):
                raise ValueError(f'missing A/A or invalid data: {name}')
            elif fast >= 5 and ratio < 1-band and max(order) < 1:
                status = 'gain'
            elif slow >= 5 and ratio > 1+band and min(order) > 1:
                status = 'loss'
            else:
                status = 'inconclusive'
            writer.writerow((name, median(a), median(b), round(ratio, 5),
                             *(round(q, 5) for q in order), fast, dev, band, status))
            if name.split('/', 1)[1] in TARGETS | GUARDS or status == 'loss':
                print(f'{name:32} {ratio:.3f} {fast}/6 ±{band:.3f} {status}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('base', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('classes', type=Path)
    parser.add_argument('--items', type=int, default=32768)
    parser.add_argument('--cpu', type=int, required=True)
    parser.add_argument('--noise', type=Path, help='paired A/A summary.csv')
    config = parser.parse_args()
    report(config, run(config))

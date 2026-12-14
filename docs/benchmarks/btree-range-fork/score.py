"""One paired observation per workload and process. Never pool timing loops."""
import argparse
import csv
from collections import defaultdict
from math import exp, log
from statistics import median
from pathlib import Path

from run import SEEDS


def observations(path, count):
    times = defaultdict(list)
    profiles = []
    with path.open() as f:
        for row in csv.reader(f):
            if row[0] == 'profile':
                profiles.append(row)
            if row[0] == 'sample':
                offset = 4 if row[3] in ('std-first', 'allocx-first') else 3
                assert int(row[2]) == len(times[row[1]])
                std, alloc = map(float, row[offset:offset+2])
                assert min(alloc, std) > 0
                times[row[1]].append((alloc, std))
    assert count is None or len(times) == count, (path, len(times))
    assert all(len(ts) == 10 for ts in times.values()), path
    return profiles, {k: tuple(map(median, zip(*v))) for k, v in times.items()}


def read(folder, n, count):
    pairs = defaultdict(list)
    for i in range(12):
        left, right = (observations(folder / f'{n}-{i}-{s}.csv', count) for s in 'ab')
        assert left[0] == right[0] and left[1].keys() == right[1].keys()
        for key, (al, sl) in left[1].items():
            ar, sr = right[1][key]
            a, s = ar / al, sr / sl
            pairs[key].append((a, s, a / s, al, ar, sl, sr))
    return pairs


def delta(xs):
    # Nearest rank P90 for 12 observations: 11th in ascending order.
    return max(.05, exp(sorted(abs(log(x)) for x in xs)[10]) - 1)


def score(aa, trial):
    da, dq = (delta([row[j] for row in aa]) for j in (0, 2))
    a, s, q, *values = zip(*trial)
    win, loss = sum(x < 1 for x in a), sum(x > 1 for x in a)
    order = [median(v[i::2]) for v in (a, q) for i in range(2)]
    if win >= 9 and median(a) < 1/(1+da) and median(q) < 1/(1+dq) and max(order) < 1:
        verdict = 'gain'
    elif loss >= 9 and median(a) > 1+da and median(q) > 1+dq and min(order) > 1:
        verdict = 'loss'
    else:
        verdict = 'open'
    return [verdict, win, *map(median, (a,s,q)), da, dq, *order,
            *(median(v[i::3]) for v in (a,s,q) for i in range(3)), *map(median, values)]


def emit(root, suite, variant, out):
    count = {'lookup': 78, 'probe': 81, 'collections': 139, 'scaled': 6,
             'paired': 6, 'guard': 20, 'single': 20}[suite]
    folder = root / 'raw' / suite
    for n in ([32768] if suite in ('probe', 'collections') else [32768, 33911]):
        aa = read(folder / 'AA', n, count)
        ab = read(folder / variant, n, count)
        assert aa.keys() == ab.keys()
        for key in sorted(aa):
            stats = score(aa[key], ab[key])
            # Keep the directional label even for noisy screens, but never
            # credit a gain if either A/A band exceeds the stopping threshold.
            decision = 'open' if max(stats[5:7]) > 0.15 else stats[0]
            out.writerow([suite, variant, n, key] + [
                round(x, 5) if isinstance(x, float) else x for x in stats] + [decision])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('dir', type=Path)
    parser.add_argument('runs', nargs='+', help='suite:candidate')
    args = parser.parse_args()
    import sys
    writer = csv.writer(sys.stdout, lineterminator='\n')
    writer.writerow('suite variant n case verdict faster a s q da dq aAB aBA qAB qBA a1 a2 a3 s1 s2 s3 q1 q2 q3 A_ns B_ns stdA_ns stdB_ns decision'.split())
    for run in args.runs:
        emit(args.dir, *run.split(':'), writer)

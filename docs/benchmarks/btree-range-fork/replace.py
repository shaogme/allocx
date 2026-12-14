"""Secondary attribution control, not another round of the promotion gate."""
from concurrent.futures import ThreadPoolExecutor
import csv
from pathlib import Path
from statistics import median
import subprocess
import sys

from run import SEEDS
from score import read

d = Path(sys.argv[1])


def worker(index, cpu):
    seed = SEEDS[index]
    for i in range(index, 12, 3):
        for variant in (['F1', 'F2'] if i % 2 else ['F2', 'F1']):
            base = d/'raw/replace'/variant
            base.mkdir(parents=True, exist_ok=True)
            for x in ('ba' if i % 2 else 'ab'):
                for name, exe in [(f'std-{i}-{x}.log', 'reference'),
                                  (f'32768-{i}-{x}.csv', 'A.replace' if x == 'a' else f'{variant}.replace')]:
                    with (base/name).open('x') as f:
                        subprocess.run(['taskset', '-c', str(cpu), d/exe, str(seed)],
                                       check=True, stdout=f)


def ref(base, i, x, key):
    with (base/f'std-{i}-{x}.log').open() as f:
        return median(int(r[4]) for r in csv.reader(f) if r[1] == key and int(r[2]) > 0)


if '--read' not in sys.argv:
    with ThreadPoolExecutor(max_workers=3) as pool:
        jobs = [pool.submit(worker, i, cpu) for i, cpu in enumerate([0, 1, 3])]
        for job in jobs:
            job.result()

out = csv.writer(sys.stdout, lineterminator='\n')
out.writerow('variant case faster a s q standalone_std'.split())
for variant in ['F1', 'F2']:
    base = d/'raw/replace'/variant
    for name, values in read(base, 32768, 3).items():
        a, s, q, *_ = zip(*values)
        ratio = [ref(base, i, 'b', name)/ref(base, i, 'a', name) for i in range(12)]
        out.writerow([variant, name, sum(v < 1 for v in a),
                      *(round(median(v), 5) for v in (a, s, q, ratio))])

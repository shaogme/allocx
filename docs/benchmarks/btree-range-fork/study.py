"""Three fixed seeds on a fixed tree size for the independent study (not a gate)."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import csv
import subprocess
import sys
from statistics import median

from run import SEEDS
from score import observations

d=Path(sys.argv[1])
base=d/'raw/study'
base.mkdir(parents=True,exist_ok=True)


def worker(i,cpu):
    seed=SEEDS[i]
    for side in (['A','E1'] if i%2==0 else ['E1','A']):
        with (base/f'{i}-{side}.csv').open('x') as f:
            subprocess.run(['taskset','-c',str(cpu),d/f'{side}.study','32768',str(seed)],check=True,stdout=f)


if '--read' not in sys.argv:
    with ThreadPoolExecutor(max_workers=3) as pool:
        jobs=[pool.submit(worker,i,cpu) for i,cpu in enumerate([0,1,3])]
        for job in jobs:
            job.result()
out=csv.writer(sys.stdout,lineterminator='\n')
out.writerow('variant case allocx_ns std_ns allocx_over_std seed1 seed2 seed3'.split())
for side in ['A','E1']:
    tables=[observations(base/f'{i}-{side}.csv',244)[1] for i in range(3)]
    for name in sorted(tables[0]):
        a,s=zip(*(t[name] for t in tables))
        ratios=[x/y for x,y in zip(a,s)]
        out.writerow([side,name,median(a),median(s),round(median(ratios),4),*(round(x,4) for x in ratios)])

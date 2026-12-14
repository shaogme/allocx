"""Fixed reverse order rerun, bracketed by a separately linked std reference."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import sys

from run import SEEDS

d=Path(sys.argv[1])


def worker(seed_index, cpu):
    seed=SEEDS[seed_index]
    base=d/'raw/probe/confirm'
    base.mkdir(parents=True, exist_ok=True)
    for i in [seed_index+9,seed_index+6,seed_index+3,seed_index]:
        print('probe/confirm',i,cpu,flush=True)
        for x in ('ba' if i%2 else 'ab'):
            with (base/f'std-{i}-{x}.log').open('x') as f:
                subprocess.run(['taskset','-c',str(cpu),d/'reference',str(seed)],check=True,stdout=f)
            with (base/f'32768-{i}-{x}.csv').open('x') as f:
                subprocess.run(['taskset','-c',str(cpu),d/('A.probe' if x=='a' else 'F2.probe'),
                                '--working-set','small','--items','32768','--samples','10',
                                '--seed',hex(seed),'--llc-bytes','33554432'],check=True,stdout=f)


with ThreadPoolExecutor(max_workers=3) as pool:
    jobs=[pool.submit(worker,i,cpu) for i,cpu in enumerate([0,1,3])]
    for job in jobs:
        job.result()

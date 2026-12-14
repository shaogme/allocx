"""Collect A/A and A/candidate process pairs. No outlier trimming."""
import argparse
import csv
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess

SEEDS = (5363638864401797641, 2611923443488327891, 11400714819323198485)


def binary(variant, index, side):
    if side == 'a':
        return 'A'
    if variant == 'AA':
        return 'A' if index < 6 else 'A2'
    return variant


def run_pair(args, suite, variant, i, n):
    seed = SEEDS[i % 3]
    cpu = args.cpu[i % len(args.cpu)]
    target = args.dir / 'raw' / suite / variant
    target.mkdir(exist_ok=True, parents=True)
    params = [str(n), str(seed), str(args.dir / f'{n}-{seed}.keys')]
    if suite in ('probe', 'collections'):
        params = ['--working-set', 'small', '--items', str(n), '--samples', '10',
                  '--seed', hex(seed), '--llc-bytes', '33554432']
        if suite == 'collections':
            params += ['--suites', 'btree', '--part', 'all']
    print(f'{suite} {n} {variant} pair {i} CPU {cpu}', flush=True)
    for side in 'ba' if i % 2 else 'ab':
        exe = args.dir / f'{binary(variant, i, side)}.{suite}'
        path = target / f'{n}-{i}-{side}.csv'
        with path.open('x') as f:
            subprocess.run(['taskset', '-c', str(cpu), exe, *params], check=True, stdout=f)
        if suite in ('probe', 'collections'):
            with path.open() as f:
                meta = {r[1]: r[2] for r in csv.reader(f) if r[0] == 'meta'}
            assert meta['affinity'] == str(cpu) and int(meta['seed'], 0) == seed
            assert meta['last_level_cache_bytes'] == '33554432;source=--llc-bytes'
            assert meta['gate'] == 'not-applicable' and meta['requested_working_set'] == 'small'
            assert meta.get('diagnostics', meta.get('benchmark_diagnostics')) in ('false', 'disabled')


def collect(args, suite, variant, slot):
    for i in range(slot, 12, len(args.cpu)):
        for n in ([32768] if suite in ('probe', 'collections') else [32768, 33911]):
            run_pair(args, suite, variant, i, n)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('dir', type=Path)
    parser.add_argument('variants', nargs='+')
    parser.add_argument('--cpu', type=int, nargs='+', required=True)
    parser.add_argument('--suites', nargs='+', required=True)
    config = parser.parse_args()
    assert len(config.cpu) in (1, 3) and len(set(config.cpu)) == len(config.cpu)
    for name in config.suites:
        for version in config.variants:
            with ThreadPoolExecutor(max_workers=len(config.cpu)) as pool:
                tasks = [pool.submit(collect, config, name, version, j)
                         for j in range(len(config.cpu))]
                for task in tasks:
                    task.result()

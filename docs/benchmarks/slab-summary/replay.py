"""Build and measure both public APIs without changing either worktree."""
import argparse
import csv
import io
import os
import shutil
import statistics
import subprocess
from collections import defaultdict
from pathlib import Path

from verify import verify

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
OLD = '2872830154a419892ac7f7f5ffbe9e11210807dd'


def prepare(out):
    archive = out / 'baseline'
    archive.mkdir()
    tar = subprocess.check_output(['git', '-C', ROOT, 'archive', OLD])
    subprocess.run(['tar', '-xf', '-', '-C', archive], input=tar, check=True)
    for name, src in [('old', archive), ('new', ROOT)]:
        app = out / name
        (app / 'src').mkdir(parents=True)
        shutil.copyfile(HERE / 'probe.rs', app / 'src/main.rs')
        for dep in ['build.rs', 'stack.c']:
            shutil.copyfile(HERE.parent / 'buddy-metadata' / dep, app / dep)
        (app / 'Cargo.toml').write_text(f"""
[workspace]
[package]
name = 'slab-probe-{name}'
version = '0.0.0'
edition = '2024'
[features]
old = []
diagnostics = ['allocx-slab/diagnostics']
[dependencies]
allocx-slab = {{ path = '{src}/crates/allocx-slab', features = ['window'] }}
allocx-core = {{ path = '{src}/crates/allocx-core' }}
allocx-buffer = {{ path = '{src}/crates/allocx-buffer' }}
""")
        target = app / 'target'
        for diag in [True, False]:
            features = (['old'] if name == 'old' else []) + (['diagnostics'] if diag else [])
            build = ['cargo', 'build', '--offline', '--release', '--target-dir', target]
            if features:
                build += ['--features', ','.join(features)]
            subprocess.run(build, cwd=app, check=True)
            dst = out / (name + ('-work' if diag else '-time'))
            shutil.copyfile(target / f'release/slab-probe-{name}', dst)
            dst.chmod(0o755)


def measure(out, rounds):
    names = ('old', 'new')
    with (out / 'work.csv').open('wb') as work, (out / 'stack.csv').open('wb') as stack:
        for name in names:
            subprocess.run([out / (name + '-work'), '0'], stdout=work, check=True)
            subprocess.run([out / (name + '-time'), 'stack'], stdout=stack, check=True)
    with (out / 'raw.csv').open('wb') as raw:
        for i in range(rounds + 2):
            for name in (names if i % 2 == 0 else reversed(names)):
                data = subprocess.check_output([out / (name + '-time'), str(i)])
                if i >= 2:
                    raw.write(data)


def summarize(out):
    values = defaultdict(list)
    for line in csv.reader(io.StringIO((out / 'raw.csv').read_text())):
        _, p, t, n, name, label, *v = line
        values[int(p), int(t), int(n), name, label].append([float(x) for x in v])
    with (out / 'median.csv').open('w', newline='') as f:
        writer = csv.writer(f, lineterminator='\n')
        for key, rows in sorted(values.items()):
            medians = [round(statistics.median(col), 3) for col in zip(*rows)]
            q = statistics.quantiles([row[0] for row in rows], n=4, method='inclusive')
            writer.writerow([*key, *medians, round(q[0], 3), round(q[2], 3)])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path, help='new scratch directory outside checkout')
    parser.add_argument('--cpu', type=int, default=min(os.sched_getaffinity(0)))
    parser.add_argument('--rounds', type=int, default=16)
    parser.add_argument('--step', choices=['prepare', 'measure', 'both'], default='both')
    args = parser.parse_args()
    dest = args.output.resolve()
    if args.rounds < 2:
        parser.error('need at least two paired repetitions')
    if args.step != 'measure':
        dest.mkdir(parents=True)
        prepare(dest)
    if args.step != 'prepare':
        os.sched_setaffinity(0, {args.cpu})
        measure(dest, args.rounds)
        summarize(dest)
        verify(dest)

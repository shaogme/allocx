"""Check public-API diagnostics against an independent capacity/occupancy model."""
import csv
import math
import statistics
import sys
from pathlib import Path


def cells(page, stride, old):
    # Linux x86_64 driver. Enumerate candidates downwards; the allocator
    # separately finds its maximum by binary search.
    for slots in range(page // stride, 0, -1):
        leaves = math.ceil(slots / 64)
        levels = [leaves]
        if not old and leaves > 2:
            while levels[-1] > 1:
                levels.append(math.ceil(levels[-1] / 64))
        align = min(stride, 16)
        offset = math.ceil((1 + sum(levels)) * 8 / align) * align
        if offset + slots * stride <= page:
            return slots, len(levels) - 1, offset
    raise ValueError('empty geometry')


def verify(out):
    work, raw, stacks = {}, {}, {}
    for filename, table in [('work', work), ('stack', stacks), ('raw', raw)]:
        with (out / (filename + '.csv')).open() as f:
            for row in csv.reader(f):
                _, p, t, n, name, label, *values = row
                if name != 'timer':
                    table.setdefault((int(p), int(t), int(n), name, label), []).append(values)

    geometries = [(128, 1), (4096, 64), (4096, 32), (4096, 16), (4096, 8),
                  (4096, 1), (65536, 8), (65536, 1)]
    rounds = len(raw[4096, 1, 16, 'indexed-old', 'tail'])
    if rounds < 2:
        raise ValueError('insufficient repetitions')
    with (out / 'checked.csv').open('w', newline='') as f:
        writer = csv.writer(f, lineterminator='\n')
        writer.writerow(['page', 'stride', 'N', 'policy', 'slots', 'offset', 'handle',
                         'state', 'directory', 'external', 'stack', 'head_reads',
                         'middle_reads', 'tail_reads', 'tail_summary_writes',
                         'tail_alloc_p99_ns', 'tail_free_p99_ns',
                         *(f'tail_pair_ns_{i}' for i in range(2, rounds + 2))])
        for p, t in geometries:
            for n in ([1, 16, 256, 1024] if (p, t) == (4096, 1) else [16]):
                for mode in ['indexed', 'window']:
                    for policy in ['old', 'inline', 'borrowed', 'allocated']:
                        name = f'{mode}-{policy}'
                        case = (p, t, n, name)
                        old = policy == 'old'
                        slots, height, offset = cells(p, t, old)
                        reads = []
                        for label, hole in [('head', 0), ('middle', slots // 2), ('tail', slots - 1)]:
                            count = height + 1 if height else 1 + hole // 64
                            observed = work[*case, label]
                            if observed != [['1', str(count), str(2 * height)]]:
                                raise ValueError((case, label, observed))
                            reads.append(count)
                        sizes = raw[*case, 'size']
                        if len(set(map(tuple, sizes))) != 1 or int(sizes[0][0]) != slots:
                            raise ValueError((case, 'capacity or layout', sizes))
                        if any(int(v[-1]) != offset for v in raw[*case, 'cold']):
                            raise ValueError((case, 'offset', offset))
                        _, handle, state, directory, external = map(int, sizes[0])
                        if not old:
                            unit = 49 if mode == 'indexed' else 33
                            if directory != math.ceil(unit * n / 8) * 8:
                                raise ValueError((case, 'directory', directory))
                            if external != (0 if policy == 'inline' else directory):
                                raise ValueError((case, 'external', external))
                        tail = raw[*case, 'tail']
                        if len(tail) != rounds:
                            raise ValueError((case, 'incomplete', len(tail)))
                        p99 = [statistics.median(int(v[i]) for v in tail) for i in [3, 6]]
                        stack = stacks[*case, 'stack'][0][0] if (p, t) == (4096, 1) else ''
                        writer.writerow([*case, slots, offset, handle, state, directory, external,
                                         stack, *reads, height * 2, *p99, *(v[0] for v in tail)])
        for name, pages in [('indexed-old', '1'), ('indexed-inline', '2')]:
            if work[4096, 1, 16, name, 'live3632'] != [[pages]]:
                raise ValueError((name, 'unexpected page count'))


if __name__ == '__main__':
    verify(Path(sys.argv[1]))

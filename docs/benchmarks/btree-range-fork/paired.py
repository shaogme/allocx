"""One independent quiet-window check. Interleave two processes on one CPU."""
import argparse
import subprocess
from contextlib import ExitStack
from pathlib import Path

from run import SEEDS, binary


def prepare(root):
    src = root / 'lookup'
    dst = root / 'paired'
    dst.mkdir()
    for name in ['main.rs', 'input.rs']:
        (dst/name).write_text((src/name).read_text())
    p = src/'timing.rs'
    text = p.read_text().replace('    f();','    for _ in 0..8 { f(); }')
    text = text[:text.index('    standard();')] + """
    use std::io::{Read, Write, stdin, stdout};
    if !["gap", "one", "eight"].iter().any(|kind| name.ends_with(&format!("/{kind}/consume"))) { return; }
    standard();
    allocx();
    for i in 0..10 {
        let mut s = 0;
        let mut a = 0;
        for j in 0..16 {
            stdout().flush().unwrap();
            stdin().read_exact(&mut [0u8]).unwrap();
            if (i+j)%2 == 0 {
                s += timed(&mut standard);
                a += timed(&mut allocx);
            } else {
                a += timed(&mut allocx);
                s += timed(&mut standard);
            }
            println!("tick");
        }
        println!("sample,{name},{i},{s},{a}");
    }
}

""" + text[text.index('fn ranges<'):]
    (dst/'timing.rs').write_text(text)


def run(d, cpu, variant, n, i):
    seed = SEEDS[i % 3]
    base = d/'raw'/'paired'/variant
    base.mkdir(parents=True, exist_ok=True)
    print(f'paired {n} {variant} {i} CPU {cpu}', flush=True)
    with ExitStack() as stack:
        pair = []
        for side in 'ba' if i % 2 else 'ab':
            exe = d/f'{binary(variant, i, side)}.paired'
            args = ['taskset', '-c', str(cpu), exe, str(n), str(seed), d/f'{n}-{seed}.keys']
            proc = stack.enter_context(subprocess.Popen(args, stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, text=True))
            out = stack.enter_context((base/f'{n}-{i}-{side}.csv').open('x'))
            pair.append((proc,out))
        for _ in range(6*10*16):
            for proc,out in pair:
                proc.stdin.write('!')
                proc.stdin.flush()
                for line in proc.stdout:
                    if line == 'tick\n':
                        break
                    out.write(line)
                else:
                    raise RuntimeError('missing timing pair')
        for proc,out in pair:
            proc.stdin.close()
            out.write(proc.stdout.read())
            assert proc.wait() == 0


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('dir', type=Path)
    parser.add_argument('--cpu', type=int)
    parser.add_argument('--candidate', choices=['F1', 'F2'])
    args = parser.parse_args()
    if args.cpu is None:
        prepare(args.dir)
    else:
        assert args.candidate is not None
        for i in range(12):
            for n in [32768,33911]:
                for name in (['AA',args.candidate] if i%2 == 0 else [args.candidate,'AA']):
                    run(args.dir, args.cpu, name, n, i)

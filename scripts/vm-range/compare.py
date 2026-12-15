"""Build against two source trees, then serialize pinned native trials."""
import argparse
import datetime
import fcntl
import json
import os
import pathlib
import random
import statistics
import subprocess
import time


def build(root, name, out):
    folder = out / name
    folder.mkdir(exist_ok=True)
    path = pathlib.Path(__file__).resolve().with_name("samples.rs")
    cargo = f'''[workspace]
[package]
name = "vm-{name}"
version = "0.0.0"
edition = "2024"
[features]
default = {json.dumps(["legacy"] if name=="legacy" else [])}
legacy = []
[[bin]]
name = "samples"
path = {json.dumps(str(path))}
[dependencies]
'''
    for dep in ("core", "source", "vm"):
        cargo += f'allocx-{dep} = {{path={json.dumps(str(root / "crates" / ("allocx-"+dep)))}}}\n'
    (folder / "Cargo.toml").write_text(cargo)
    subprocess.run(["cargo", "build", "--offline", "--release", "--target-dir", str(folder / "target")], cwd=folder, check=True)
    return folder / "target/release/samples"


def query(program, mode, scale):
    result = subprocess.check_output([program, mode, str(scale)], text=True)
    return {k:float(v) for k,v in map(str.split,result.splitlines())}


def quantile(values, fraction):
    return sorted(values)[round((len(values)-1)*fraction)]


def summary(rows):
    rand = random.Random(177)
    result = {}
    for key in sorted({k for a,b in rows for k in a}):
        if key in ("handle", "phase") or key.startswith("metadata"):
            continue
        pairs = [(a[key],b[key]) for a,b in rows if key in a and key in b]
        if not pairs:
            continue
        ratios = [b/a for a,b in pairs]
        med = statistics.median
        ci = sorted(med(rand.choices(ratios,k=len(pairs))) for _ in range(5000))
        tail = sorted(quantile(rand.choices(ratios,k=len(pairs)),.99) for _ in range(5000))
        result[key] = {"p99_ratio_upper":tail[4874], "n":len(pairs), "ratio":med(ratios), "lo":ci[125], "hi":ci[4874],
                       "ns(a/b)": [[quantile(vals,q) for q in (.5,.95,.99)] for vals in zip(*pairs)]}
    return result


def run(args):
    out = args.out.resolve()
    out.mkdir(parents=True,exist_ok=True)
    with args.lock.open("a") as lock:
        fcntl.flock(lock,fcntl.LOCK_SH)
        here = pathlib.Path(__file__).resolve().parents[2]
        old = build(args.baseline.resolve(),"legacy",out)
        cur = build(here,"candidate",out)
        if args.build_only:
            return
        fcntl.flock(lock,fcntl.LOCK_UN)
        fcntl.flock(lock,fcntl.LOCK_EX)
        os.sched_setaffinity(0,{args.cpu})
        if os.sysconf("SC_PAGE_SIZE")!=4096:
            raise RuntimeError("these fixtures require 4 KiB base pages")
        print("timing",datetime.datetime.now(datetime.timezone.utc),"CPU",args.cpu,flush=True)
        def measured(mode,n):
            fcntl.flock(lock,fcntl.LOCK_EX)
            print("window",mode,datetime.datetime.now(datetime.timezone.utc),flush=True)
            rows = []
            for i in range(n):
                calls=[(old,"legacy"),(old,"legacy") if mode=="aa" else (cur,mode)]
                if i%2:
                    calls.reverse()
                trial=[query(exe,kind,args.scale) for exe,kind in calls]
                if i%2:
                    trial.reverse()
                rows.append(trial)
            fcntl.flock(lock,fcntl.LOCK_UN)
            (out / f"{mode}.json").write_text(json.dumps(rows,indent=1))
            print(mode,len(rows),time.monotonic(),flush=True)
            return rows
        query(old,"legacy",1)
        query(cur,"batch",1)
        data = {"aa":measured("aa",args.controls)}
        for mode in args.modes.split(","):
            data[mode]=measured(mode,args.pairs)
        print("end",datetime.datetime.now(datetime.timezone.utc),flush=True)
        fcntl.flock(lock,fcntl.LOCK_UN)
    report = {mode:summary(rows) for mode,rows in data.items()}
    (out / "report.json").write_text(json.dumps(report,indent=1))
    for mode,cells in report.items():
        for key,v in cells.items():
            print(mode,key,v["n"],"%.4f [%.4f,%.4f]"%(v["ratio"],v["lo"],v["hi"]))


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("baseline",type=pathlib.Path)
    parser.add_argument("out",type=pathlib.Path)
    parser.add_argument("--lock",type=pathlib.Path,required=True)
    parser.add_argument("--cpu",type=int,required=True)
    parser.add_argument("--scale",type=int,default=1)
    parser.add_argument("--controls",type=int,default=12)
    parser.add_argument("--pairs",type=int,default=30)
    parser.add_argument("--modes",default="jump,batch,bitmap,runs,runs2")
    parser.add_argument("--build-only",action="store_true")
    run(parser.parse_args())

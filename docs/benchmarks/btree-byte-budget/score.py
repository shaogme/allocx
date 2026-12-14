"""Validate a complete node-budget experiment and reconstruct paired estimates."""
import argparse
import csv
import random
from collections import defaultdict
from itertools import product
from pathlib import Path
from statistics import median

from build import SELECT
from run import BASIC, FIELDS, GUARDS, HISTORIES, PROFILE, SEEDS, SIZES, cases


def resamples():
    # Each experiment contains 3 strata (one per seed), each with 4 independent
    # process pairs. Resample pairs within each stratum, not individual timings.
    rng = random.Random(951638)
    return [tuple(i % 3 + rng.randrange(4) * 3 for i in range(12)) for _ in range(2000)]


DRAWS = resamples()


def stats(values):
    boot = sorted(median([values[i] for i in draw]) for draw in DRAWS)
    return dict(ratio=median(values), lo=boot[49], hi=boot[1949],
                wins=sum(x < 1 for x in values),
                noise=sorted(abs(x - 1) for x in values)[10],
                **{f"seed{i}": median(values[i::3]) for i in range(3)})


def read(path, expected):
    with path.open(newline="") as source:
        reader = csv.DictReader(source)
        if reader.fieldnames != expected:
            raise ValueError(f"wrong schema for {path}")
        for row in reader:
            if None in row or None in row.values():
                raise ValueError(f"partial row in {path}")
            yield row


def profile(out, phase, selection):
    expected = {(f, n, h, str(t), s) for f, ts in selection.items()
                for n, h, t, s in product(SIZES, HISTORIES, ts, SEEDS[phase])}
    result = {}
    for row in read(out / f"{phase}-profile.csv", [*FIELDS[:4], "seed", *PROFILE]):
        n = int(row["n"])
        key = (row["family"], n, row["history"], row["degree"], int(row["seed"]))
        if key not in expected:
            raise ValueError(f"unexpected profile {key}")
        expected.remove(key)
        p = {k: int(row[k]) for k in PROFILE}
        live = p["leaves"] * p["leaf"] + p["internal"] * p["branch"]
        if min(p.values()) < 0 or live != p["live"] or p["peak"] != live or (
                p["leaf_entries"] + p["leaves"] - 1 != n or
                p["splits"] != p["merges"] or not 0 <= p["depth_sum"] <= n * p["height"]):
            raise ValueError(f"invalid structure for {key}")
        result[key] = p
    if expected:
        raise ValueError(f"missing {len(expected)} profile(s)")
    return result


def samples(out, phase, selection):
    ops = (*BASIC, *(GUARDS if phase != "screen" else ()), "delete")
    names = [p + k for p in ("base_", "test_") for k in ops]
    expected = {(f, n, h, str(t), i) for controls in (True, False)
                for f, n, h, t in cases(selection, SIZES, HISTORIES, controls)
                for i in range(12)}
    result = defaultdict(dict)
    for r in read(out / f"{phase}.csv", [*FIELDS, *names]):
        f, n, h, t, i = r["family"], int(r["n"]), r["history"], r["degree"], int(r["pair"])
        key = (f, n, h, t, i)
        b = int(r["batch"])
        if (key not in expected or r["order"] != ("AB" if i % 2 == 0 else "BA")
                or int(r["seed"]) != SEEDS[phase][i % 3]
                or b != {"screen": 1, "confirm": 2, "long": 6}[phase]):
            raise ValueError(f"unexpected measurement {key}")
        expected.remove(key)
        for op in ops:
            a, c = int(r["base_" + op]), int(r["test_" + op])
            if a <= 0 or c <= 0:
                raise ValueError("nonpositive duration")
            result[f, n, h, t, op][i] = (a / b, c / b)
    if expected:
        raise ValueError(f"missing {len(expected)} pair(s)")
    return result


def summarize(out, phase, selection):
    structures = profile(out, phase, selection)
    by_case = samples(out, phase, selection)
    results = {}
    for key, pairs in sorted(by_case.items()):
        f, n, h, t, op = key
        a = [pairs[i][0] for i in range(12)]
        b = [pairs[i][1] for i in range(12)]
        measured = stats([y / x for x, y in zip(a, b)])
        measured["base_batch_ns"] = median(a)
        measured["test_batch_ns"] = median(b)
        if t.isdecimal():
            ratios = [structures[f, n, h, t, s]["live"] / structures[f, n, h, "8", s]["live"]
                      for s in SEEDS[phase]]
            measured["worst_memory"] = max(ratios)
        else:
            measured["worst_memory"] = ""
        results[key] = measured
    for (f, n, h, t, op), r in results.items():
        r["control_p90"] = max(results[f, n, h, ctl, op]["noise"] for ctl in ("self", "repeat"))
        r["signal"] = signal(t, op, r)
    with (out / f"{phase}-summary.csv").open("w", newline="") as dest:
        writer = csv.writer(dest, lineterminator="\n")
        writer.writerow([*FIELDS[:4], "op", *next(iter(results.values())).keys()])
        for key, row in results.items():
            writer.writerow([*key, *(f"{v:.6f}" if isinstance(v, float) else v
                                    for v in row.values())])
    return results


def signal(t, op, r):
    if not t.isdecimal():
        return "control"
    if r["control_p90"] > .15:
        return "noisy"
    if op in ("hit", "gap") and r["ratio"] <= .90 and r["hi"] < 1 and r["wins"] >= 9:
        return "gain"
    if r["hi"] <= 1.05:
        return "protected"
    return "loss" if r["lo"] > 1.05 else "open"


def noisy(summary):
    return any(r["signal"] == "noisy" for r in summary.values())


def choose(summary):
    # Exploratory ranking, not a pass: pick one per small family by the
    # worst median across hit/gap, both histories and both sizes. Noisy
    # screen cells can nominate a candidate but can never authorize one.
    result = {}
    for f in ("s", "m"):
        candidates = []
        for t in SELECT[f][1:]:
            rows = [summary[f, n, h, str(t), op]
                    for n, h, op in product(SIZES, HISTORIES, ("hit", "gap"))]
            if max(r["worst_memory"] for r in rows) <= 1 and max(r["ratio"] for r in rows) < 1:
                candidates.append((max(r["ratio"] for r in rows), t))
        if candidates:
            result[f] = [8, min(candidates)[1]]
    return result


def verdict(summary, selection):
    for f, (_, degree) in selection.items():
        cells = [r for (fam, _, _, t, _), r in summary.items()
                 if fam == f and t.isdecimal()]
        hit_gate = all(any(summary[f, n, h, str(degree), op]["signal"] == "gain"
                           for op in ("hit", "gap"))
                       for n, h in product(SIZES, HISTORIES))
        reasons = {v: sum(r["signal"] == v for r in cells)
                   for v in ("gain", "protected", "noisy", "open", "loss")}
        eligible = (hit_gate and all(r["worst_memory"] <= 1 and
                                     r["signal"] in ("gain", "protected") for r in cells))
        print(f, degree, reasons, "timing+live filter:", "eligible" if eligible else "stop")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    out = parser.parse_args().out
    selection = choose(summarize(out, "screen", SELECT))
    print("nominees", selection)
    if selection:
        result = summarize(out, "confirm", selection)
        if noisy(result):
            result = summarize(out, "long", selection)
        verdict(result, selection)

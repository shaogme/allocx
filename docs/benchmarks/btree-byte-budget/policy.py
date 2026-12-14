"""Independent x86_64 layout and cap verifier; a preference is not a contract."""
import argparse
import csv
from itertools import product
from pathlib import Path

from build import DEGREES, SELECT
from score import profile, read

# (size, alignment), including each field type's padding.
TYPES = {"s": ((4, 4), (0, 1)), "m": ((8, 8), (8, 8)),
         "b": ((8, 8), (256, 1)), "a": ((64, 64), (128, 128))}
MAX = 2**64 - 1
# No production opt-in has been accepted. An empty allowlist is deliberate;
# a fresh timing run is not sufficient to grant a layout production status.
REVIEWED = frozenset()


def pad(n, align):
    result = (n + align - 1) // align * align
    if result > MAX // 2:
        raise OverflowError("non-representable Layout")
    return result


def geometry(t, key, value):
    if not 2 <= t <= 128:
        raise ValueError("degree does not fit the tagged node")
    pos, alignment = 2, 2
    for size, align in (key, value):
        pos = pad(pos, align) + (2 * t - 1) * size
        alignment = max(alignment, align)
    leaf = pad(pos, alignment)
    # Append children before the final padding, not after the padded leaf!
    child = pad(pos, 8)
    return leaf, pad(child + 2 * t * 8, max(alignment, 8)), child


def choose(types, limit, reviewed=None):
    # None means a hard cap. For soft preferences only, a reviewed set
    # restricts possible promotions, but F8 is always a legal fallback.
    for t in range(128, 1, -1):
        if reviewed is not None and t <= 8:
            geometry(8, *types)  # Even a fallback must be representable.
            return 8
        if reviewed is not None and t not in reviewed:
            continue
        try:
            cost = max(geometry(t, *types)[:2])
        except OverflowError:
            if t == 2:
                raise
            continue
        if cost <= limit:
            return t
    return None


def expected_cost(t, leaf, branch, limit, granule):
    if leaf > limit:
        return 0, 0
    if branch > limit:
        return 2 * t - 1, pad(leaf, granule)
    # After ascending inserts, each non-last node below the root holds t-1
    # entries. At internal levels a split first occurs at 2t+1 children.
    leaves = 4096 // t
    children, internal = leaves, 0
    while children > 1:
        children = max(1, (children - 1) // t)
        internal += children
    return 4096, leaves * pad(leaf, granule) + internal * pad(branch, granule)


def verify(caps, experiment):
    expected = set(product([*DEGREES, 128], TYPES, (512, 1024, MAX), (1, 64)))
    actual = {}
    for row in read(caps, ["degree", "family", "limit", "granule", "inserted", "backing"]):
        key = int(row["degree"]), row["family"], int(row["limit"]), int(row["granule"])
        if key not in expected:
            raise ValueError(f"unexpected cap: {key}")
        expected.remove(key)
        t, f, limit, granule = key
        leaf, branch, _ = geometry(t, *TYPES[f])
        result = int(row["inserted"]), int(row["backing"])
        if result != expected_cost(t, leaf, branch, limit, granule):
            raise ValueError(f"allocator disagreement: {key}, {result}")
        actual[key] = result
    if expected:
        raise ValueError("missing cap experiments")
    for (f, _, _, t, _), p in profile(experiment, "screen", SELECT).items():
        if (p["leaf"], p["branch"]) != geometry(int(t), *TYPES[f])[:2]:
            raise ValueError("profile layout disagreement")
        for budget in (512, 1024):
            if p[f"b{budget}"] != (choose(TYPES[f], budget) or 0):
                raise ValueError("profile budget disagreement")
    return actual


def report(caps, experiment):
    actual = verify(caps, experiment)
    with (caps.parent / "policy.csv").open("w", newline="") as dest:
        writer = csv.writer(dest, lineterminator="\n")
        writer.writerow(["family", "policy", "degree", "leaf", "branch", "within_cap",
                         "exact_4096", "rounded_4096"])
        for f, types in TYPES.items():
            for name in ("F8", "B512", "B1024", "P512", "P1024"):
                limit = MAX if name == "F8" else int(name[1:])
                reviewed = None if name.startswith("B") else REVIEWED
                t = choose(types, limit, reviewed)
                if t is None:
                    writer.writerow([f, name, "NoFit", "", "", False, "", ""])
                    continue
                leaf, branch, _ = geometry(t, *types)
                writer.writerow([f, name, t, leaf, branch, max(leaf, branch) <= limit,
                                 *(actual[t, f, MAX, g][1] for g in (1, 64))])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("caps", type=Path)
    parser.add_argument("experiment", type=Path)
    args = parser.parse_args()
    report(args.caps, args.experiment)

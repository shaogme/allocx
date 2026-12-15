"""Read layered_budgets output and report paired median ratios; Python 3."""
import random
import statistics
import sys
from collections import defaultdict

rows = defaultdict(lambda: defaultdict(list))
for line in sys.stdin:
    name, order, n, m, *metrics = line.split()
    data = list(map(float, metrics))
    if int(n) * data[0] < 49999999 or int(m) * data[1] < 49999999:
        raise ValueError("sample shorter than 50ms")
    rows[name]["AA" if order == "AA" else "AB"].append(data)
rng = random.Random(0xB00C)


def interval(data, index):
    ratios = [r[index + 1] / r[index] for r in data]
    boot = sorted(statistics.median(rng.choices(ratios, k=len(data))) for _ in range(5000))
    return f"{statistics.median(ratios):.3f} [{boot[125]:.3f}, {boot[4874]:.3f}]"


for name, samples in rows.items():
    if len(samples["AA"]) != 12 or len(samples["AB"]) != 60:
        raise ValueError("incomplete pairs")
    for index, label in enumerate(["ns", "p50", "p99"]):
        i = index * 2
        a = statistics.median(r[i] for r in samples["AB"])
        b = statistics.median(r[i + 1] for r in samples["AB"])
        print(name, label, f"{a:.2f}->{b:.2f}", "AA", interval(samples["AA"], i),
              "AB", interval(samples["AB"], i))

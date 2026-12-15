"""Paired (not event-count weighted) intervals and per-row attribution."""

from collections import Counter, defaultdict
from functools import lru_cache
from operator import itemgetter
from random import Random
from runpy import run_path
from statistics import median

from .machine import ROOT

# Reuse the tree controller without changing its output or gate semantics.
TREE = run_path(str(ROOT / "scripts/bench-tree.py"))
ORDER, PAIRS = TREE["RUN_ORDER"], TREE["PAIRS"]
median_mad = TREE["median_and_mad"]
B = TREE["BOOTSTRAP_RESAMPLES"]


@lru_cache(maxsize=8)
def draws(blocks, strata, count):
    # Resample process blocks first, then complete paired ratios within fixed
    # seed × order strata. Reuse the same RNG stream for equal matrix shapes.
    rng = Random(0xA110C + blocks * 1024 + strata * 32 + count)
    out = []
    for _ in range(B):
        indices = []
        for block in rng.choices(range(blocks), k=blocks):
            for group in range(strata):
                start = (block * strata + group) * count
                indices.extend(rng.choices(range(start, start + count), k=count))
        out.append(itemgetter(*indices))
    return out


def interval(blocks):
    first = blocks[0]
    strata = sorted(first)
    width = len(first[strata[0]])
    values = [value for block in blocks for order in strata for value in block[order]]
    if not all(sorted(block) == strata and all(len(p) == width for p in block.values()) for block in blocks):
        raise ValueError("incomplete paired strata")
    boot = sorted(median(draw(values)) for draw in draws(len(blocks), len(strata), width))
    return dict(mid=median(values), lo=boot[B // 40 - 1], hi=boot[-B // 40 - 1], pairs=len(values))


def ratios(group, phase, reference=None):
    strata = defaultdict(list)
    for key, (a, b) in sorted(group.items()):
        p, seed, index = key
        if p == phase:
            denominator = a if reference is None else reference[key][1]
            strata[seed, index % 2].append(b / denominator)
    return strata


def acceptable(ctrl):
    return ctrl["lo"] >= .95 and ctrl["hi"] <= 1.05


def classify(ratio, controls):
    if not all(map(acceptable, controls)):
        return "noise"
    if ratio["hi"] < 1.05:
        return "pass"
    return "slow" if ratio["lo"] >= 1.05 else "open"


def summarize(runs, order):
    results = {}
    for name in sorted(runs[0]):
        groups = [r[name] for r, role in zip(runs, order, strict=True) if role == "candidate"]
        paired = [sample for g in groups for k, sample in g.items() if k[0] == "AX"]
        a, b = zip(*paired, strict=True)
        controls = {
            f"{role}.{phase}": interval([ratios(r[name], phase)
                                        for r, side in zip(runs, order, strict=True) if side == role])
            for role in sorted(set(order)) for phase in ("AA", "XX")
        }
        ratio = interval([ratios(g, "AX") for g in groups])
        status = classify(ratio, [controls["candidate.AA"], controls["candidate.XX"]])
        row = dict(std_ns=median_mad(a), allocx_ns=median_mad(b), controls=controls,
                   ratio=ratio, state=status)
        if len(order) == len(ORDER):
            row["baseline_over_std"] = interval([ratios(runs[i][name], "AX") for i, _ in PAIRS])
            row["candidate_over_baseline"] = interval([
                ratios(runs[j][name], "AX", runs[i][name]) for i, j in PAIRS])
            row["change_usable"] = all(map(acceptable, controls.values())) and name != "layout.builder.random"
        results[name] = row
    return results


def noisy(results):
    return any(not all(map(acceptable, row["controls"].values())) for row in results.values())


def counts(results):
    families = defaultdict(Counter)
    for key, row in results.items():
        families[key.split(".")[0]][row["state"]] += 1
    return dict(families)


def fmt(v):
    return f"{v['mid']:.4f} [{v['lo']:.4f}, {v['hi']:.4f}]"


def md(report):
    host, scores = report["host"], report["timing"]
    lines = [
        f"# HashMap / HashSet · {report['backend']} · {report['working_set']} / {report['part']}",
        "",
        f"版本 `{report['revision']}`，基线 `{report['baseline'] or '未指定'}`。"
        f"CPU {host['cpu']}（{host['model']}），SMT 同胞 {host['smt'] or '未知'}。"
        f"参考 N={report['size']:,}，LLC={report['llc_bytes'] or '未知'} B。"
        f"计划 SHA-256 `{report['plan_hash']}`。",
        "",
        f"**Core 筛选：{report['screen']}**。不是发布判定。"
        "候选/标准库配对比值按格判读，比值越低越好。每侧为 ns/单位的中位数 ± MAD。"
        "A/A 为 std/std，X/X 为 allocx/allocx。区间是完整配对的分层重采样 95% 区间，"
        "不是同时置信带。跨版本数值只在相同输入和独立对照有效时供判断。",
        "",
        "## 计时",
        "",
    ]
    for group, bucket in counts(scores).items():
        lines += [f"{group}（{sum(bucket.values())} 格）：" + "，".join(f"{k} {v}" for k, v in bucket.items()), ""]
    if scores:
        lines += ["| ID | std | allocx | allocx/std | A/A | X/X | 候选/基线 | 状态 |",
                  "|---|---:|---:|---:|---:|---:|---:|---|"]
    for name, r in scores.items():
        change = fmt(r["candidate_over_baseline"]) if "candidate_over_baseline" in r else "N/A"
        if not r.get("change_usable", True):
            change += "（不判）"
        a, b = r["std_ns"], r["allocx_ns"]
        lines.append(f"| {name} | {a[0]:.3f} ± {a[1]:.3f} | {b[0]:.3f} ± {b[1]:.3f} | "
                     f"{fmt(r['ratio'])} | {fmt(r['controls']['candidate.AA'])} | "
                     f"{fmt(r['controls']['candidate.XX'])} | {change} | {r['state']} |")
    lines += ["", "## 空间与结构", "",
              "同轨重放，按种子取中位请求字节；只比较公开请求，不估 std 槽数或 RSS。"
              "完整阶段、申请笔数、迁移触发位置、结构和分位数见原始 CSV。", ""]
    for side, observation in report["observations"].items():
        lines += [f"### {side}", ""]
        if observation.get("space"):
            lines += ["| 格 | std 常驻 / 峰值 (B) | allocx 常驻 / 峰值 (B) | allocx 常驻 B/项 |",
                      "|---|---:|---:|---:|"]
            for name, pair in observation["space"].items():
                s, x = pair["std"], pair["allocx"]
                lines.append(f"| {name} | {s['live']} / {s['peak']} | {x['live']} / {x['peak']} | {x['bytes_per_item']:.3f} |")
            lines += ["", f"结构回放：{observation['probes']} 行；独立长尾：{observation.get('tails', '未运行')} 行。", ""]
            lines += ["| allocx 结构（按种子取中位数） | 墓碑 | 溢出 | 最长链 | p99 组 | p99 比较 | spill 扫描次数 / 槽数 |",
                      "|---|---:|---:|---:|---:|---:|---:|"]
            for name, row in observation["probe_data"].items():
                lines.append(f"| {name} | {row['deleted']} | {row['spills']} | {row['longest']} | "
                             f"{row['p99group']} | {row['p99eq']} | {row['scans']} / {row['slots_scanned']} |")
            lines.append("")
            if "tail_data" in observation:
                lines += ["逐次读钟，未扣空对照；列为各种子分位数的中位数，不是混合分位数。"
                          "allocation_ns 列按独立计数重放的申请下标关联延迟，不证明内部原因。",
                          "", "| 单步 (ns) | p50 | p95 | p99 | p99.9 | max |",
                          "|---|---:|---:|---:|---:|---:|"]
                for name, row in observation["tail_data"].items():
                    lines.append(f"| {name} | {row['p50']} | {row['p95']} | {row['p99']} | {row['p999']} | {row['max']} |")
                lines.append("")
        for lane in ("failures", "rehash", "replay"):
            if lane in observation:
                lines += [f"**{lane}**", "", "```", *[f"{k}: {dict(v) if isinstance(v, dict) else v}"
                             for k, v in observation[lane].items()], "```", ""]
    return "\n".join(lines) + "\n"

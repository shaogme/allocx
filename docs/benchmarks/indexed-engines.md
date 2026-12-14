# Indexed engines: acceptance measurements

> Historical indexed-engine snapshot. For the current Slab layout, bounded
> search and paired measurements, see [Slab directory and summary](slab-summary.md).
> For the explicit Arena policies and scoped vector probe, see [Arena tail policies](arena-tail.md).

Linux x86_64 cloud VM, reported Intel Xeon Platinum 8573C, rustc 1.100.1, optimized Cargo bench profile. Five same-environment runs per revision; no CPU pinning. These are local exploratory timings, not worst-case bounds. The old run used revision 407c100. Reproduce the new run with:

```sh
cargo bench -p allocx --bench composition --features composition,buffer,sync,stats
cargo bench -p allocx --bench composition --features composition,buffer,sync,stats,engine-diagnostics
cargo bench -p allocx --bench composition --features composition,buffer,sync,stats,vm,arena
cargo bench -p allocx-vm --bench vm_reclaim -- --reservation-mib=8 --extent-mib=1 --reclaim-mib=1 --trials=5
```

## Same workload, no diagnostic counters

Each run uses 100,000 sequential allocate/release pairs (24 bytes aligned to 16), a 64 KiB root, 16-byte minimum blocks and 4 KiB slab pages with 64-byte slots. The last two columns are **one** operation per run, outside the pair loop. Units ns. The old harness did not record p95 or separate slab free.

| Revision/run | Buddy p50/p95/p99 | Slab p50/p95/p99 | Buddy tail free | Slab oldest-page reuse |
|---|---:|---:|---:|---:|
| old 1 |74/–/110|36/–/50|3923|402|
| old 2 |89/–/106|50/–/58|3931|340|
| old 3 |55/–/63|35/–/44|3621|299|
| old 4 |55/–/77|36/–/49|3610|284|
| old 5 |55/–/77|36/–/45|3581|305|
| new 1 |107/131/183|42/44/56|102|74|
| new 2 |107/159/196|43/51/61|170|61|
| new 3 |107/186/224|43/46/57|103|80|
| new 4 |107/119/133|42/45/60|107|71|
| new 5 |107/121/133|43/46/56|135|68|

Median Buddy tail free fell from 3,621 to 107 ns with 2,048 free blocks. Median Slab reuse fell from 305 to 71 ns; the separately timed new free took 174/171/202/120/208 ns. A separate instrumented run recorded **2 membership tests**, **5 directory probes** (4 branches plus a leaf) and **1 bitmap word** for those scenarios. The old printed 1,008-bit figure was a formula, not actual reads: full pages were skipped. The host test also checks indexed lookup bounds at 1, 16, 256 and 1,024 pages.

**Tradeoff:** median p99 for the simple hot loop regressed 77→183 ns for Buddy and 49→57 ns for Slab, exceeding the proposed 10% review threshold in both. Median throughput was 6.54→5.20 million pairs/s for Buddy and 10.63→10.52 million for Slab. This loop always splits and remerges the sole free root, a case with no long search to remove. Each order now maintains membership bits and two links, and the slab maintains a directory and state queues. These are additional operations, not a profiled attribution of all elapsed time. The change prioritizes bounded searches and separately reclaimable leases over this case. Applications dominated by single-block churn should remeasure before migration. The inline directory layouts in the uninstrumented composition build cost 1,680 B for Buddy and 1,736 B for Slab, excluding handles and page-local metadata. Slab remains at 63 slots and 64 B total overhead/padding per page in this case.

## Arena and VM

With the additional Linux arena/VM features, each test starts with zero leases, grows and touches one byte per page, exits the scope, measures 1,000 more scopes using those cached chunks, then trims and decommits. Medians of five runs, ns:

| 4 KiB pages | Grow/touch/scope | Cached scope p50/p95/p99 | Trim | Decommit | Returned bytes |
|---:|---:|---:|---:|---:|---:|
|1|6439|46/47/66|203|6409|4096|
|8|30649|214/251/331|898|15429|32768|
|64|176908|2231/2344/4661|3289|94366|262144|

Each iteration asserts exact chunk count and rewound cursors. Whole-lease returns and accepted decommits were checked separately, not added. The independent VM benchmark reported 1 MiB decommitted, zero committed remaining and no decommit error in all five runs. No RSS, other-host throughput or cross-platform VM runtime claim is made.

# ThreadCache: retention, contention and retirement

Use the **single-ticket policy without prefetch by default**. The new implementation
bounds owner metadata, can cap retained storage and does not wait for a foreign
producer on retirement. It is not a general throughput improvement. Even without
a byte budget, a warmed single-owner loop took 37.51 ns per pair versus 16.14 ns
for the old `R=0` cache. With a budget it took 56.93 ns. Compare the actual upstream
first: this host's `System` already handles these tiny same-thread pairs cheaply.

## Workloads and controls

On 2026-12-15, Linux 7.3.8-xanmod1 x86-64, Ryzen 9 7950X, rustc 1.100.1,
optimized Cargo bench profile. Prebuilt binaries ran in separate exclusive
benchmark windows, 09:23:42–09:26:34 UTC and 09:27:16–09:27:44 UTC for the
longer retest. CPU sets below are process affinities, not scheduler isolation or
a guarantee of which worker gets which core. No SMT siblings in a set.

The driver requests 48 or 240 bytes aligned to 16. All caches have two classes
(64 and 256 bytes, alignment 16, normalized requests 96 and 288 bytes), 64
slots per class per owner. Same `System` upstream; the direct control uses the
original customer layout, not the cache's padded request.

- **Old**: commit `48fbed383d8dc57ab9e8f4993166cb435530054f`.
  `R=0` can retain on the releasing thread; `R=32` additionally has a
  32-slot owner queue. Neither has an instance-wide registration limit.
- **Static**: eight fixed owner slots, 9,320 bytes for storage and registry
  combined here, no byte budget. The bare slots alone bound retained backing
  storage to 196,608 bytes. **Budget** adds a 65,536-byte cap, class ceilings
  49,152 / 32,768, low/high watermarks 32,768 / 57,344 and one ticket at a time.
- **Credit** uses the same caps but takes up to eight tickets at once.
  **Batch** adds up to seven extra upstream calls on a miss. **Managed** uses
  Budget, not Batch, and hands off instead of synchronously retiring. The
  controller completes those claims after all workers join. Maintenance
  batch size is eight. **Exit** relies on native TLS cleanup.
- **Local** reuses one small block. **Mixed** substitutes a large block every
  eighth operation. **Burst** allocates 64 before releasing them, one large
  per four. **Pipe** sends packets of 16 small blocks round-robin from one
  allocator to one or four releasing threads, with four queued packets per
  receiver. Pipe times include channel traffic and backpressure.

## Steady state

Throughput in **million allocate/release pairs per second**, based on median
elapsed time. Each process starts and warms workers sequentially (4,096 small
pairs each). The timed span runs from the earliest worker start to the last
finish; it excludes registration, warmup, snapshots, retirement and join. The
benchmark does not write customer payloads. `local` uses 1,048,576 pairs per
process, the other rows 262,144 divided among workers. New 16-worker runs
admit only eight owners; the remainder use normalized direct fallback.

| Trace / CPUs | System | Old R=0 | Old R=32 | Static | Budget | Credit | Batch | Managed | A/A p90 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Local 1 / 11 | 164.14 | 61.96 | 17.51 | 26.66 | 17.56 | 21.32 | 21.31 | 17.54 | 2.9% |
| Mixed 4 / 8–11 | 321.60 | 20.85 | 19.42 | 13.60 | 5.55 | 11.16 | 12.24 | 5.55 | 28.2% |
| Mixed 8 / 8–15 | 602.77 | 18.94 | 14.66 | 14.65 | 4.46 | 11.05 | 11.52 | 4.53 | 5.9% |
| Mixed 16 / 0–15 | 687.15 | 9.11 | 7.65 | 11.84 | 6.20 | 9.18 | 8.57 | 6.01 | 39.5% |
| Burst 8 / 8–15 | 252.92 | 19.58 | 13.87 | 15.99 | 4.46 | 7.81 | 5.15 | 4.55 | 12.9% |
| Pipe 1→1 / 10–11 | 13.00 | 8.21 | 5.06 | 5.54 | 5.36 | 5.45 | 5.31 | 5.40 | 8.8% |
| Pipe 1→4 / 8–12 | 8.46 | 6.42 | 4.78 | 5.66 | 5.62 | 5.61 | 5.12 | 5.60 | 2.6% |

Each row used a warmup process per variant, 12 pairs of Budget against itself,
then 20 paired sweeps in table order, rotating left by three every two sweeps
and reversing every second sweep (AB/BA). A/A p90 is the nearest-rank 90th
percentile of `max(a/b, b/a) - 1`. Treat values above 15% as **inconclusive**.
Rechecking Mixed 4 and 16 at 1,048,576 pairs with R=0, Budget, Credit and Batch
still gave 25.2% and 40.0% noise respectively. Do not rank those rows.

Paired **elapsed-time** ratios below are medians, not ratios of the table
medians. Brackets are order statistics 6 and 15 of 20 (nominal 95.9%
distribution-free median interval assuming independent pairs). On this host:

- Mixed 8: Budget / R=0 was **4.186 [4.071, 4.515]**; Credit / Budget was
  **0.400 [0.391, 0.416]**. Reusing tickets removes nearly all global
  reservation attempts for this workload, at the cost of 21,504 bytes in
  empty credits for 3,072 bytes of actual stored blocks.
- Burst 8: Credit / Budget was **0.578 [0.563, 0.606]**, but release p99
  rose from 3,010 to 4,620 ns. Batch / Credit was **1.473 [1.403, 1.544]**.
  Reserving and prefetching more is a poor default near the watermarks.
- Pipe 1→4: Budget / R=32 was **0.850 [0.843, 0.858]**, but Budget / R=0
  was **1.146 [1.137, 1.161]**. Removing the queue shifts foreign returns
  to the upstream. The new path issues many more upstream requests than R=32
  and has worse tail latency; results can change with a slower upstream.

## Latency and memory

Entries are **allocation p50/p99; release p50/p99**, in ns, median of five
independent 65,536-pair runs with a timer around each operation (not around
the channel). These include clock overhead and must not be added to infer
throughput. The historical column uses R=0 for local traces and R=32 for Pipe.

| Trace | Historical | Budget | Credit | Batch |
|---|---|---|---|---|
| Local 1 | 20/30; 20/30 | 40/50; 40/70 | 40/40; 40/60 | 40/40; 40/60 |
| Mixed 8 | 180/680; 80/140 | 550/1,290; 560/2,950 | 300/660; 160/450 | 290/640; 140/450 |
| Burst 8 | 150/690; 90/140 | 530/1,240; 370/3,010 | 400/1,380; 250/4,620 | 440/7,070; 220/6,290 |
| Pipe 1→1 | 70/520; 90/250 | 70/840; 70/800 | 70/840; 70/790 | 70/2,780; 70/1,010 |
| Pipe 1→4 | 80/600; 100/300 | 60/1,071; 90/1,270 | 60/1,040; 90/1,240 | 60/2,560; 90/1,200 |

Three separate **audit** processes per combination, 131,072 pairs each.
Counts are medians of post-warmup upstream allocation calls, global reservation
CAS attempts (not refunds or class claims) and pressure activations. Byte columns
are maxima of observed samples, taken independently before, during (20 µs receive
timeouts) and after the workload. Short peaks may be missed; these are **not**
a proof of the budget. End-of-work snapshots are quiescent and the driver
checks that retained bytes plus empty credits equal the charge.

| Trace | Policy | Upstream calls | CAS | Pressure | Stored B | Charged B |
|---|---|---:|---:|---:|---:|---:|
| Mixed 8 | Budget | 5,107 | 352,272 | 0 | 3,072 | 3,072 |
| Mixed 8 | Credit | 8 | 8 | 0 | 3,072 | 24,576 |
| Mixed 8 | Batch | 64 | 83 | 0 | 24,576 | 44,064 |
| Burst 8 | Static | 504 | 0 | 0 | 73,728 | n/a |
| Burst 8 | Budget | 11,842 | 365,431 | 9 | 57,312 | 57,408 |
| Burst 8 | Credit | 17,317 | 53,221 | 150 | 49,536 | 57,696 |
| Burst 8 | Batch | 38,145 | 140,458 | 284 | 50,976 | 57,408 |
| Pipe 1→4 | Old R=32 | 61 | n/a | n/a | 6,816 | n/a |
| Pipe 1→4 | Budget | 131,071 | 0 | 0 | 480 | 480 |
| Pipe 1→4 | Batch | 131,064 | 114,681 | 0 | 3,840 | 7,200 |

CAS contention can exhaust the finite retry limit even below high water.
High is a pressure threshold, not a cap; tickets may cross high but not the
hard ceiling. For Mixed 16 exactly 65,536 of 131,072 customer allocations
bypassed the owner table. Audit instrumentation can change scheduling, notably
queue occupancy. `peak_request_bytes` counts outstanding upstream requests,
including live customer blocks and old TLS metadata. It is **not** the budget,
RSS or bytes retained by the system allocator.

## Idle and exit

With eight owners serially filling 64 small blocks each, high was exactly
49,152 B. Four responsive owners took 32 polls of up to eight blocks to
drain themselves. The other four were parked by the driver: **24,576 B
remained charged, above low (18,432 B)**. A reclaim request did not grant
access to a parked owner's slots. One more cooperating owner was needed.
Over 32 trials per case on CPUs 8–15:

| Idle action | Calls to low, including polls | Total calls | Median / worst slowest call (ns) |
|---|---:|---:|---:|
| Flush | 33 | 36 | 1,680 / 2,020 |
| Retire | 33 | 36 | 1,765 / 3,120 |
| Handoff then scan + finish | 41 | 68 | 510 / 6,650 |

One flush or retirement can return 64 blocks. Handoff itself releases none;
each scan plus finish gets at most eight blocks here. These observations
bound neither scheduler stalls nor upstream release latency. All three paths
ended with zero retained and charged bytes.

For context churn, each policy ran 64 successive waves of eight new workers
in one process (4,096 mixed pairs per wave), then a separate 16-wave audit.
Median setup, including spawn, registration and 4,096 warmup pairs **per
worker**, was 2,191 µs for Budget, 2,265 µs for Managed and 2,272 µs for
Exit. Median shutdown including join and any reap was 48.6, 48.9 and
50.7 µs respectively. Every wave reclaimed its owner slots. Audit runs
checked balanced upstream calls and zero outstanding request bytes after
joining. These are cooperative exits and normal native TLS callbacks,
not a test of forced thread death or a license to reclaim unproven owners.

## Reproduction

```sh
cargo bench -p allocx-cache --bench thread_cache --features managed-retire -- \
  --trace=mixed --workers=8 --variant=budget --pairs=262144 --mode=time
cargo bench -p allocx-cache --bench thread_cache --features managed-retire -- \
  --trace=burst --workers=8 --variant=credit --pairs=131072 --mode=audit
cargo bench -p allocx-cache --bench thread_cache --features managed-retire -- \
  --trace=pipe --workers=4 --variant=budget --pairs=65536 --mode=latency
cargo bench -p allocx-cache --bench thread_cache --features managed-retire -- \
  --trace=idle --variant=managed
cargo bench -p allocx-cache --bench thread_cache --features thread-local -- \
  --trace=mixed --workers=8 --variant=exit --pairs=4096 --rounds=64
```

For paired runs build once with `--no-run`, then call the printed executable
directly using `taskset -c <cpu-list>`. Variants: `system`, `static`, `budget`,
`credit`, `batch`, `managed`, `exit`. The fixed idle scenario accepts `flush`,
`budget` (retire) or `managed`. A round recreates the worker group, not the
registry. An exclusive machine-wide benchmark lock must also exclude builds
and unrelated tests; git worktrees alone do not isolate timing.

To reproduce only the **historical controls**, use a scratch checkout of the
old revision above, copy `crates/allocx-cache/benches/thread_cache/load.rs` into
the same path and replace the scratch `benches/thread_cache.rs` with the adapter
below. Use that revision's `remote-free` feature for both controls, passing
`--variant=local` or `--variant=remote`. No old feature is needed in the current
checkout.

```rust
#[path = "thread_cache/load.rs"]
mod load;

use allocx_cache::ThreadCacheStorage;
use allocx_core::{Inspect, InspectOutput};
use load::{Hooks, Snapshot, Trial, Upstream};

static LOCAL: ThreadCacheStorage<Upstream, 2, 64, 0> = ThreadCacheStorage::new();
static REMOTE: ThreadCacheStorage<Upstream, 2, 64, 32> = ThreadCacheStorage::new();

fn probe<A: Inspect>(allocator: &A) -> Snapshot {
    let mut nodes = [None; 4];
    let mut counters = [None; 64];
    let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("inspect");
    let _ = output.capture(allocator);
    let retained = output.nodes()[0].expect("node").stats().retained_bytes().expect("retained");
    Snapshot { retained, ..Snapshot::default() }
}

fn run<const R: usize>(t: &Trial, s: &'static ThreadCacheStorage<Upstream, 2, 64, R>) {
    let target = s.try_init_in(t.upstream(), t.classes()).expect("historical cache");
    t.run(Hooks {
        target,
        capacity: usize::MAX,
        enter: |_| true,
        leave: |_| {},
        finish: |_| {},
        snapshot: probe,
    });
}

fn main() {
    let t = Trial::read();
    match t.variant() {
        "system" => t.system(),
        "local" => run(&t, &LOCAL),
        "remote" => run(&t, &REMOTE),
        _ => panic!("unexpected baseline"),
    }
}
```

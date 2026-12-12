# RFC 0004 composition benchmark baseline

The reproducible harness is [`crates/allocx/benches/composition.rs`](../../crates/allocx/benches/composition.rs).
Run it three times with:

```sh
cargo bench -p allocx --bench composition --features composition,buffer,sync,stats
```

This local baseline is the median of three optimized runs on 2026-12-02 with `rustc`/`cargo`
`1.100.1`, Linux x86_64, and an AMD Ryzen 9 7950X. Each uncontended row records 100,000
allocate/release pairs for a 24-byte, 16-byte-aligned request. The throughput denominator is
wall time for the full loop, including timestamp and sample recording. The p50/p99 values are
per-pair wall time and include both allocator calls. The four-thread row records 20,000 pairs per
worker through one shared `SpinLock`; its latency includes lock waiting, critical sections, and
timestamp overhead. It is an observed local workload, not a standalone lock-wait measurement or
a portable performance claim.

| Path | Pairs/s | p50 ns/pair | p99 ns/pair |
| --- | ---: | ---: | ---: |
| `Buddy` | 16,375,397 | 30 | 40 |
| `Slab` | 20,372,478 | 20 | 30 |
| `Fallback<Buddy, Buddy>` | 17,531,858 | 30 | 40 |
| `SpinLock<Quota<SizeClasses<Slab, Buddy>>>`, one worker | 17,184,153 | 40 | 40 |
| Same composition, four workers | 2,873,762 | 320 | 9,581 |

The four-worker p50 and p99 exceed the one-worker locked pair latency by 280 ns and 9,541 ns in
this run set. This difference is a contention indicator; the API does not expose isolated lock
wait duration.

## Error context and failure-path measurement

The benchmark measures a double-failure `Fallback`: the primary reports `Exhausted`, the secondary
reports a POSIX-domain backend error, and each result merges both causes while updating retry and
secondary-failure counters. It also measures `Stats` counting an aggregated `Exhausted` plus
`QuotaExceeded` error and checks both Inspect counters after the timed loop. Across three optimized
runs on the same host, median results were **8 ns per Fallback failure** (**113,005,459 errors/s**)
and **11 ns per Stats failure** (**88,912,677 errors/s**). Each 100,000-request run reported 100,000
Fallback retries, 100,000 secondary failures, and 100,000 counts for each Stats category.
`size_of::<AllocError>()` was **40 bytes** on this target. The timings include the wrapper call,
summary handling, loop, and result handoff; they are not isolated instruction costs or portable
performance guarantees.

## Storage and scan measurements

The workload uses a 64 KiB buddy root, 16-byte minimum buddy blocks, 4 KiB slab pages, and 64-byte
slots. The full composition report was captured with 32 live slots:

| Measurement | Result |
| --- | ---: |
| Quota live requested bytes | 768 B |
| Slab pages retained | 4,096 B |
| Buddy extent retained by the slab | 65,536 B |
| Slab slots per page | 63 |
| Slab metadata, alignment padding, and page tail | 64 B/page |

For the 24-byte request, Buddy rounds to a 32-byte block (8 B internal slack). Slab uses a 64-byte
slot (40 B slack per live slot); with 32 live slots this is 1,280 B of slot slack, while the page
also retains 31 free slots and 64 B of metadata/padding. Fallback places a 16-byte owner header
before the payload on this target; its 40-byte backend request rounds to a 64-byte Buddy block.
`SizeClasses`, `Quota`, and `SpinLock` add no per-block storage.

The scan workload constructs the maximum free-list length for the configured 64 KiB root: it
allocates all 4,096 minimum blocks, returns every other block, then releases a block whose buddy is
at the tail. The release visits 2,048 intrusive free-list nodes; median observed time was 1,980 ns.
The slab scan fills all 16 pages, returns the final slot in the oldest page, then allocates again.
It visits all 16 page headers and reads 1,008 bitmap bits; median observed time was 170 ns. These
scan counts are derived from the deterministic workload and current traversal order; the
production allocators do not maintain scan counters.

The results show the intended fragmentation and retention costs for this fixed workload. They do
not imply a worst-case execution-time bound: scan length grows with root/page configuration, and
the shared spin lock can wait indefinitely under contention.

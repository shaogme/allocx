# Stats wrapper baseline

Measured on 2026-12-03 with Rust 1.100.1, Linux x86_64 kernel 7.2.13-xanmod1, and an AMD Ryzen 9 7950X. The host exposed one NUMA node. No CPU affinity was set. This is one short local run and does not establish a general performance advantage.

Command:

```sh
cargo bench -p allocx-stats --bench stats -- --iterations=100000
```

The allocation case performs an allocation/release pair for a 64-byte, 16-byte-aligned request through either the bare system allocator or `Stats<SystemAllocator>`. Pair latency samples include `Instant` sampling. The Inspect cases reuse caller-owned node and counter buffers, clear them, construct `InspectOutput`, and capture one snapshot per iteration; the timings include those setup costs.

| Case | Buffer capacity (nodes/counters) | Throughput | Mean / p50 / p99 | Output |
| --- | ---: | ---: | ---: | --- |
| Direct allocation/release | — | 25.28 M pairs/s | 39 / 20 / 20 ns per pair | — |
| `Stats` allocation/release | — | 22.64 M pairs/s | 44 / 20 / 30 ns per pair | — |
| Direct Inspect | 2 / 10 | — | 5 ns per capture | 1 node, 0 counters, no truncation |
| `Stats` Inspect | 2 / 10 | — | 34 ns per capture | 2 nodes, 10 counters, no truncation |
| `Stats` Inspect with truncation | 1 / 1 | — | 21 ns per capture | 1 node, 1 counter, both buffers report truncation |

The measured allocation/release throughput was 10.4% lower with the wrapper in this run. Timer overhead is a substantial part of these short operations, and the p50 values are quantized at the timer's resolution. Inspect timings include buffer reset and output construction, so they are end-to-end caller-buffer costs rather than isolated `Stats::inspect` instruction costs. Repeat the run with pinned CPUs and more independent trials before drawing performance conclusions.

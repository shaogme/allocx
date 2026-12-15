# M4 ThreadCache and VM reclaim baseline

Measured on 2026-12-03 with Rust 1.100.1 on Linux x86_64, kernel 7.2.13-xanmod1, AMD Ryzen 9 7950X, 4 KiB pages. No CPU affinity was set. These short runs describe the current implementation on this host; they do not establish a general performance advantage.

## ThreadCache

Current benchmark and limitations: [retention, contention and retirement](thread-cache-retirement.md).

```sh
cargo bench -p allocx-cache --bench thread_cache --features managed-retire -- --variant=budget --trace=mixed --workers=8 --pairs=131072 --mode=time
```

### Historical remote queue (available at `48fbed3` only)

The old command and measurements below are preserved for comparison. That feature and queue no longer exist on this branch.

Command:

```sh
cargo bench -p allocx-cache --bench thread_cache --features remote-free -- --iterations=100000 --blocks=128 --producers=4
```

The local case allocates and releases one 48-byte, 16-byte-aligned request per iteration. The remote case first creates 128 live class blocks on the owner context, then releases them from four producer threads through a 32-slot remote queue. Its elapsed release interval includes worker creation and join. Per-operation latency includes timer sampling.

| Case | Throughput | p50 / p99 / p99.9 / max latency | Retained bytes | Cache or remote counts | Upstream activity |
| --- | ---: | ---: | ---: | --- | --- |
| System allocate/release | 20.26 M ops/s | 20 / 30 / 30 / 19,050 ns | unavailable | 100,000 operations | 100,000 allocations and releases; 4,800,000 bytes each direction |
| ThreadCache local | 16.00 M ops/s | 30 / 40 / 50 / 3,680 ns | 96 bytes before flush | 99,999 hits; 1 miss; 0 TLS fallback | 2 allocations, 0 releases during the measured loop; 712 requested bytes |
| ThreadCache remote release | 707,605 ops/s | 190 / 830 / 910 / 2,060 ns | 3,072 bytes queued before flush; 0 after | 32 enqueued and drained; 96 upstream fallbacks; 0 TLS fallback | 130 allocations and 128 releases; 13,688 allocated and 12,288 released bytes |

The local class storage request is 96 bytes. The remote run's 1,400 still-live upstream bytes are TLS state and owner descriptor metadata; the 128 client blocks were all released after fallback and queue drain. The queue filled to its configured capacity, so this run exercises both queued releases and same-upstream fallback. The worker-spawn cost dominates this small batch and should not be read as steady-state producer throughput.

## VM reservation and reclaim

Command:

```sh
cargo bench -p allocx-vm --bench vm_reclaim -- --reservation-mib=64 --extent-mib=16 --reclaim-mib=16 --trials=5
```

Each trial reserves 64 MiB, activates and touches a 16 MiB extent, returns its lease, decommits the 16 MiB free range, and explicitly closes the reservation. The VM source reports all 16 MiB decommitted and zero source-committed bytes remaining in each trial.

| Operation | Median | Range |
| --- | ---: | ---: |
| Reserve 64 MiB | 0.002 ms | 0.002–0.003 ms |
| Activate/commit 16 MiB | 2.468 ms | 2.381–2.698 ms |
| First-touch 16 MiB | 4.537 ms | 4.026–4.873 ms |
| Return extent lease | 900 ns | 830–1,250 ns |
| Decommit/discard 16 MiB | 3.540 ms | 3.227–3.741 ms |
| Close reservation | 0.009 ms | 0.006–0.009 ms |

On Linux the decommit operation uses `madvise(MADV_DONTNEED)`. The measured successful state transition means the source can reuse or report those pages as `ReservedFree`; it does not prove that the same physical bytes were returned to the OS. Re-run this benchmark on other targets and under memory pressure before comparing backend behavior.

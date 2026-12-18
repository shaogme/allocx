# Public synchronization wrappers

Run from the workspace root on a Linux host supported by `parking-mutex`.
Choose allowed logical CPUs on separate physical cores. Use one CPU and
`--threads 1` for the uncontended worker baseline. The coordinator is not
an additional measured worker.

```sh
out="$(mktemp -d)"
for variant in native profiled; do
  python3 scripts/bench.py run -p allocx-sync --bench sync_ops --part all \
    --variant "$variant" --size smoke --threads 2 --cpus 0,1 --out "$out/$variant"
  python3 scripts/bench.py verify --input "$out/$variant"
done
```

All 14 cases are **absolute**. FIFO handoff, ordinary lock scheduling, and
busy spinning have different semantics. Do not read these rows as paired
comparisons or as proof of fairness or wait-time bounds. Queue timing,
late arrivals and raw wait primitives belong to allocx-lock, not this target.

| Case ID (expand each brace) | One unit |
| --- | --- |
| `sync.{mutex,fair}.short.v1` | Lock shared data, increment count, add worker tag, drop guard |
| `sync.{mutex,fair}.long.v1` | Same, with 64 dependent, black-boxed additions under one guard |
| `sync.{mutex,fair}.try-free.v1` | Successful try, update, drop on a private padded lock per worker |
| `sync.{mutex,fair}.try-held.v1` | One failed try while the coordinator holds the shared guard |
| `sync.{alloc,fair-alloc,spin}.pair.v1` | Allocate 32 B, initialize, read and release (two wrapper calls) |
| `sync.{alloc,fair-alloc,spin}.grow.v1` | Allocate and initialize 4096 B, copy-grow to 8192 B, read and release (three calls) |

`mutex` and `fair` use Mutex and FairMutex on replaceable data. The allocator
cases use AllocMutex, FairAllocMutex and SpinLock with one shared HostSystem
endpoint, alignment 8. SpinLock has no public guard/try API. Growth uses the
inner default allocate-copy-release under **one** wrapper acquisition.
Byte initialization and final-byte consumption outside the lock are included;
these are end-to-end operations, not net costs of the lock.

`items` is per worker (smoke 256, small 4096, custom 1..65536, no full).
Workers (1..64) pin and rendezvous before their loops. Each batch starts
fresh, runs its repetitions back to back without resetting cumulative state,
and counts `items × workers × iterations` units. Elapsed time spans the
earliest worker loop start through the latest finish, not the sum of thread
times. Spawn, pin, join, guard setup for held tries and final checks are
excluded. Scheduling and cold thread-local allocator effects can still matter.
Use the controller's process timeout, never cancel a waiter individually.

Preflight checks payloads against a closed-form count and seed-derived tag
sum, including private states, failed tries and reacquisition after guard
drop. Allocator preflight independently scans the initialized prefix and
checks exact acquisition/return counts, including the replacement block.
The `native` variant (`parking-mutex`) also verifies the same unmetered
HostSystem path used for timing. No allocator ledger or event capture is
included in native samples.

`profiled` adds `inspect-ext` and runs the corresponding Profiled wrappers in
a separate metrics-only process, using the audited allocator for the two
allocator loads. Snapshots after join have index 0 for shared locks, or
the worker index for private locks. The held case includes one coordinator
lock call but no extra try. Contention, parks, wakes and spin hints depend on
the schedule; even a shared case need not observe contention. Both parking
algorithms report queue gate spin hints. A quiet gate reports zero. A
`.lower_bound` key gives a recorded minimum, not an exact event total.

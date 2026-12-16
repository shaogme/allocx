# ThreadCache: registered, fallback and retired contexts

Use the repository [CSV protocol](../../../docs/benchmarks/README.md). Choose
allowed distinct physical cores; the examples use 2 and 3. The host lock must
be shared by cooperating runs. No checked-in data, Git baseline, or historical
remote-free queue is involved.

```sh
out=$(mktemp -d)
python3 scripts/bench.py run -p allocx-cache --bench thread_cache --variant tls \
  --part local --cpu 2 --size smoke --out "$out/local"
python3 scripts/bench.py run -p allocx-cache --bench thread_cache --variant tls \
  --part workers --cpus 2,3 --threads 2 --size smoke --out "$out/workers"
python3 scripts/bench.py run -p allocx-cache --bench thread_cache --variant managed \
  --part workers --cpus 2,3 --threads 2 --size smoke --out "$out/managed"
for run in local workers managed; do python3 scripts/bench.py verify --input "$out/$run"; done
```

**Unit.** One pair is a successful allocation, one byte written and read, and
one release. Requests alternate between 48 and 192 bytes, alignment 16, with
seeded class phase and payload. `--items` is pairs per worker (1..65536;
smoke 64, small 4096). Idle, exit and handoff use one wave of at most 16
pairs per worker. The CSV records the actual **total**. Local requires one
CPU; workers require 2..16. No full sizing or latency claims.

| Case | Part | What is included |
| --- | --- | --- |
| `cache.hit` | local | Registration and prefill of both classes before the clock. Every request must hit. |
| `cache.cold` | local | Register, miss, return, explicitly retire each pair. The process key is already primed. |
| `cache.late` | local | Retire with one live block. Register a new generation and return the old block there; retire again. |
| `cache.bypass` | local | Unregistered, but using the same class normalization and upstream. |
| `cache.credit` | both | Flush before each burst of up to 12 outstanding requests; compare batch-8 tickets to one ticket. Neither refills. |
| `cache.refill` | both | Same bursts. Compare up to 7 extra blocks on each miss to no speculation, both batch-8. |
| `cache.foreign` | workers | Each registered worker sends the sole owner of its allocation around a ring and releases the previous worker's block. Includes capacity-one channel synchronization. All foreign returns must go directly upstream, not into another owner's cache. |
| `cache.registry-full` | workers | Metrics only. Worker 0 occupies the sole registration. Every other registration must return Full and every fallback request must still succeed. |
| `cache.idle` | workers | Metrics only. A manual epoch cannot drain idle owners. Resume, poll at most two blocks per step, explicitly retire. |
| `cache.exit` | workers | Metrics only. No explicit retirement; verify the ledger after normal native joins. This does not model cancellation or forced termination. |
| `cache.handoff` | workers, managed only | Metrics only. Reject idle but active owners as unproven; after explicit handoff and join, reap at most two blocks per claim on the first selected CPU. |

**Boundaries.** Measured wall time spans the first worker start to the last
worker finish, not a sum of worker times. Spawn, pinning, snapshots, startup
and teardown are excluded except for explicit lifecycle operations named
above. Timed callbacks do not run the audit ledger. Only the two burst cases
have a paired reference. Both arms use the same customer trace, System
upstream, hard limits, and reset policy. Registration tables have 16 slots
(except the saturation case), each owner up to 16 blocks or credits per class.
The instance limit is 98,304 B; class limits are 24,576 / 73,728 B.

**Accounting.** Verification and metrics independently replay the trace and
match each normalized System base to its original request within one domain.
Paused snapshots separate retained backing (including headers) from empty
credits. These observations are not RSS or peak bytes. The joined snapshot
requires zero charges and zero live upstream allocations. Counters are
per-trajectory deltas; divide registration failures by successes plus failures,
not by the number of allocations. Budget refusals count admission attempts,
not failed customer requests. Unexpected registration or customer allocation
failures invalidate the run. Metrics are not measurements of the timed run.

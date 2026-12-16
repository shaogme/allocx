# Sharding: fixed backing, different routing

Use [the repository runner](../../../../docs/benchmarks/README.md). Example
for two allowed, distinct physical CPUs (replace 0 and 1 if necessary):

```sh
out=$(mktemp -d)
for variant in native owner-table; do
  python3 scripts/bench.py run -p allocx-shard --bench sharding \
    --variant "$variant" --part all --threads 2 --cpus 0,1 --size smoke \
    --out "$out/$variant"
  python3 scripts/bench.py verify --input "$out/$variant"
done
python3 scripts/bench.py run -p allocx-shard --bench sharding \
  --variant capacity --part all --cpu 0 --size smoke --out "$out/capacity"
python3 scripts/bench.py verify --input "$out/capacity"
```

All paths split the **same 512 KiB payload budget**: eight 64 KiB roots,
16 B minimum Buddy block, aligned disjoint buffers. Slab uses 4 KiB Buddy
allocations. Engine handles, directories and harness allocations do not
consume that budget. This is neither an RSS cap nor an identical metadata
budget. No paths use a remote free queue.

## Timing

* `native` (pools), 35 cases. For Buddy and Slab24 each of `uniform`,
  `hot`, `skew`, `rotate`, `half`, `ring`, `concentrated` compares a mutex
  per window to two different references: `global` (one engine and mutex)
  and `serial` (same windows, one outer mutex). Only the second holds
  partitioning fixed. `spin` and `fair` compare a different lock per window
  to a mutex per window under uniform placement. Also covers Slab16/64 vs
  global and Buddy resize vs serial.
* `owner-table` (+owner-table), four cases. Compare the experimental
  directory to the same mutex-per-shard windows on uniform and ring traces.
  The directory has 16 buckets with 384 slots **each** to bound even the
  worst-case collision of live packets. It is not an equal-metadata control.
  Small bucket refusal is tested separately.
* Pick `--param shards=1|4|8` (default 8). `--part all` requires 2–16
  workers and 4 or 8 shards. `--part local` omits handoffs (23 native,
  2 directory), accepts 1–16 workers and all three shard counts. At one
  shard placement patterns collapse; do not count them as independent
  evidence. Workers pin and check the runner-selected CPU before starting.
  Smoke/small run 32/512 batches per worker per trajectory;
  `--items 1..65536` overrides this count. No full gate.
* The seed rotates home and payload. Uniform means worker ID modulo
  shard count, not necessarily equal traffic to all shards. Hot uses one
  home, skew sends one batch per ten to other homes, rotate switches every
  eight local batches. Half/ring move 4/8 or 8/8 unique blocks to the next
  thread; concentrated moves 8/8 but all workers use the same home.
  Cross-worker need not mean cross-shard. Transfers include the bounded
  channel cost, not isolated release latency. A worker receives the
  predecessor's original pointers and requests, never reconstructed
  addresses. Verify checks tags, alignment and issuer ranges before
  release. No placement hint is passed to release.
* One unit is allocate, touch and release (including any handoff),
  **except** resize: one batch of eight such pairs plus one 16→65 B
  resize requesting the next lane and preserving one byte. Buddy sizes
  are 16/17/31/32/48/64/65/256, alignment 16. Slab size/alignment
  pairs are 16/16, 24/16 and 64/64.
* Fresh fixture per callback; prime one batch per configured lane and
  free it before timing. Repeats are contiguous: a first growth under
  contention is included. Measure first worker start through last finish,
  including payload checksumming but excluding pinning, barrier, joins,
  checksum validation, live-count check and trim. No per-operation clocks,
  diagnostic events, pressure wrappers or timing claims about the former
  upstream-gate, cold-start or sampled-latency experiments.

## Capacity and refusal

`capacity` (+owner-table, inspect-ext) uses a distinct instrumented binary
and one pinned thread. Smoke and small use the same fixed fill-to-refusal
geometry; no custom dimensions. Fifteen cases each have independent
`space` and `failure` replays. One unit is a client allocation request,
including the final refusal; endpoint attempts are a different count.

* Buddy uses 64 B requests, Slab24 uses a 32 B stride (127 slots/page).
  Compare global, eight serial or independent hot partitions, even
  placement, and hot ring probing with two/eight attempts. A spare page
  descriptor per Slab lets physical exhaustion reach the retry policy.
  The tight directory control instead hits metadata exhaustion first
  and must not retry. Collision fills one 16-record owner bucket; the
  seventeenth endpoint success must roll back, not probe. Returned input
  count is zero: allocation takes a copyable request, not an owned item.
* Index on `slot.*` is the actual endpoint. Check attempts against each
  accepted pointer's physical offset, ring order and final error history;
  retried means incoming extra attempts, not rejected client calls.
  Compare the observed live prefix before/after refusal, read back every
  payload, then thin to roughly a tenth, release all, trim and drop.
  A separate reconstruction tries other homes to test stranded capacity
  without warming the original trace.
* Engine-retained bytes (roots for Buddy, pages for Slab), logical live
  requests, and backing leases overlap. Never sum them. Trimming Slab
  returns pages to Buddy, not necessarily to the bank. Verify zero bank
  leases only after fixture drop. The reported instrumented handle and
  directory size includes adapter fields, not static counters, buffers,
  or process-wide overhead.

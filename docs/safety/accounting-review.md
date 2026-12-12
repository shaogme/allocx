# Concurrent accounting: invariants and evidence

Applies to the opt-in ShardedQuota and AtomicStats roots, their borrowed lanes
and the quota_lane adapter. See [Core contracts](core-allocation-contracts.md),
[budget proof](../rfcs/RFC-0004-composition.md#105-shardedquota) and
[observation proof](../rfcs/RFC-0005-advanced.md#104-atomicstats).

| Contract | Review |
| --- | --- |
| C1–C2 | No new request or layout is synthesized by a wrapper. Successful pointers and their alignment, validity and provenance come from the unchanged inner operation. |
| C3, C5 | A lane borrows one root; choosing an index does not select a different storage owner. No exposed accessor can bypass a layer. Transferring the unique owner still requires the same root, the exact current request and no outstanding accesses. Equal configurations, addresses or worker numbers do not establish interchangeability. |
| C4 | The complete byte/block debit precedes the first inner call. Uncommitted debits return directly to the global pool on error or permitted allocation unwind. Moving idle credit never invokes user code. Accounting after inner success has no fallible resource acquisition or callback. An internal arithmetic failure quarantines credit; it cannot turn a completed inner success into a fake error. |
| C6 | Forward release once, then credit or subtract. The lookup index has already been checked, all bookkeeping is inline, no logging or callback occurs, and a suspended reader never holds a lock needed by a writer. This does not ensure progress of the inner allocator. |
| C7, C11 | Neither the ledger nor the observer reads payloads or stores addresses. No pointer is reconstructed from a number. The test-only cross-thread carrier moves the unique owner once. |
| C8 | Forward the whole simultaneous mapping and both requests exactly once. A growth reservation is only the positive byte difference; failure drops it and leaves the old block unchanged. Shrink is credited only on success. The explicit allocate-copy-release helper still uses its receiver twice and may need extra quota. In-place capability requires that of the inner allocator. |
| C9 | Only an exclusively borrowed root offers conditional Trim. It forwards zero targets and partial failure reports. Reclaiming idle credit does not trim storage or change ownership. |
| C10 | Send/Sync derive from fields, with no unsafe override. Writers register their initiating lane before any cross-lane changes. All ledger, observation and statistics data are atomic. Validated reads alone may be interpreted as one-node results. An outer stats layer and an inner quota are *not* a single snapshot transaction. |

## Tests and limits

- `cargo test -p allocx-observe -p allocx-quota -p allocx-stats -p allocx --features quota-stats-lanes` covers the production interfaces. The small-state test uses 2/3 lanes, byte limits 0–8, block limits 0–3, three watermark choices, all ordered lane pairs, requests and replacements 1–9, and a second concurrent owner in the serial reference. It is not exhaustive over unbounded histories.
- Loom 0.7.3 replaces the atomics of the actual observer, ledger and shared peak in their respective unit-test builds. Twelve tests use at most three participating threads, one/two lanes, preemption bound 2 and Loom's default 1,000-branch bound. Cases include competing sweeps, repeated balances, incomplete or rolled-back debits, delayed credit, a scripted conservative refusal, disabled probes, writer/reader overlap, reader exclusion, partial marker retirement and peak races. These are separate bounded models, **not** exhaustive exploration of the nested allocators.
- Host integration uses scoped workers with a shared system allocator. It pauses inner allocation/release, checks that Inspect still emits unknown values and descends, transfers initialized data across workers, and validates sampled live totals under pressure. Static initialization exercises the const constructors. The stats arithmetic tests cover opposite residues near machine wrap, repeated four-bit projections, saturation versus reaching MAX, and non-simultaneous local peaks.
- `sh scripts/check-compile-fail.sh` rejects escaping lanes, lane Trim and accidental Sync. `sh scripts/check-dependencies.sh` checks independent feature gates, legacy selection, no-pointer-atomic fallback and normal dependencies. `sh scripts/check-no-alloc-link.sh` builds a no_std executable that instantiates both wrappers, then inspects linked symbols.
- Miri integration commands (the large serial sweep is run natively):
  `cargo +nightly miri test -p allocx-quota --features sharded --test sharded`,
  `cargo +nightly miri test -p allocx-stats --features atomic --test atomic`,
  `cargo +nightly miri test -p allocx --features quota-stats-lanes --test accounting`.
  Miri is not a proof of atomic ordering or liveness.

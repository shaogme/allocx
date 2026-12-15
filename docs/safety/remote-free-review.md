# Remote-free review (historical, `48fbed3`)

> The queue, feature and descriptor described here have been removed. This is not a safety review of current ThreadCache. See [RFC 0005](../rfcs/RFC-0005-advanced.md) for the replacement.

This review covers the fixed-slot queue and its `ThreadCache` integration in
`allocx-cache/src/thread_cache/remote.rs` and `thread_cache.rs`. It records two separate reviews:
the raw-pointer and `UnsafeCell` boundaries, and the concurrent state machine. The proof depends on
the Core `Release` precondition that callers return a live block with its exact original request.

## Unsafe review

### Owner descriptor allocation and lifetime

- `OwnerDescriptor::try_allocate` requests `Layout::new::<OwnerDescriptor<R>>()`, casts only the
  successful allocation returned for that exact request, and writes the descriptor before
  publishing its address in a block header. The descriptor is never moved after publication.
- The initial reference belongs to the TLS owner. A live client block acquires one more reference
  before its owner pointer is written. That block reference remains held while the pointer is read,
  while a producer attempts admission, and while an upstream fallback release runs.
- A queue record carries the same live block reference. Drain either transfers the block into the
  owner's local cache or releases it upstream before decrementing the reference. Only the thread
  observing the final `fetch_sub` value of one drops and releases the descriptor.
- Producer admission itself does not replace the block reference. The block reference keeps the
  descriptor alive even when a producer arrives after close and is rejected by the gate.

### Header and slot pointer boundaries

- The exact client request selects a class before the payload pointer is moved back by that class's
  checked, immutable prefix. The class storage request supplies header alignment and bounds.
- Before interpreting the owner field, header validation checks its complementary address word
  and a class/owner-derived signature. Any mismatch quarantines the block without dereferencing
  the owner pointer.
- A valid header's owner pointer is trusted only while that block's counted owner reference is
  live. Slot records contain a base pointer and class index, not an intrusive link into client
  memory. Drain uses the recorded index to select the exact normalized upstream request.
- A remote record with an out-of-range class index is removed from its slot and quarantined. Since
  no exact upstream layout can be reconstructed, drain retires the descriptor reference but does
  not release the block using a guessed request.
- `RemoteSlot::record` is accessed only after winning `Empty -> Writing` or `Ready -> Reading`.
  `RemoteRecord` is `Copy`, so reading it leaves no destructor or duplicate ownership obligation.
- Header validation failure now quarantines the block by leaving it allocated. Releasing it would
  trust metadata whose owner reference and state cannot be established. This deliberately prefers
  a leak of that damaged block over a possible double release or use-after-free.

### Unsafe implementation review result

The `UnsafeCell` access and raw-pointer dereferences have a local ownership source and exact
allocation request. `RemoteSlot` is `Sync` because its atomic state grants exclusive writer/reader
access and release/acquire transitions publish the record. `OwnerDescriptor` is `Sync` because its
gate/reference fields are atomic and every slot follows that protocol. `ThreadCacheLocal` is `Send`
because the TLS in-use guard serializes its non-`Sync` state, and the descriptor itself remains
stable and shared through its reference count.

No unresolved unsafe finding remains in the reviewed Linux implementation. This review does not
replace Miri coverage or real TLS-destructor integration on Android and Windows.

## Concurrent state-machine review

### Slot transitions and linearization

| State change | Actor | Ordering | Effect |
| --- | --- | --- | --- |
| `Empty -> Writing` | producer | successful `AcqRel` CAS | Exclusive slot reservation |
| `Writing -> Ready` | same producer | `Release` store | Publishes record; enqueue linearizes |
| `Ready -> Reading` | owner consumer | successful `Acquire` CAS | Claims one published record |
| `Reading -> Empty` | consumer | `Release` store | Makes the completed or quarantined slot reusable |

Each producer scans a fixed `R` slots once. A failed scan returns ownership to the caller for
same-domain upstream release. The owner TLS context is the sole consumer; `LocalKey`'s in-use
guard also prevents concurrent drains of that context. The queue uses no pointer-linked nodes, so
there is no detached-node ABA/reclamation window.

### Close gate and owner references

The gate's high bit is `CLOSED`; remaining bits count admitted producers. A successful producer
CAS increments the count. `close` linearizes at `fetch_or(CLOSED, AcqRel)`, so each racing producer
is ordered before close (admitted and included in the drain wait) or after close (rejected before
touching a slot). Close waits with `Acquire` loads until the count reaches zero. An admitted
producer publishes `Ready` before its permit decrements the count, so the terminal drain cannot
miss a publication. Rejected producers retain their client block reference until fallback release
completes.

References are acquired before a client can observe a non-null owner pointer. The TLS reference
remains until close, drain, and local cache release complete. Every client block contributes one
reference; queue publication transfers, but does not create or destroy, that reference. Consequently
late releases keep a closed descriptor alive, and the final release can reclaim it exactly once.

### Concurrent state-machine review result

The Loom model runs two producers against one closer and checks admission, slot publication, final
drain, fallback accounting, and reference retirement under a three-preemption bound. It mirrors the
production transition and ordering sequence with Loom atomics; the native implementation is
separately exercised by the deterministic `close_waits_for_admitted_producer_and_rejects_late_producer`
unit test, which holds an admitted permit until the closed bit is visible, then proves a late enqueue
is rejected and the admitted record remains drainable. Integration tests cover multiple producers,
queue-full fallback, owner exit with a live client block, and release racing owner close. The bounded
model is not an exhaustive proof for every scheduler interleaving or target atomic implementation.

## Remaining platform checks

The Linux x86_64 test runner validates the pthread cleanup path. Android and Windows still require
their own TLS destructor integration runs, as stated in RFC 0005. A target's pointer-atomic cfg is
necessary but does not by itself prove the target's atomics are lock-free.

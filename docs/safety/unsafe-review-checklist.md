# Unsafe review checklist

Use this checklist for every unsafe implementation change. Keep the related API rustdoc and
invariant identifiers accurate.

- Does the operation preserve the complete allocation domain and exact current request (including after same-address resize)?
- Can a shared alias, public lock guard, callback, or exposed inner endpoint invalidate live storage or replace its release path?
- For [domain transfers](../rfcs/RFC-0008-allocation-domain.md), are the *actual* handles checked under exclusive owner borrows, without inferring identity from clones, raw addresses, shared upstreams or user callbacks?
- Are all node bounds, layouts and lengths checked before link traversal, with no fallible work after the first mutation? Does only the recipient retain the transferred nodes?
- Does a raw block guard release once, and does ownership transfer consume the guard?
- Does raw storage account for every initialized value before moving or releasing its block?
- Are ZST logical values, zero capacity, over-alignment, capacity overflow, and allocation failure covered?
- If a user destructor panics, does documentation say that remaining initialized values may leak?
- Are pointer source, bounds, alignment, provenance, and checked arithmetic justified?
- Does each `ResizeRange` cover a complete initialized object representation, including opaque padding, and are all source and destination ranges pairwise disjoint?
- Does a fast resize preserve ranges as a simultaneous mapping, including same-address overlap cases, and keep the old owner intact on every error?
- Does a wrapper route both old release and new allocation through the correct wrapper boundary without retrying a final resize error?
- Which bytes are initialized, and what exact range may be exposed as a reference?
- Is ownership exclusive at every mutation and release, with no live aliases?
- What happens during partial initialization, panic/unwind, and cleanup?
- Does every returned error preserve live objects and input ownership as documented?
- Can release or trim allocate, unwind, call user code, or invalidate another live block?
- Are synchronization, reentrancy, lock ordering, and cross-thread use explicit?
- For the LIFO `RawMutex`, are tagged-pointer provenance, head insertion/removal, barging behavior, waiter pinning, the four-state armed/wake protocol, both armed-versus-notify orderings, and asynchronous cancellation behavior proven?
- For the FIFO `FifoRawMutex`, are queue-gate ownership, head/tail and tail-link updates, enqueue order, direct handoff, waiter pointer provenance and pinning, the four-state armed/wake protocol, both armed-versus-notify orderings, and asynchronous cancellation behavior proven?
- Does Inspect append only initialized records, keep parent indices within the emitted prefix, and report node/counter truncation independently?
- Are each node's counters local to its allocation boundary, with no implied ancestor/descendant sum or full-tree atomic snapshot?
- Do wrapper resize and trim paths preserve exact upstream request, owner, rollback, and partial-progress semantics?
- For [concurrent accounting](accounting-review.md), do all lanes borrow one domain and hold one indivisible byte/block reservation across the entire inner operation, including rollback?
- Can any incomplete transfer, concurrent writer, overflow or speculative mixed sample be reported as an exact result? Can a suspended reader prevent release?
- Do tests cover valid boundary cases without invoking undefined behavior?
- Do the rustdoc, shared invariants, and `SAFETY:` comments describe the same contract?

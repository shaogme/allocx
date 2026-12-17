# Core allocation contracts

These are the shared safety invariants for `allocx-core`. The **Safety** section
on each unsafe trait defines the implementer's obligations; the one on each
unsafe method defines the caller's obligations. Safe consumers rely on both.

## Stable invariant identifiers

| ID | Invariant |
| --- | --- |
| <a id="C1"></a>C1 | Each byte request has a valid `Layout` of nonzero size. Check size, alignment, padding, offsets and capacity arithmetic before doing pointer arithmetic. |
| <a id="C2"></a>C2 | Successful allocation yields a non-null, correctly aligned pointer with valid provenance. The entire requested range remains writable for the lifetime of the block. |
| <a id="C3"></a>C3 | Each live block has one owner. Distinct live allocations in the same domain must not overlap. |
| <a id="C4"></a>C4 | Failed allocation or resize preserves all previously live blocks and leaves no new live block without an owner. |
| <a id="C5"></a>C5 | Release and resize require the same stable allocation domain, the exact current request, unique ownership, and no live references or concurrent accesses to the block. Safe operations through shared aliases must preserve the complete endpoint. |
| <a id="C6"></a>C6 | Release a live block only once. Release must not unwind, allocate memory or invalidate any other live block. |
| <a id="C7"></a>C7 | Do not read uninitialized bytes or expose them as initialized values. References must obey Rust's aliasing and lifetime rules. |
| <a id="C8"></a>C8 | A successful resize preserves all caller-specified ranges as a simultaneous mapping. Failure leaves the old allocation, pointer, request, contents and ownership unchanged. |
| <a id="C9"></a>C9 | Trim may reclaim only storage containing no live allocation. All live blocks must remain valid. |
| <a id="C10"></a>C10 | Synchronization must prevent data races and uphold C1–C9 under every supported concurrent interleaving. |
| <a id="C11"></a>C11 | Derive pointers from valid source pointers. Computing an integer address does not create a dereferenceable pointer. |

## Tracking a block across resize and transfer

Keep the pointer and exact [`AllocRequest`] from the most recent successful
allocation or resize. For example, if a 64-byte block grows to 96 bytes at the
same address, release it with the **96-byte request**, including its alignment.
If the resize fails, the 64-byte record still applies. Neither backend rounding
nor spare physical capacity grants access beyond the request.

The domain includes routing, accounting, caching and synchronization. Moving
a handle must preserve its live blocks. A lock that lets a shared caller
replace the allocator through a guard cannot safely forward [`Release`].
Sharing an upstream allocator, a configuration, a clone, a vtable, a budget
or an error namespace does not establish domain identity.

[`Domain`] anchors the complete endpoint. [`prove_same_domain`] compares live,
nonzero-sized identity stamps through sealed [`DomainMember`] handles, including
references and `dyn DomainMember`. Two anchors around the same endpoint remain
distinct. [`SameDomain`] proves endpoint compatibility for the handles checked,
not that a particular block is live or uniquely owned.

To transfer a block, exclusively borrow both owners and check their actual
handles. Preserve the pointer with its provenance, the current request,
initialization and type invariants. Commit without unwinding. The recipient
continues to borrow the anchor and alone takes responsibility for subsequent
resize or release. Neither an address nor a proof permits access after release.
Forgetting an owner is not release and cannot justify a reset.

## Moving initialized values

[`Allocate`] provides storage, not initialized values. [`Zeroed`] writes zero to
every requested byte, but zero need not be a valid representation of a given
Rust type.

For [`Release::try_resize`], describe the complete representation of each value
to keep with [`ResizeRange`], including padding as opaque bytes. Each destination
must be contiguous, aligned and valid for its value. The caller remains
responsible for unmapped values. [`validate_resize_ranges`] checks arithmetic,
bounds (even for empty ranges) and pairwise disjointness within each of the
source and destination sets. It does not prove ownership, initialization,
alignment or complete transfer and cannot authorize pointer access.

The default helper checks the mappings, allocates a disjoint replacement
through the same endpoint, copies the ranges, then releases the old block.
An override must behave as if it read **all** sources before writing any
destination, even when a same-address resize puts a destination over a source.
[`InPlaceResize`] instead preserves the initialized prefix at the original
address with the original provenance. A newly grown tail is uninitialized.

## Separating storage from its contents

* [`BlockGuard`] releases its block once on drop while armed. Inspecting its
  pointer or request transfers nothing. [`BlockGuard::into_raw_parts`] consumes
  the guard and passes the release obligation to the recipient.
* [`RawBuffer`] owns the allocator handle and backing block. It neither tracks
  nor drops elements. Its raw pointers alone grant no access. At zero capacity
  it needs no block; for a zero-sized type its logical capacity is `usize::MAX`
  without a byte allocation. Recoverable construction failure returns the
  original handle. A failed capacity change preserves the pointer, request,
  capacity and values.
* When changing buffer capacity, identify **all** live values as one prefix
  or circular range. Own them uniquely, leave no live value outside that
  range and do not access the storage during the move. A circular move checks
  the head and maps up to two source spans into the logical prefix. Requesting
  the same capacity does not linearize the buffer.
* [`typed::OwnedPrefix`] owns both the buffer and its live prefix. Write
  before publishing each value; count zero-sized values individually. A
  full reserved push returns the input unchanged. Consumption transfers
  the block and values to [`typed::Remainder`]; [`typed::Tail`] borrows
  storage and only takes the detached values. Retire before destruction;
  a panicking destructor is not retried and remaining values may leak.

## Failures, reclamation and observation

[`AllocError`] summarizes failures in fixed space. The first and final causes,
category flags, count and truncation bit are diagnostics, not a retry policy.
Check all categories before retrying: a final `Exhausted` can mask an earlier
non-retryable cause. Backend codes carry a namespace, not a stable OS or
cross-version ABI. `WouldBlock` requires no allocation-state changes.
`CorruptState` never authorizes unchecked pointer operations. A domain may
isolate suspect storage but must still honor release of valid live blocks.

Logical release need not return physical memory to the OS. [`Trim`] reports
what reached the next source, possibly less than the target. A zero target
does nothing. On failure, [`TrimError::completed`] records partial progress.

[`Inspect`] writes a component tree into caller-provided buffers without
allocation. Each node is coherent. Different nodes may reflect different
instants unless one lock covers the traversal. Parent indices must refer to
earlier nodes in the same output. Node and counter buffers truncate
independently; the emitted node prefix must retain valid parent links.
[`MemoryStats`] reports exact values, or `None` if unavailable. An unknown
value is not zero. Report saturation at `usize::MAX` with the saturation flag,
never by wrapping or changing allocation behavior. Ancestors and descendants
can describe the same storage; do not sum them as independent costs.
Optional diagnostics do not confer ownership or authorize reclamation.

## Opt-in authority beyond the request

Ordinary blocks do not gain a new right. The separate experimental
[`grant::GrantEndpoint`] capability applies C1–C11 to a complete live
record: original pointer with provenance, exact current request, accessible
byte count, and the issuing endpoint including wrappers. It must supply
exclusive storage through that count, even under maintenance or shared
aliases. Return the full record by the **same protocol**, even when the
accessible count equals the request size. Never infer it from the address.

[`grant::GrantedBlock`] lends only uninitialized bytes. [`typed::PrefixImpl`]
tracks live values independently of capacity. An authorized move accepts
sources within the old accessible bytes, but each destination must fit
the new **requested** bytes before any optional excess is known. Successful
renewal invalidates the old receipt even at the same address. Errors and
pre-commit unwind preserve the old record, all its bytes and all charges.
Release and the post-commit path must not unwind. No ordinary endpoint
may be upgraded without its own proof of these obligations.

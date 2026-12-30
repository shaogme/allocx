# Core allocation contracts

These are the shared safety invariants for `allocx-core`. The **Safety** section
on each unsafe trait defines the implementer's obligations; the one on each
unsafe method defines the caller's obligations. Safe consumers rely on both.
This is the breaking AX-1005 implementation candidate, not a statement of
formal ratification. Migrate endpoints and clients as a single unit.

## Stable invariant identifiers

| ID | Invariant |
| --- | --- |
| <a id="C1"></a>C1 | Each byte request has a valid `Layout` of nonzero size. Check size, alignment, padding, offsets and capacity arithmetic before doing pointer arithmetic. A valid goal bounds optional access from the request size through isize::MAX. |
| <a id="C2"></a>C2 | Successful allocation yields a non-null, correctly aligned pointer with valid provenance. The entire authorized range, including any excess, remains writable for the lifetime of the block. |
| <a id="C3"></a>C3 | Each live block has one owner. Authorized ranges of distinct live allocations in the same domain must not overlap. |
| <a id="C4"></a>C4 | Failed allocation or resize preserves all previously live blocks, preserves their authority and committed charges, and leaves no new live block without an owner. |
| <a id="C5"></a>C5 | Release and resize require the same stable allocation domain, the unique current live record including the exact request, exclusive ownership, and no live references or concurrent accesses to the block. Safe operations through shared aliases must preserve the complete endpoint. |
| <a id="C6"></a>C6 | Consume a live record only once on release. Release must not unwind, allocate memory or invalidate any other live block. |
| <a id="C7"></a>C7 | Capacity is not initialization. Do not read uninitialized bytes or expose them as initialized values. References must obey Rust's aliasing and lifetime rules. |
| <a id="C8"></a>C8 | A successful resize preserves all caller-specified ranges as a simultaneous mapping from the **old grant** into the **new exact request**. Every success renews the record; reborrow from it even if the address is unchanged. Failure or precommit unwind leaves the old allocation, pointer, request, grant, contents, ownership and committed charges unchanged. |
| <a id="C9"></a>C9 | Trim may reclaim only storage containing no live allocation. Every authorized byte of every live block must remain valid. |
| <a id="C10"></a>C10 | Synchronization must prevent data races and uphold C1–C9 under every supported concurrent interleaving. |
| <a id="C11"></a>C11 | Derive pointers from valid source pointers. A length cannot expand provenance. Computing an integer address does not create a dereferenceable pointer. |

## Tracking a block across resize and transfer

Keep the unique [`LiveBlock`] with its exact [`AllocRequest`] from the most recent successful
allocation or resize. For example, if a 64-byte block grows to 96 bytes at the
same address, release it with the **96-byte request**, including its alignment.
If the resize fails, the 64-byte record still applies. Neither backend rounding
nor spare physical capacity alone grants access beyond the request.

The domain includes routing, accounting, caching and synchronization. Moving
a handle must preserve its live blocks. A lock that lets a shared caller
replace the allocator through a guard cannot safely forward [`Release`].
Sharing an upstream allocator, a configuration, a clone, a vtable, a budget
or an error namespace does not establish domain identity.

[`Domain`] anchors the complete endpoint. [`prove_same_domain`] compares live,
nonzero-sized identity stamps through sealed [`DomainMember`] handles, including
references and `dyn DomainMember`. A [`TaggedDomainRef`] borrows the same
endpoint as its original handle and stores no tag value. Roles do not enter
the comparison or affect issuance or retirement. Two anchors around the same endpoint remain
distinct. [`SameDomain`] proves endpoint compatibility for the handles checked,
not that a particular block is live or uniquely owned.

To transfer a block, exclusively borrow both owners and check their actual
handles. Move the current record, preserving provenance, exact request, authority,
initialization and type invariants. Commit without unwinding. The recipient
continues to borrow the anchor and alone takes responsibility for subsequent
resize or release. Neither an address nor a proof permits access after release.
Forgetting an owner is not release and cannot justify a reset.

## Moving initialized values

[`Allocate::try_allocate`] provides storage, not initialized values.
[`Allocate::try_allocate_zeroed`] initializes every byte of the **actual
grant**, including authorized excess. Its default writes only that prefix;
the receipt authorizes no other byte. Never clear neighbouring live data or
allocator metadata with the receipt. Zero bytes need not be a valid Rust value.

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
  nor drops elements. A single [`LiveSlot`] holds its current record; acquisition and release use
  the slot entries, including their by-value fallback. Its raw pointers alone grant no access. At zero capacity
  it needs no block; for a zero-sized type its logical capacity is `usize::MAX`
  without a byte allocation. Recoverable construction failure returns the
  original handle. A failed capacity change preserves the pointer, request,
  capacity and values.
* When changing buffer capacity, identify **all** live values as one prefix
  or circular range. Own them uniquely, leave no live value outside that
  range and do not access the storage during the move. A circular move checks
  the head and maps up to two source spans into the logical prefix. An ordinary sufficient
  reserve does not linearize the buffer. Explicit circular remapping must move a nonidentity
  range even when the requested layout did not change.
* [`typed::OwnedValue`] owns one initialized value. Its exact storage
  token uses the type’s fixed layout as its witness. If initialization or
  destruction unwinds, the storage field retires the original token.
* [`typed::Prefix`] owns both the buffer and its live prefix. Write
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

[`Allocate::try_allocate`] accepts an [`AllocGoal`]. The normal input is
[`AllocRequest::exact`]. With [`AllocRequest::with_ceiling`], an endpoint
may authorize extra storage but may always issue just the minimum. The
excess counts as neither a second layout nor initialized data. An owner
may access only the authorized prefix. Never reconstruct a ticket from a
pointer, class size, or current address lookup.

[`OwnedBlock`] lends possibly uninitialized bytes. [`typed::Prefix`]
tracks live values independently of capacity. A move accepts sources within
the old accessible bytes; every destination must fit the new **requested**
bytes before excess is known. Even when the address does not change, derive
new views from the renewed record. Release consumes the current record and
the issuing domain routes by its exact request, never the ceiling.

[`typed::ReservePolicy`] separates minimum layout selection from permission for extra bytes.
Ordinary Vec growth accepts excess; [`ExactOnly`] restricts a complete issuing endpoint without
modifying a record at release. Converting an existing typed owner into that wrapper consumes both
the exact record (or vacant storage) and the *actual* handle; an extended owner is returned intact.
This special conversion does not imply general cross-domain compatibility.

```
use allocx_core::{AllocError, AllocRequest, Release};

fn replace(a: &dyn Release, old: AllocRequest, new: AllocRequest)
    -> Result<(), AllocError>
{
    let mut block = a.try_allocate(old.exact())?;
    // SAFETY: Unique record, same complete domain, no initialized values
    // or outstanding borrows. Even on refusal, release the current record.
    unsafe {
        let result = a.try_resize(&mut block, new.exact(), &[]);
        a.release(block);
        result
    }
}
```

Exact-only storage can be encoded losslessly as [`ExactStorage`]. Holding an
[`ExactBase`] without a layout requires an independent, immutable witness.
Restore that **same** layout and base before returning the live record.
A cached or tagged token cannot simultaneously be another live owner's
release authority. Existing pools, registries and handles from an earlier
protocol must drain before migration; there is no in-place ABI conversion.

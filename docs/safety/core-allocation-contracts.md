# Core allocation contracts

This document records the shared safety model for `allocx-core`. The API rustdoc remains the
authoritative contract for each method. An allocator implementation is trusted unsafe code: safe
consumers are sound only when every implementation it uses fulfills its obligations.

## Stable invariant identifiers

| ID | Invariant |
| --- | --- |
| C1 | Every request has a valid `Layout` and non-zero size. Check size, alignment, padding, offsets, and capacities before pointer arithmetic. |
| C2 | A successful allocation returns a non-null, aligned, provenance-valid pointer covering every requested byte for its full live interval. |
| C3 | Distinct live allocations in one domain do not overlap, and a live block has one owner. |
| C4 | Allocation and resize failure preserve prior live blocks and do not leave a new live block ownerless. |
| C5 | Release and resize use the same stable allocation domain and exact current request, with unique ownership and no live references or access. |
| C6 | A live block is released once. Release does not unwind, allocate, or invalidate another live block. |
| C7 | Uninitialized bytes are not read or exposed as initialized values; references obey Rust aliasing and lifetime rules. |
| C8 | Successful resize preserves every caller-described byte range as a simultaneous mapping; failed resize leaves the old allocation, request, contents, and owner intact. |
| C9 | Trim reclaims only storage without live allocations and preserves all live blocks. |
| C10 | Synchronization prevents data races, and every supported concurrent interleaving preserves C1–C9. |
| C11 | Pointers derive from valid source pointers. Integer address calculations do not create dereferenceable pointers. |

## Applying the invariants

`AllocRequest` prevents zero-sized layouts from crossing the byte-allocation boundary. Its
`Layout` still needs checked arithmetic when combined with element counts, headers, alignment
padding, or capacities.

`Zeroed::try_allocate_zeroed` initializes every requested byte before returning. A zeroed byte
range does not make an arbitrary Rust type valid to read.

An `Allocate` implementation owns the postconditions of successful pointers and the failure
atomicity of `Err`. A `Release` caller supplies the exact request and proves unique ownership;
implementations preserve their allocation-domain identity through wrappers and handle moves.
Logical release does not imply returning physical pages to the operating system.

C5 includes endpoint stability across **all** safe operations through shared aliases.
A mutable guard that can replace an allocator is incompatible with forwarding allocation
traits on that lock. A common upstream, equal configuration, a clone, matching vtables,
or an error-code namespace is not a domain proof. `Domain` anchors the final policy
stack. Only its sealed borrowed handles (including references and `dyn DomainMember`)
can establish `SameDomain` using a live, nonzero-sized stamp. Two separately constructed
anchors are deliberately distinct even over the same endpoint.

Owner transfer must check the actual destination and source handles while exclusively
borrowing both owners. Preserve the unique provenance-carrying pointer, complete current
request, initialization and per-type invariants. Commit without unwinding. The receiving
owner continues to borrow the anchor and alone releases or resizes the block. Success
of resize establishes a **new** current request even at the original address. Neither
proof nor address can authorize access after logical release. Forgetting a handle or
container is not release and cannot justify reset.

`Release::try_resize` accepts explicit `ResizeRange` mappings for initialized values. The default
helper validates checked endpoints, request bounds, and pairwise source/destination non-overlap,
then allocates a disjoint replacement through the same wrapper, copies the ranges, and releases the
old block. A fast override must preserve the same mappings as if all sources were read before any
destination was written; same-address implementations must account for physical source/destination
overlap. The old owner remains live until a successful result, and every error leaves it intact.
`validate_resize_ranges` is the safe arithmetic check shared with optimized paths. Empty ranges
still need valid offsets. It does not authorize any pointer access or establish full, initialized,
properly aligned value mappings. An in-place capability additionally keeps the address and
provenance unchanged and retains only a prefix. A trim implementation may return fewer bytes than
requested, but never reclaims storage containing a live allocation.

`Inspect` writes a caller-buffered component tree without allocation. Each node reports one
component's coherent snapshot; separate nodes may be sampled at different instants unless a
single outer lock covers the entire traversal. Parent indices refer only to earlier nodes in the
same output. Node and extension-counter buffers truncate independently, and any emitted node
prefix retains valid parent links. Each value is exact or unavailable (`None`); unknown is never
reported as zero. Core does not sum ancestors and descendants, which may observe the same storage.
Saturated counters report `usize::MAX` and set the saturation flag rather than wrapping or
affecting allocator behavior.

## Raw storage ownership

`BlockGuard` owns one allocation from one allocator instance together with its exact request. Its
armed destructor releases that block once. Reading its pointer or request does not transfer
ownership; `into_raw_parts` consumes the guard and transfers both values to a new owner.

`RawBuffer<T, A>` owns the backing block and allocator handle, but does not track initialized
elements or run `T::drop`. Its safe pointer accessors do not authorize dereferencing the pointers
or constructing references. A zero-capacity buffer owns no block, while zero-sized `T` has logical
capacity `usize::MAX` and never requests a byte allocation. Failed construction that recovers the
allocator returns the original handle; failed capacity changes preserve the old pointer, exact
request, capacity, and caller-described values.

Unsafe capacity changes require the caller to describe every initialized value in the old storage
as one complete prefix or circular range. Each value's complete object representation, including
padding, must map contiguously to an aligned destination; padding is copied as opaque bytes, not
read as initialized `u8`. Source and destination ranges must each be pairwise disjoint. Values must
be uniquely owned, no other slot may contain a live value, and the caller must not access storage
during the move. The circular variant validates `head` and maps up to two source ranges into the
logical prefix when capacity changes; requesting the current capacity is a no-op and does not
linearize it. These conditions support C1–C7 and C10–C11; allocate-before-commit preserves C4 on
failure, and the exact saved request enforces C5–C6.

`InitGuard<T>` owns only the initialized prefix in caller-provided slots. The caller must provide
aligned, live, writable, exclusively accessible storage for the full capacity. At zero capacity,
no slot is accessed and no backing allocation is required. For ZSTs, the pointer remains non-null
and aligned while each push creates a distinct logical value. Capacity failure returns the input
value unchanged. `disarm` transfers the prefix to another owner. During cleanup the count is
decremented before calling `T::drop`; if a destructor panics, that element is not retried and the
remaining values may leak because the guard does not resume cleanup.

## Error and cleanup behavior

`AllocError` is a fixed-size summary, not a promise that retrying will succeed. Its final `kind`,
category flags, first/final causes, failure count, and truncation bit are diagnostic only; they do
not change failure atomicity or define a retry policy. A wrapper that retries an aggregated error
must inspect every category flag so a final `Exhausted` cannot hide an earlier non-retryable cause.
Backend codes retain an explicit namespace, but the domain value is not an OS ABI or a stable
cross-version code contract. `WouldBlock` is valid only before allocation state changes.
`CorruptState` must not trigger unchecked pointer operations; an implementation may poison a domain
and isolate storage it cannot safely recover. Release still handles valid live blocks without
unwinding or invalidating other blocks.

These rules are safety review guidance, not executable proof. Testkit fixtures exercise valid
requests and failure atomicity without invoking unsafe methods with invalid pointers or layouts.

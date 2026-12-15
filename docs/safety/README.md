# allocx safety documentation

The public unsafe contracts for allocator capabilities and raw ownership helpers are documented on
the `allocx_core` API and summarized in
[`core-allocation-contracts.md`](core-allocation-contracts.md). Every unsafe change must use the
review questions in [`unsafe-review-checklist.md`](unsafe-review-checklist.md).

The current static registration, budget and retirement invariants are in
[RFC 0005 §§7–9](../rfcs/RFC-0005-advanced.md#74-静态绑定只传引用不分配每线程外壳).
The [remote queue review](remote-free-review.md) applies only to the historical implementation at `48fbed3`.

The Core API is defined by [`RFC-0001-core.md`](../rfcs/RFC-0001-core.md), which refines the wider
architecture in [`RFC-0000-allocx.md`](../rfcs/RFC-0000-allocx.md). Collection range migration is
described in [`RFC-0003-collections.md`](../rfcs/RFC-0003-collections.md). These documents
support review; they are not a formal proof of an unsafe implementation.

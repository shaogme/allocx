# allocx-hasher

A `no_std` set of separately selectable table builders and byte/batch operations. This crate
does not implement a table, allocate storage, replace Rust's `core::hash` traits, or silently
select an entropy source. Using a builder never enables a Swiss probe feature. Algorithms for
trusted inputs are not security primitives; use `std::collections::hash_map::RandomState`
when handling untrusted keys in a normal std program.

```rust
use core::hash::BuildHasher;
use allocx_hasher::{FoldBuild, Sip24Build, Xxh3Bytes};
let builder = FoldBuild::with_seed(7);
assert_eq!(builder.hash_one("row"), builder.clone().hash_one("row"));
let keyed = Sip24Build::try_from_source(|buf| {
    // Example only. Real applications must supply genuine secret entropy.
    buf.fill(0x41);
    Ok::<usize, ()>(buf.len())
}).unwrap();
let _ = keyed.hash_one(("prefix", 7u64));
assert_eq!(Xxh3Bytes::new(0).hash_bytes(&[]), 0x2d06800538d394c2);
```

* **Short trusted keys**: `FoldBuild` (foldhash 0.2 fast); `Fx2Build` is an explicit 64-bit
  alternative for integer keys. The host's `usize` behavior is not an on-disk format.
* **Explicit keying**: `Sip13Build/Sip24Build::with_key`, or `try_from_source`. On supported
  operating systems the opt-in `os-seed` feature supplies `try_from_os`. Errors, including a
  short reported fill, fail construction. A source reporting 16 bytes is responsible for their
  entropy; this API cannot verify randomness. No automatic fixed key, clock, address, heap or
  platform-source fallback. Cloning keeps the key; no builder or stream API exports that key.
* **One-shot bytes**: `Xxh3Bytes::new(seed)` uses the xxHash 0.8.3 seeded XXH3-64 output,
  not Rust's `Hash` framing. Long messages have separate portable/SSE2/AVX2/AVX512F paths;
  short messages never execute a wide leaf. `bind` never promotes a wide backend without
  workload evidence; `bind_tuned` can specify two optional length thresholds.
* **Independent keys**: `Fx2Batch::hash_u64s` checks source and destination lengths before
  any write. Its results equal applying the same `Fx2Build` separately. It does not take a
  hash of a slice or route around a table's builder.
* **aHash**: optional `ahash` exposes an always-software builder and, on supported x86-64
  with `simd`, an AES-XMM builder which can be constructed only with a qualified token.
  The portable profile fixes the upstream little-endian folded multiply; AES fixes the
  upstream x86-64 SSE2+AES profile (no SSSE3 shuffle), even in a +SSSE3 consumer binary.
  Clones keep their route. Separate output identities must not be interchanged in a live table.
* `simd` consumes the existing read-only `allocx-simd` process capability publication.
  It grants no CPU permission by itself. On unqualified hosts the build floor remains valid;
  eligibility is not a performance claim. The `bench-swiss-simd` flag affects only local
  development benchmarks and must not be enabled by applications.
* Source attribution for XXH3 and aHash is included alongside this README. The table crates
  have no production dependency on this crate. No serialized or persistent table hash promise
  is made except the separately documented versioned byte digest.

See the [workspace status](../../docs/status/allocx-hasher.md) and
[bench protocol](../../docs/benchmarks/README.md).

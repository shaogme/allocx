# allocx-simd

Portable integer lanes and checked, whole-slice SIMD operations. This crate
is `no_std`, has no production dependencies and needs neither global allocation
nor mandatory CPU detection.

```rust
use allocx_simd::{Engine, Policy, U8x16};

let mask = U8x16::from_array([7;16]).eq_mask(U8x16::splat(7));
assert_eq!(mask.bits(), 0xffff);
let engine = Engine::current().restrict(Policy::NoAvx512);
assert_eq!(engine.find_byte(b"xx.z", b'.'), Some(2));
assert_eq!(engine.count_byte(b"xx.z", b'x'), 2);
```

* `Engine::scalar()` uses ordinary portable Rust (the optimizer may vectorize).
  `Engine::for_build()` uses the compilation target. The default always works
  on every CPU capable of executing **the binary itself**.
* `runtime-dispatch` permits **explicit** process initialization with `Engine::initialize_for_process`
  on supported x86-64 hosts. Detection only qualifies implementations, not
  their speed. Until initialization completes, `Engine::current()` takes the
  build path. Existing handles never change.
* Default slice operations use the narrow build baseline or portable code.
  Explicit candidates (`Engine::with_candidates`) and checked bindings let you
  evaluate wider kernels without changing global policy. No register types
  are part of the public ABI. Neither equality nor search is constant-time.
* The first lane is the least significant mask bit. All indices and lengths
  count elements of the input. Only initialized, in-bounds elements are read.

## Choosing a kernel

```rust
use allocx_simd::{Backend, Engine, Operation};

let engine = Engine::current();
let data = [10; 65];
let plan = engine.with_candidates().explain(Operation::FindByte, data.len());
assert_eq!(plan.tail, data.len() % plan.width);
if let Ok(find) = engine.bind_find(Backend::Avx2) {
    assert_eq!(find.run(&data, 10), Some(0));
}
```

Binding checks both the implementation and its qualification. A missing binding
returns `Unavailable`; an eligible binding uses portable code for inputs shorter
than its width and any remainder. AVX-512F supplies dword search, BW additionally
supplies byte search, count and equality. XOR currently uses at most AVX2 on x86.
Little-endian AArch64 uses NEON when enabled at compile time. Other targets
always have the portable path. The fixed-size `Block16` never probes.

A host opting into `runtime-dispatch` on x86-64 Linux (GNU/musl) or Windows
(GNU/MSVC) must establish the safety requirements of `Engine::initialize_for_process`
**for the process lifetime** before calling the unsafe initializer. If CPUID may
trap or the program can migrate to a weaker CPU, do not call it. One successful
publication per linked copy covers all future `current()` handles. Qualification
does not reset on fork. A build compiled globally for a newer CPU cannot be
made portable by changing a dispatch policy.

The published crate needs no other allocx package. In the workspace, only the
development-only benchmark harness uses a path dependency; the benchmark is
excluded from the archive. Use `cargo package -p allocx-simd` rather than copying
this directory with inherited workspace keys.

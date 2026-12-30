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
* With `runtime-dispatch`, `Engine::initialize_auto()` safely tries once and
  may return the build baseline. `Engine::current()` and
  `Engine::initialization_status()` only read, never start a provider.
  A deliberately qualified host can instead use
  `unsafe Engine::initialize_on_qualified_host(HostProbe::…)` **before** the
  first automatic attempt. Existing handles never change.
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
than its width and any remainder. AVX-512F supplies dword search
and XOR; BW additionally supplies byte search, count and equality.
Little-endian AArch64 uses NEON when enabled at compile time. Other targets
always have the portable path. The fixed-size `Block16` never probes. Its
`BACKEND` is a build constant. In `match1`, `match2` and `match3`, bit `i` is set
**if and only if** byte `i` equals the corresponding needle. There are no false
positives; clients may rely on this when identifying initialized storage.

`width` is a group size, not a promise about speed. An automatic `threshold`
is measured in input elements and is at least one group for a hardware kernel.
`None` means that implementation is not promoted. The portable fallback
has threshold zero. `Selection::skipped` records the first higher-priority
qualified choice bypassed (too short, unpromoted, or below threshold).
The automatic defaults still use the baseline SSE2 or little-endian NEON
kernel at one group. Experimental multi-block variants are opt-in:
`with_candidates()` tries the widest eligible implementation that fits, and
binding on that snapshot also selects its trial implementation at the baseline
width. An explicit binding uses the group size, not the automatic threshold.
Even equal backend names can therefore describe different kernels.

`restrict` intersects permissions on a copy. `ScalarOnly` leaves portable
Rust; `NoAvx512` excludes both F and BW. Neither setting revokes prior
bindings, affects other handles or changes fixed blocks. They restrict the
dispatcher, not compiler auto-vectorization or other libraries.

## Binding external kernels

Use `Capabilities::current()` to read a snapshot without initiating a probe,
or `Capabilities::initialize_auto()` to attempt the ordinary safe initializer.
These read the **same** publication as `Engine`. A leaf outside this crate must
check the complete `KernelClass` that its compiler-generated code needs, not
deduce it from a vector width or an operation's `Backend`. `Avx512FAndDq` and
`Avx512FAndBw` are independent. `AesXmm` only covers x86 AES/SSE2;
`ArmAes` is separate and requires little-endian AArch64 AES/NEON at build time.
Win32 restricted leaves add **no** consumer Rust ISA above the build floor.
There is no public way to supply raw feature bits. Copy/restrict a snapshot
before binding; choose input thresholds separately and keep a portable path.
Neither `ScalarOnly` nor `NoAvx512` overrides the compiler's deployment floor.

## Initialization and platform scope

| Target | Safe automatic result beyond `for_build()` | Explicit qualified host |
| --- | --- | --- |
| Native desktop Windows AMD64 (pc, empty target ABI, GNU or MSVC) | AVX2 restricted integer kernels when PF_AVX/PF_AVX2 and enabled XMM/YMM apply. F can add u32 search and XOR only on PF_AVX512F plus the full XState mask and pre-optional-XState desktop Windows 10 builds 19041–19045. Missing APIs, emulation, unknown ZMM scope and missing features only narrow the plan. No automatic BW. | `LocalCpuid` can qualify the existing Rust kernels, including genuine BW, under the full lifetime contract. |
| GNU/Linux x86-64 LP64 (unknown vendor, empty target ABI) | Build baseline. A glibc loader snapshot describes its startup CPU/configuration, not all CPUs the process could ever run on. | `LocalCpuid`, or the public glibc active snapshot with a dedicated dynamic glibc 2.33+ build. |
| Linux musl x86-64 LP64 (unknown vendor, empty target ABI) | Build baseline. No constructor or automatic syscall. | `LocalCpuid` first requires exactly 1 from raw Linux `ARCH_GET_CPUID`. Nonreturning filters cannot be treated as errno. |
| AArch64, ARM, Android, other targets or Miri | Build only: little-endian AArch64 can use compile-time NEON; where compiled, static x86 SSE2 remains available. No ARM32 NEON kernel or Android CPUID probing. | No provider for these targets. |

Runtime providers require little-endian x86-64, 64-bit pointers, 32-bit
atomics, and the reviewed vendor and ABI above. UWP, Win7-specific,
Windows gnullvm, Linux x32, and other Linux vendor targets remain
build-only; the feature does not pull in the OS probe dependency there.
Aliases with identical reviewed Rust target cfgs (such as the GNU/Linux
OpenEmbedded target) have the same module availability, not independent
native-runtime verification.

The AVX2/F Win32 leaves use a restricted instruction set, not the inherited
Rust AVX2/AVX512F target-feature closure. They do not assume POPCNT, FMA, F16C,
VL, DQ, or BW. `NoAvx512` preserves the qualified narrow Win32 leaves when
dropping restricted F. A host needing BW must prove and bind the actual BW
operation; the F bit never suffices. Neither safe initializer changes affinity
or enables optional XState. A matching static target is a separate deployment
contract.

**Migration from 0.3:** replace `initialize_for_process()` with
`initialize_auto()` when only safe automatic initialization is desired;
inspect its outcome or use `.engine()` for the narrow fallback. If the
application is already accountable for the probe and the lifetime CPU/OS
requirements, call `initialize_on_qualified_host(HostProbe::LocalCpuid)` before
the first Swiss Map/Set constructor (when Hash's existing `simd` is enabled).
On a generic GNU target there is no hard glibc 2.33 import. For a deliberately
newer **dynamic** GNU deployment, build with
`RUSTFLAGS="--cfg allocx_glibc_2_33"` (and the existing `runtime-dispatch`
feature). Apply this cfg consistently to **both** allocx-simd and its
allocx-sys dependency, then explicitly select `HostProbe::GlibcSnapshot`.
The reader is unavailable unless both artifacts opted in. That build can
depend on `GLIBC_2.33`; do not ship it as the old-glibc or no-CRT binary.
The adapter reads only public active/present data, not an instruction
or an environment variable. The host still owns the cross-CPU guarantee.

The first attempt seals a single cache per linked instance (not per type or
table). Readers use the build baseline during a probe or after failure. A late
host request gets `AlreadySealed`; use `current()` to read the existing plan.
Busy readers and reentrant initializers never wait. No automatic musl
`.init_array` hook is installed, and no API repairs SIGILL/SIGSYS. Ready,
build-only, and failed seals survive fork; a child inheriting an in-progress
probe without its publisher can remain busy until exec. This is not a general
promise of async-signal safety. A build compiled globally for a newer CPU
cannot be made portable by changing a dispatch policy.

Without `runtime-dispatch` (including the static fixed-width leaf), there
are no normal dependencies. On a reviewed runtime target only,
`runtime-dispatch` selects `allocx-sys/cpu`, an allocation-free OS and
instruction observation leaf. Miri can resolve the dependency but builds
neither its native CPU module nor the runtime provider. The development-only
benchmark harness is excluded from the archive. Use
`cargo package -p allocx-simd` rather than copying the member directory.

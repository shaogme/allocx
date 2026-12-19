//! LP64 Linux-only boundary fixture. The library itself has no FFI dependency.
#![cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    target_pointer_width = "64",
    not(miri)
))]

use std::{
    ffi::c_void,
    hash::BuildHasher,
    io::Error,
    mem::size_of,
    ptr::{NonNull, null_mut},
    slice::{from_raw_parts, from_raw_parts_mut},
};

use allocx_hasher::{BatchError, Fx2Backend, Fx2Batch, Fx2Build};
use rustc_hash::FxSeededState;

#[cfg(feature = "simd")]
use allocx_simd::{Capabilities, Engine, HostProbe, KernelClass};
#[cfg(feature = "simd")]
use std::env;

const READ: i32 = 1;
const WRITE: i32 = 2;
const PRIVATE_ANONYMOUS: i32 = 0x22;
const SENTINEL: u64 = 0x63ba_e516_39ef_556a;

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
    -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn getpagesize() -> i32;
}

struct Pages {
    mapping: NonNull<u8>,
    page: usize,
    writable: bool,
}

impl Pages {
    fn new() -> Self {
        // SAFETY: LP64 Linux getpagesize needs no arguments or thread state.
        let page = usize::try_from(unsafe { getpagesize() }).expect("positive page size");
        assert!(page.is_power_of_two() && page >= 2048);
        // SAFETY: Empty private mapping with null address hint; valid fd/off for MAP_ANONYMOUS.
        let base = unsafe { mmap(null_mut(), 3 * page, 0, PRIVATE_ANONYMOUS, -1, 0) };
        assert_ne!(base.addr(), usize::MAX, "{}", Error::last_os_error());
        let mut pages = Self {
            mapping: NonNull::new(base.cast()).expect("non-null mapping"),
            page,
            writable: false,
        };
        pages.set_flags(READ | WRITE);
        pages
    }

    fn middle(&self) -> *mut c_void {
        // SAFETY: The pointer remains inside this live three-page mapping.
        unsafe { self.mapping.as_ptr().add(self.page).cast() }
    }

    fn set_flags(&mut self, flags: i32) {
        // SAFETY: The page-aligned middle lies within our unique mapping.
        // Calls occur outside all data borrows; both end pages remain inaccessible.
        assert_eq!(unsafe { mprotect(self.middle(), self.page, flags) }, 0);
        self.writable = flags & WRITE != 0;
    }

    fn words(&self) -> &[u64] {
        // SAFETY: Anonymous memory started as zero, a valid u64; all later
        // initialization writes u64. The middle is readable and aligned,
        // and its borrow ends before a protection change or unmap.
        unsafe { from_raw_parts(self.middle().cast(), self.page / size_of::<u64>()) }
    }

    fn words_mut(&mut self) -> &mut [u64] {
        assert!(self.writable);
        // SAFETY: Only called for read/write middle pages. As above these are
        // initialized words. Exclusive borrow prevents aliasing mutable views.
        unsafe { from_raw_parts_mut(self.middle().cast(), self.page / size_of::<u64>()) }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: Unmap the returned address and length after all borrows end.
        unsafe { munmap(self.mapping.as_ptr().cast(), 3 * self.page) };
    }
}

#[cfg(feature = "simd")]
fn capabilities() -> Capabilities {
    // Opt-in only. A normal CI job can use the build floor; a qualified
    // homogeneous host can require actual AVX2 and F+DQ use by supplying
    // this marker after verifying Linux and host execution-state assumptions.
    if env::var_os("ALLOCX_HASHER_FX2_TEST_HOST")
        .as_deref()
        .is_some_and(|v| v == "avx2,dq")
    {
        // SAFETY: The opt-in harness is responsible for the same explicit
        // lifetime contract as any qualified host, including every CPU the
        // test can use, OS state, and legal CPUID. Do not set it on unknown VMs.
        unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) }
            .expect("explicitly qualified test host");
        let caps = Capabilities::current();
        assert!(caps.supports(KernelClass::Avx2));
        assert!(caps.supports(KernelClass::Avx512FAndDq));
        return caps;
    }
    Capabilities::initialize_auto()
}

#[test]
fn batch_reads_neither_input_guard_and_writes_neither_output_guard() {
    let mut mapping = Pages::new();
    let mut output = Pages::new();
    for (i, word) in mapping.words_mut().iter_mut().enumerate() {
        *word = (i as u64).wrapping_mul(0x9182_abb3_dd87_6095) ^ u64::MAX;
    }
    mapping.set_flags(READ);
    let data = mapping.words();
    #[cfg(feature = "simd")]
    let caps = capabilities();

    for seed in [0, 0xffc3_488e_0592_d1a1] {
        let builder = Fx2Build::with_seed(seed);
        let reference = FxSeededState::with_seed(seed as usize);
        let portable = Fx2Batch::new(&builder);
        #[cfg(not(feature = "simd"))]
        let handles = [(Fx2Backend::Scalar, portable)];
        #[cfg(feature = "simd")]
        let handles = [
            (Fx2Backend::Scalar, Some(portable)),
            (
                Fx2Backend::Avx2,
                Fx2Batch::bind_backend(&builder, caps, Fx2Backend::Avx2, 0),
            ),
            (
                Fx2Backend::Avx512FAndDq,
                Fx2Batch::bind_backend(&builder, caps, Fx2Backend::Avx512FAndDq, 0),
            ),
        ]
        .into_iter()
        .filter_map(|(isa, batch)| batch.map(|batch| (isa, batch)));

        for (isa, batch) in handles {
            let mut vector_seen = false;
            for len in (0..=25).chain([31, 32, 33, 127, 128, 129, data.len() - 1, data.len()]) {
                let last = data.len() - len;
                for input in [&data[..len], &data[last..]] {
                    for start in [0, last] {
                        let words = output.words_mut();
                        words.fill(SENTINEL);
                        let end = start + len;
                        let expected = input.iter().map(|val| reference.hash_one(val));
                        batch
                            .hash_u64s(input, &mut words[start..end])
                            .expect("equal lengths");
                        vector_seen |= batch.backend_for(len) == isa;
                        assert!(
                            words[start..end].iter().copied().eq(expected),
                            "{isa:?} at {len}/{start}"
                        );
                        assert!(
                            words[..start]
                                .iter()
                                .chain(&words[end..])
                                .all(|v| *v == SENTINEL)
                        );
                    }
                }
            }
            assert!(vector_seen, "{isa:?} did not run a full-vector case");
            let end = data.len();
            // Too-large input must return before the first write, with no tail store at the guard.
            let words = output.words_mut();
            words.fill(SENTINEL);
            assert_eq!(
                batch.hash_u64s(&data[end - 17..], &mut words[end - 16..]),
                Err(BatchError {
                    input: 17,
                    output: 16
                }),
            );
            assert!(words.iter().all(|v| *v == SENTINEL));
        }
    }
}

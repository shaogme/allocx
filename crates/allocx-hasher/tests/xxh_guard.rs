//! Exercise both accessible ends against PROT_NONE pages, without an FFI
//! dependency in the published library. x86_64 Linux ABI constants only.
#![cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64",
    not(miri)
))]

use allocx_hasher::Xxh3Bytes;
use std::{
    ffi::c_void,
    io::Error,
    ptr::{NonNull, null_mut},
    slice,
};

#[cfg(feature = "simd")]
use {allocx_hasher::Xxh3Backend, allocx_simd::Capabilities};

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
    -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn getpagesize() -> i32;
}

struct Mapping {
    base: NonNull<u8>,
    len: usize,
    page: usize,
}

impl Mapping {
    fn guarded() -> Self {
        // SAFETY: no pointers or preconditions for this platform query.
        let page = usize::try_from(unsafe { getpagesize() }).expect("page size");
        let len = page * 4;
        // SAFETY: private anonymous four-page mapping with no requested address.
        let p = unsafe { mmap(null_mut(), len, 0, 0x22, -1, 0) };
        assert_ne!(p as isize, -1, "{}", Error::last_os_error());
        let base = NonNull::new(p.cast::<u8>()).expect("non-null mapping address");
        let mapping = Self { base, len, page };
        // SAFETY: the two middle pages are an exclusively owned aligned range of this mapping.
        let middle = unsafe { base.as_ptr().add(page) };
        assert_eq!(unsafe { mprotect(middle.cast(), page * 2, 3) }, 0);
        for i in 0..(page * 2) {
            // SAFETY: the entire middle range is writable; no overlapping borrow.
            unsafe { middle.add(i).write((i.wrapping_mul(197) ^ (i >> 6)) as u8) };
        }
        // SAFETY: same exclusively owned aligned range, initialized and now read-only.
        assert_eq!(unsafe { mprotect(middle.cast(), page * 2, 1) }, 0);
        mapping
    }

    fn data(&self) -> &[u8] {
        // SAFETY: initialized read-only range, bounded by this borrow of the owning mapping.
        unsafe { slice::from_raw_parts(self.base.as_ptr().add(self.page), 2 * self.page) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: original entire mapping; data borrows end before this destructor.
        unsafe { munmap(self.base.as_ptr().cast(), self.len) };
    }
}

#[test]
fn all_long_kernels_respect_both_slice_boundaries() {
    let mapping = Mapping::guarded();
    let bytes = mapping.data();
    for seed in [0, 0xffe4_8321_0011_2367] {
        let portable = Xxh3Bytes::new(seed);
        #[cfg(not(feature = "simd"))]
        let handles = [Some(portable)];
        #[cfg(feature = "simd")]
        let handles = {
            let caps = Capabilities::initialize_auto();
            [
                Xxh3Backend::Portable,
                Xxh3Backend::Sse2,
                Xxh3Backend::Avx2,
                Xxh3Backend::Avx512F,
            ]
            .map(|route| Xxh3Bytes::bind_backend(seed, caps, route))
        };
        for len in (0..=520).chain([
            1023,
            1024,
            1025,
            2047,
            2048,
            2049,
            bytes.len() - 1,
            bytes.len(),
        ]) {
            for input in [&bytes[..len], &bytes[bytes.len() - len..]] {
                let owned = input.to_vec();
                let expected = portable.hash_bytes(&owned);
                for h in handles.iter().flatten() {
                    assert_eq!(
                        h.hash_bytes(input),
                        expected,
                        "{len}, {:?}",
                        h.backend_for(len)
                    );
                }
            }
        }
    }
}

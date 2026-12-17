#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    target_pointer_width = "64",
    not(miri)
))]

use std::{ptr::null_mut, slice::from_raw_parts_mut};

use allocx_simd::{Backend, Block16, Engine, InitError, Needles3};

unsafe extern "C" {
    fn getpagesize() -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

struct Pages {
    base: *mut u8,
    page: usize,
}

impl Pages {
    fn new() -> Self {
        // SAFETY: Linux LP64, anonymous private mapping, initially inaccessible.
        let page = unsafe { getpagesize() } as usize;
        assert!(page >= 4096 && page.is_power_of_two());
        // SAFETY: PROT_NONE, MAP_PRIVATE|MAP_ANONYMOUS, non-fixed address.
        let base = unsafe { mmap(null_mut(), 3 * page, 0, 0x22, -1, 0) };
        assert_ne!(base.addr(), usize::MAX);
        assert!(!base.is_null());
        let pages = Self { base, page };
        // SAFETY: Exactly the middle page of a successful mapping, RW.
        assert_eq!(unsafe { mprotect(base.add(page), page, 3) }, 0);
        pages
    }

    fn start(&self, len: usize, end: bool) -> *mut u8 {
        assert!(len <= self.page);
        // SAFETY: Inside these three pages; for a zero-length slice the
        // pointer can equal the end of the middle page.
        unsafe {
            self.base
                .add(if end { 2 * self.page - len } else { self.page })
        }
    }

    fn bytes(&mut self, n: usize, end: bool) -> &mut [u8] {
        // SAFETY: The initialized anonymous mapping has an exclusively
        // borrowed middle page. The slice never escapes the borrow.
        unsafe { from_raw_parts_mut(self.start(n, end), n) }
    }

    fn words(&mut self, n: usize, end: bool) -> &mut [u32] {
        // SAFETY: Both boundaries are page-aligned; the offset is a whole
        // number of u32s. All prior contents are valid u32 bit patterns.
        unsafe { from_raw_parts_mut(self.start(n.checked_mul(4).expect("len"), end).cast(), n) }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: Last owner of this mapping; no views can outlive it.
        assert_eq!(unsafe { munmap(self.base, self.page * 3) }, 0);
    }
}

#[test]
fn full_blocks_and_short_tails_touch_no_neighbor_page() {
    // SAFETY: Our native and emulated test hosts expose homogeneous CPU
    // capabilities, with CPUID/XGETBV enabled where the probe requires them.
    let e = match unsafe { Engine::initialize_for_process() } {
        Ok(e) => e,
        Err(InitError::Unavailable) => Engine::for_build(),
        Err(e) => panic!("{e:?}"),
    };
    let mut left = Pages::new();
    let mut right = Pages::new();
    for end in [true, false] {
        for n in 0..=129 {
            let a = left.bytes(n, end);
            let b = right.bytes(n, !end);
            a.fill(0x80);
            b.fill(0x80);
            if n == 16 {
                assert_eq!(
                    Block16::match3(
                        (&*a).try_into().expect("block"),
                        Needles3([0x80, 0xc0, 0xff])
                    )
                    .0[0]
                        .bits(),
                    u16::MAX
                );
            }
            for backend in [
                Backend::Scalar,
                Backend::Sse2,
                Backend::Avx2,
                Backend::Avx512Bw,
                Backend::Neon,
            ] {
                if let Ok(find) = e.bind_find(backend) {
                    assert_eq!(find.run(a, 0xff), None);
                    assert_eq!(e.bind_count(backend).expect("count").run(a, 0x80), n);
                    assert!(e.bind_equal(backend).expect("equal").run(a, b));
                }
                if let Ok(xor) = e.bind_xor(backend) {
                    xor.run(a, b).expect("xor");
                    assert!(a.iter().all(|v| *v == 0));
                    xor.run(a, b).expect("restore");
                }
            }
            let words = left.words(n, end);
            words.fill(1);
            for backend in [
                Backend::Scalar,
                Backend::Sse2,
                Backend::Avx2,
                Backend::Avx512F,
                Backend::Neon,
            ] {
                if let Ok(find) = e.bind_find_u32(backend) {
                    assert_eq!(find.run(words, 0), None);
                }
            }
        }
    }
}

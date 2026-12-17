#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    target_pointer_width = "64",
    not(miri)
))]

use std::{env, process::Command, ptr::null_mut, slice::from_raw_parts_mut};

use allocx_simd::{
    Backend, Block16, Engine, HostProbe, InitError, LengthMismatch, Needles3, Operation,
};

unsafe extern "C" {
    fn getpagesize() -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

struct Pages {
    base: *mut u8,
    page: usize,
    span: usize,
    mapped: usize,
}

impl Pages {
    fn new(max_bytes: usize) -> Self {
        // SAFETY: Linux LP64, anonymous private mapping, initially inaccessible.
        let page = unsafe { getpagesize() } as usize;
        assert!(page >= 4096 && page.is_power_of_two());
        let span = max_bytes
            .checked_next_multiple_of(page)
            .expect("rounded mapping");
        let mapped = page
            .checked_mul(2)
            .and_then(|n| n.checked_add(span))
            .expect("guards");
        assert!(mapped <= isize::MAX as usize);
        // SAFETY: PROT_NONE, MAP_PRIVATE|MAP_ANONYMOUS, non-fixed address.
        let base = unsafe { mmap(null_mut(), mapped, 0, 0x22, -1, 0) };
        assert_ne!(base.addr(), usize::MAX);
        assert!(!base.is_null());
        let pages = Self {
            base,
            page,
            span,
            mapped,
        };
        // SAFETY: Exactly the accessible page range of a successful mapping, RW.
        assert_eq!(unsafe { mprotect(base.add(page), span, 3) }, 0);
        pages
    }

    fn start(&self, len: usize, end: bool) -> *mut u8 {
        assert!(len <= self.span);
        // SAFETY: Inside this mapping; for a zero-length slice the
        // pointer can equal the end of the middle page.
        unsafe {
            self.base.add(if end {
                self.page + self.span - len
            } else {
                self.page
            })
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
        assert_eq!(unsafe { munmap(self.base, self.mapped) }, 0);
    }
}

const CHILD: &str = "ALLOCX_GUARD_CHILD";
const BACKENDS: [Backend; 6] = [
    Backend::Scalar,
    Backend::Sse2,
    Backend::Avx2,
    Backend::Avx512F,
    Backend::Avx512Bw,
    Backend::Neon,
];
const LONG: usize = 4 * 510 * 64 + 1;

fn exercise(backend: Backend) {
    // SAFETY: Test deployments guarantee stable homogeneous CPU/OS state.
    let e = match unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) } {
        Ok(e) => e,
        Err(InitError::Unavailable | InitError::BuildOnly(_)) => Engine::for_build(),
        Err(e) => panic!("{e:?}"),
    };
    let mut left = Pages::new(LONG);
    let mut right = Pages::new(LONG);
    for engine in [e, e.with_candidates()] {
        let find = engine.bind_find(backend);
        let count = engine.bind_count(backend);
        let equal = engine.bind_equal(backend);
        let xor = engine.bind_xor(backend);
        let words = engine.bind_find_u32(backend);
        if find.is_err() && count.is_err() && equal.is_err() && xor.is_err() && words.is_err() {
            continue;
        }
        for end in [true, false] {
            for other in [true, false] {
                let mode = engine.explain(Operation::FindByte, 0).mode;
                for n in (0..=257).chain([511, 512, 513, 1023, 1024, 1025, 4095, 4096, 4097]) {
                    eprintln!("{backend:?} {mode:?} n={n} left_end={end} right_end={other}");
                    let a = left.bytes(n, end);
                    let b = right.bytes(n, other);
                    a.fill(0x80);
                    b.fill(0x80);
                    if n == 16 {
                        let bytes = (&*a).try_into().expect("one complete group");
                        assert_eq!(Block16::match1(bytes, 0x80).bits(), u16::MAX);
                        assert_eq!(Block16::match2(bytes, [0xff, 0x80])[1].bits(), u16::MAX);
                        assert_eq!(
                            Block16::match3(bytes, Needles3([0x80, 0xc0, 0xff])).0[0].bits(),
                            u16::MAX
                        );
                    }
                    if let Ok(f) = find {
                        assert_eq!(f.run(a, 0xff), None);
                        if n != 0 {
                            a[n - 1] = 0xff;
                            assert_eq!(f.run(a, 0xff), Some(n - 1));
                            a[n - 1] = 0x80;
                        }
                    }
                    if let Ok(c) = count {
                        assert_eq!(c.run(a, 0x80), n);
                    }
                    if let Ok(eq) = equal {
                        assert!(eq.run(a, b));
                        if n != 0 {
                            b[n - 1] = 0xff;
                            assert!(!eq.run(a, b));
                            b[n - 1] = 0x80;
                        }
                    }
                    if let Ok(f) = xor {
                        if n != 0 {
                            assert_eq!(f.run(a, &b[..n - 1]), Err(LengthMismatch));
                            assert!(a.iter().all(|v| *v == 0x80));
                        }
                        f.run(a, b).expect("xor");
                        assert!(a.iter().all(|v| *v == 0));
                        f.run(a, b).expect("restore");
                        assert!(a.iter().all(|v| *v == 0x80));
                    }
                    if let Ok(f) = words {
                        let w = left.words(n, end);
                        w.fill(1);
                        assert_eq!(f.run(w, 0), None);
                        if n != 0 {
                            w[n - 1] = u32::MAX;
                            assert_eq!(f.run(w, u32::MAX), Some(n - 1));
                        }
                    }
                }
            }
            if let Ok(c) = count {
                let width = c.explain(1024).width;
                for steps in [254, 255, 256, 510] {
                    let center = steps * 4 * width;
                    for n in [center - 1, center, center + 1] {
                        eprintln!("count {backend:?} n={n} end={end}");
                        let a = left.bytes(n, end);
                        a.fill(255);
                        assert_eq!(c.run(a, 255), n);
                    }
                }
            }
            if let Ok(f) = xor {
                let sentinel = left.bytes(LONG, end);
                sentinel.fill(0x33);
                let src = right.bytes(LONG - 1, end);
                assert_eq!(f.run(sentinel, src), Err(LengthMismatch));
                assert!(sentinel.iter().all(|b| *b == 0x33));
            }
        }
    }
}

#[test]
fn full_blocks_and_short_tails_touch_no_neighbor_page() {
    if let Ok(value) = env::var(CHILD) {
        exercise(BACKENDS[value.parse::<usize>().expect("index")]);
        return;
    }
    // Isolate native guard faults by backend. QEMU user-mode runners without
    // binfmt cannot exec a target ELF; the runner already isolates the test.
    for (index, backend) in BACKENDS.into_iter().enumerate() {
        // The repository's QEMU runner cannot re-exec its own target ELF.
        // It already gives this integration test its own host process.
        if cfg!(target_arch = "aarch64") && env::var_os("ALLOCX_AARCH64_SYSROOT").is_some() {
            exercise(backend);
            continue;
        }
        let output = Command::new(env::current_exe().expect("test path"))
            .env(CHILD, index.to_string())
            .args([
                "--exact",
                "full_blocks_and_short_tails_touch_no_neighbor_page",
                "--nocapture",
            ])
            .output();
        match output {
            Ok(out) => {
                let tail = &out.stderr[out.stderr.len().saturating_sub(1024)..];
                assert!(
                    out.status.success(),
                    "{backend:?}: {}; last guard case: {}",
                    out.status,
                    String::from_utf8_lossy(tail)
                );
            }
            Err(err) if err.raw_os_error() == Some(8) => exercise(backend),
            Err(err) => panic!("cannot isolate guard test: {err}"),
        }
    }
}

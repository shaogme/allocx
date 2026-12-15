//! Compiled twice by compare.py: against a read-only reference checkout and this one.
use std::{alloc::Layout, env::args, hint::black_box, mem::size_of, time::Instant};

use allocx_core::AllocRequest;
use allocx_source::{Extent, ExtentSource};
use allocx_vm::{PageState, VmSource};

#[cfg(not(feature = "legacy"))]
use std::mem::MaybeUninit;

#[cfg(not(feature = "legacy"))]
use allocx_vm::{VmMode, VmOptions, VmPlan};

const P: usize = 4096;
const N: usize = 16384;
const K: usize = N / 4;

#[cfg(not(feature = "legacy"))]
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct Word {
    _bytes: [MaybeUninit<u8>; 8],
}

fn request(pages: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(pages * P, align * P).expect("layout"))
        .expect("request")
}

fn get(s: &mut VmSource<'_>, n: usize) -> Extent {
    s.try_acquire(request(n, 1)).expect("lease")
}

fn put(s: &mut VmSource<'_>, e: Extent) {
    // SAFETY: Unique owner from this source. No derived leases survive.
    unsafe { s.release_extent(e) }
}

fn touch(e: &Extent) {
    for i in (0..e.len()).step_by(P) {
        // SAFETY: Each first byte lies inside the lease, not in the discarded state.
        unsafe { e.base().as_ptr().add(i).write_volatile(black_box(1)) };
    }
}

fn emit(name: &str, start: Instant, n: usize) {
    let ns = start.elapsed().as_nanos() as f64 / n as f64;
    println!("{name} {ns}");
}

fn fixture(mode: &str, n: usize, mut sample: impl FnMut(&mut VmSource<'_>)) {
    #[cfg(feature = "legacy")]
    {
        assert_eq!(mode, "legacy");
        let mut data = vec![PageState::ReservedFree; n];
        let mut s = VmSource::try_new(n * P, &mut data).expect("legacy source");
        assert_eq!(s.page_size(), P);
        println!("metadata_{n} {n}");
        sample(&mut s);
        s.try_close().expect("legacy close");
    }
    #[cfg(not(feature = "legacy"))]
    {
        let options = VmOptions {
            max_batch_pages: if mode == "jump" { 1 } else { 256 },
            ..VmOptions::default()
        };
        let flat = matches!(mode, "jump" | "batch");
        let mut data = vec![PageState::ReservedFree; if flat { n } else { 0 }];
        let plan = match mode {
            "jump" | "batch" => VmPlan::try_new(n * P, VmMode::Flat, options),
            "bitmap" => VmPlan::try_new(n * P, VmMode::Bitmap, options),
            "runs" => VmPlan::try_new(n * P, VmMode::Runs, options),
            "runs2" => VmPlan::try_aligned(n * P, options, &[4 * P, 256 * P]),
            _ => panic!("unknown mode"),
        }
        .expect("plan");
        let layout = plan.metadata_layout();
        let mut storage = vec![
            Word {
                _bytes: [MaybeUninit::uninit(); 8]
            };
            if flat { 0 } else { layout.size().div_ceil(8) }
        ];
        let mut s = if matches!(mode, "jump" | "batch") {
            VmSource::try_with_options(n * P, &mut data, options)
        } else {
            // SAFETY: Contiguous, aligned words of uninitialized bytes, with no aliases.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    storage.as_mut_ptr().cast::<MaybeUninit<u8>>(),
                    layout.size(),
                )
            };
            VmSource::try_indexed_in(plan, bytes)
        }
        .expect("source");
        assert_eq!(s.page_size(), P);
        println!("metadata_{n} {}", layout.size());
        sample(&mut s);
        s.try_close().expect("close");
    }
}

fn cold(s: &mut VmSource<'_>, n: usize) {
    let mut sum = [0u128; 6];
    for _ in 0..n {
        let t = Instant::now();
        let a = get(s, K);
        sum[0] += t.elapsed().as_nanos();
        let t = Instant::now();
        touch(&a);
        sum[1] += t.elapsed().as_nanos();
        let t = Instant::now();
        put(s, a);
        sum[2] += t.elapsed().as_nanos();
        let t = Instant::now();
        let report = s.try_decommit_free(usize::MAX).expect("discard");
        sum[3] += t.elapsed().as_nanos();
        assert_eq!(report.bytes_decommitted(), K * P);
        let t = Instant::now();
        let b = get(s, K);
        sum[4] += t.elapsed().as_nanos();
        let t = Instant::now();
        touch(&b);
        sum[5] += t.elapsed().as_nanos();
        put(s, b);
        s.try_decommit_free(usize::MAX).expect("reset");
    }
    for (name, v) in [
        "cold",
        "first_touch",
        "logical",
        "discard",
        "reactivate",
        "second_touch",
    ]
    .into_iter()
    .zip(sum)
    {
        println!("{name} {}", v as f64 / n as f64);
    }
}

fn hot(s: &mut VmSource<'_>, pages: usize, name: &str, n: usize) {
    let query = request(pages, 1);
    let first = get(s, pages);
    put(s, first);
    let t = Instant::now();
    for _ in 0..n {
        let e = black_box(&mut *s)
            .try_acquire(black_box(query))
            .expect("hot lease");
        put(s, black_box(e));
    }
    emit(name, t, n)
}

fn obstacles(s: &mut VmSource<'_>, n: usize) {
    let mut gaps = Vec::new();
    let mut blockers = Vec::new();
    for _ in 0..4 {
        gaps.push(get(s, K - 1));
        blockers.push(get(s, 1));
    }
    for e in gaps {
        put(s, e)
    }
    let q = request(K, 1);
    let t = Instant::now();
    for _ in 0..n {
        assert!(black_box(&mut *s).try_acquire(black_box(q)).is_err())
    }
    emit("obstacles", t, n);
    for e in blockers {
        put(s, e)
    }
}

fn tail(s: &mut VmSource<'_>, n: usize) {
    let live = get(s, N - 256);
    let phase = live.base().addr().get() % (256 * P);
    println!("phase {phase}");
    if phase == 0 {
        let q = request(256, 256);
        let last = s.try_acquire(q).expect("aligned last");
        put(s, last);
        let t = Instant::now();
        for _ in 0..n {
            let e = black_box(&mut *s)
                .try_acquire(black_box(q))
                .expect("aligned");
            put(s, e);
        }
        emit("aligned_tail", t, n);
    }
    let more = get(s, 255);
    hot(s, 1, "tail", n);
    let t = Instant::now();
    for _ in 0..n {
        let r = s.try_decommit_free(1).expect("sparse");
        assert_eq!(r.bytes_decommitted(), P);
        let e = get(s, 1);
        put(s, e);
    }
    emit("sparse_roundtrip", t, n);
    put(s, more);
    put(s, live)
}

fn mixed(s: &mut VmSource<'_>, n: usize) {
    let mut sum = 0;
    for _ in 0..n {
        let mut keep = Vec::new();
        let mut drop_first = Vec::new();
        for _ in 0..64 {
            drop_first.push(get(s, 1));
            keep.push(get(s, 1))
        }
        for e in drop_first {
            put(s, e)
        }
        s.try_decommit_free(usize::MAX).expect("isolated");
        for e in keep {
            put(s, e)
        }
        let t = Instant::now();
        let e = get(s, 128);
        sum += t.elapsed().as_nanos();
        put(s, e);
    }
    println!("alternating {}", sum as f64 / n as f64)
}

fn main() {
    let mode = args().nth(1).expect("mode");
    let mult: usize = args().nth(2).expect("batch").parse().expect("number");
    println!("handle {}", size_of::<VmSource<'_>>());
    fixture(&mode, 16, |s| hot(s, 1, "hot1", 131072 * mult));
    fixture(&mode, N, |s| {
        cold(s, mult);
        hot(s, K, "hot4096", 512 * mult);
        obstacles(s, mult);
        tail(s, 256 * mult);
    });
    fixture(&mode, 128, |s| mixed(s, 32 * mult));
    // No activation or large-area touching: only the table and mapping lifecycle.
    for pages in [262144, 262145] {
        let t = Instant::now();
        for _ in 0..8 * mult {
            fixture(&mode, pages, |s| {
                black_box(s);
            })
        }
        emit(&format!("init_{pages}"), t, 8 * mult);
    }
}

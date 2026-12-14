// Focused native/Miri exerciser for the private-degree lab builds.
use allocx_btree::BTreeMap;
use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    env,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    process::abort,
    ptr::NonNull,
};

struct Pool {
    limit: usize,
    granule: usize,
    fault: Cell<Option<usize>>,
    used: Cell<usize>,
}

impl Pool {
    fn new(limit: usize, granule: usize) -> Self {
        Self {
            limit,
            granule,
            fault: Cell::new(None),
            used: Cell::new(0),
        }
    }

    fn layout(&self, r: AllocRequest) -> Option<Layout> {
        let l = r.layout();
        Layout::from_size_align(l.size().checked_next_multiple_of(self.granule)?, l.align()).ok()
    }
}

// SAFETY: A larger backing allocation preserves alignment and includes all
// requested bytes. The size limit is imposed on the original request.
unsafe impl Allocate for Pool {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let fault = self.fault.get();
        if r.layout().size() > self.limit || fault == Some(0) {
            return Err(AllocError::exhausted());
        }
        self.fault.set(fault.map(|f| f - 1));
        let layout = self.layout(r).ok_or_else(AllocError::exhausted)?;
        let after = self
            .used
            .get()
            .checked_add(layout.size())
            .ok_or_else(AllocError::exhausted)?;
        // SAFETY: The layout is nonzero and checked above.
        let p = NonNull::new(unsafe { System.alloc(layout) }).ok_or_else(AllocError::exhausted)?;
        self.used.set(after);
        Ok(p)
    }
}

// SAFETY: Granularity is immutable; exact requests recover the same layout.
unsafe impl Release for Pool {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        let Some(layout) = self.layout(r) else {
            abort()
        };
        let Some(remaining) = self.used.get().checked_sub(layout.size()) else {
            abort()
        };
        self.used.set(remaining);
        // SAFETY: The caller returns the original base and request.
        unsafe { System.dealloc(p.as_ptr(), layout) }
    }
}

thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Debug)]
#[repr(align(128))]
struct Marker;

impl Drop for Marker {
    fn drop(&mut self) {
        DROPS.with(|count| count.set(count.get() + 1));
    }
}

fn exercise(t: usize) {
    let pool = Pool::new(usize::MAX, 64);
    let count = 2 * t - 1;
    let mut map = BTreeMap::new_in(&pool);
    for i in 0..count {
        map.try_insert(i, Marker).unwrap();
    }
    let before = pool.used.get();
    let first = map.first_key_value().unwrap().0 as *const usize;
    for i in 0..2 {
        pool.fault.set(Some(i));
        let err = map.try_insert(count, Marker).unwrap_err();
        pool.fault.set(None);
        assert_eq!(err.into_inputs().0, count);
        assert_eq!(pool.used.get(), before);
        assert_eq!(map.first_key_value().unwrap().0 as *const usize, first);
        assert!(map.keys().copied().eq(0..count));
    }
    map.try_insert(count, Marker).unwrap();
    let check = || {
        for i in 0..=count + 1 {
            assert_eq!(
                map.lab_get(&i, |keys, q| keys.binary_search(q)).is_some(),
                i <= count
            );
        }
        assert!(map.lab_get(&0, |_, _| Ok(usize::MAX)).is_none());
        assert!(map.lab_get(&0, |_, _| Err(usize::MAX)).is_none());
    };
    check();
    for fault in 0..2 {
        let step = Cell::new(0);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = map.lab_get(&count, |keys, q| {
                if step.get() == fault {
                    resume_unwind(Box::new(fault));
                }
                step.set(step.get() + 1);
                keys.binary_search(q)
            });
        }))
        .expect_err("the selected lookup must visit this depth");
        assert_eq!(panic.downcast_ref::<usize>(), Some(&fault));
        check();
    }
    drop(map.try_clone_in(&pool).unwrap());
    let mut it = map.try_range_mut(0..=count).unwrap();
    let (a, left) = it.next().unwrap();
    let (b, right) = it.next_back().unwrap();
    assert_eq!((*a, *b), (0, count));
    for (k, v) in it {
        assert!(*k > 0 && *k < count);
        *v = Marker;
    }
    *left = Marker;
    *right = Marker;
    for i in 0..=count {
        drop(map.remove(&i).unwrap());
    }
    assert_eq!(pool.used.get(), 0);
    DROPS.with(|drops| assert_eq!(drops.get(), 2 + 3 * (count + 1)));
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(C, align(64))]
struct Key(u64);

#[derive(Debug)]
#[repr(C, align(128))]
struct Value([u8; 64]);

fn capped<K: Ord, V>(t: usize, family: &str, items: impl Fn(usize) -> (K, V)) {
    for limit in [512, 1024, usize::MAX] {
        for granule in [1, 64] {
            let pool = Pool::new(limit, granule);
            let mut tree = BTreeMap::new_in(&pool);
            for i in 0..4096 {
                let (k, v) = items(i);
                let before = pool.used.get();
                if tree.try_insert(k, v).is_err() {
                    assert_eq!(tree.len(), i);
                    assert_eq!(pool.used.get(), before);
                    break;
                }
            }
            println!(
                "{t},{family},{limit},{granule},{},{}",
                tree.len(),
                pool.used.get()
            );
            drop(tree);
            assert_eq!(pool.used.get(), 0);
        }
    }
}

fn main() {
    let mut args = env::args().skip(1);
    let t = args.next().unwrap().parse().unwrap();
    exercise(t);
    if args.next().as_deref() == Some("caps") {
        capped(t, "s", |i| (i as u32, ()));
        capped(t, "m", |i| (i as u64, i as u64));
        capped(t, "b", |i| (i as u64, [i as u8; 256]));
        capped(t, "a", |i| (Key(i as u64), Value([i as u8; 64])));
    }
}

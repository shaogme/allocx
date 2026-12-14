use allocx_btree::{BTreeDiagnostics, BTreeMap, BTreeSet, Entry};
use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::{Cell, RefCell},
    collections::{BTreeMap as Reference, HashMap},
    fmt::Debug,
    mem::size_of_val,
    process::abort,
    ptr::NonNull,
};

#[derive(Default)]
pub struct Audit {
    live: RefCell<HashMap<usize, Layout>>,
    refuse: Cell<Option<usize>>,
    requests: Cell<usize>,
    bytes: Cell<usize>,
    peak: Cell<usize>,
}

// SAFETY: Every successful request has its own correctly aligned System allocation.
unsafe impl Allocate for Audit {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let call = self.requests.get();
        self.requests.set(call + 1);
        if Some(call) == self.refuse.get() {
            return Err(AllocError::exhausted());
        }
        let layout = *r.layout();
        // SAFETY: Requests are nonzero and have a valid layout.
        let p = NonNull::new(unsafe { System.alloc(layout) }).ok_or_else(AllocError::exhausted)?;
        let address = p.addr().get();
        assert_eq!(address % layout.align(), 0);
        assert!(self.live.borrow_mut().insert(address, layout).is_none());
        let bytes = self.bytes.get() + layout.size();
        self.bytes.set(bytes);
        self.peak.set(self.peak.get().max(bytes));
        Ok(p)
    }
}

// SAFETY: Each released block is matched to its original request. No unwinding
// or allocation in release; reject a broken contract before System sees it.
unsafe impl Release for Audit {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        let Ok(mut live) = self.live.try_borrow_mut() else {
            abort()
        };
        if live.remove(&p.addr().get()) != Some(*r.layout()) {
            abort()
        }
        self.bytes
            .set(self.bytes.get().wrapping_sub(r.layout().size()));
        // SAFETY: The same live request and base are paired exactly once.
        unsafe { System.dealloc(p.as_ptr(), *r.layout()) }
    }
}

fn layouts<K, V>(degree: usize) -> Option<(Layout, Layout)> {
    let n = degree.checked_mul(2)?.checked_sub(1)?;
    let head = Layout::from_size_align(2, 2).ok()?;
    let prefix = head
        .extend(Layout::array::<K>(n).ok()?)
        .ok()?
        .0
        .extend(Layout::array::<V>(n).ok()?)
        .ok()?
        .0;
    let full = prefix
        .extend(Layout::array::<NonNull<()>>(n + 1).ok()?)
        .ok()?
        .0;
    Some((prefix.pad_to_align(), full.pad_to_align()))
}

fn fit<K, V>(limit: usize) -> usize {
    (2..=128)
        .rev()
        .find(|&t| {
            layouts::<K, V>(t)
                .is_some_and(|(leaf, internal)| leaf.size().max(internal.size()) <= limit)
        })
        .unwrap_or(0)
}

impl Audit {
    fn empty(&self) {
        assert!(self.live.borrow().is_empty());
        assert_eq!(self.bytes.get(), 0);
    }

    pub fn profile<K: Ord + Copy + Debug, V: Copy + Eq + Debug>(
        input: &[(K, V)],
        pairs: &[(K, V)],
        gaps: &[K],
        order: &[usize],
    ) {
        let d = env!("DEGREE").parse::<usize>().unwrap();
        let (leaf, inner) = layouts::<K, V>(d).unwrap();
        let a = Self::default();
        let mut tree = BTreeMap::new_in(&a);
        BTreeDiagnostics::reset();
        for &(k, v) in input {
            tree.try_insert(k, v).unwrap();
        }
        let s = tree.diagnostic_structure();
        assert_eq!(tree.len(), pairs.len());
        assert!(tree.iter().eq(pairs.iter().map(|(k, v)| (k, v))));
        assert_eq!(s.entries, tree.len());
        assert_eq!(s.node_count, s.internal_child_count + 1);
        assert_eq!(s.internal_entries, s.leaf_count - 1);
        assert!(s.max_leaf_entries < 2 * d && s.max_internal_children <= 2 * d);
        if s.height > 0 {
            assert!(s.min_leaf_entries >= d - 1);
        }
        let mut cost = s.leaf_count * leaf.size() + s.internal_count * inner.size();
        assert_eq!(a.bytes.get(), cost);
        assert_eq!(a.live.borrow().len(), s.node_count);
        for l in a.live.borrow().values() {
            assert!(*l == leaf || *l == inner);
            cost -= l.size();
        }
        assert_eq!(cost, 0);
        let mut depth = 0;
        let mut seen = 0;
        for &index in order {
            let (k, v) = &pairs[index];
            assert_eq!(tree.get(k), Some(v));
            assert!(!tree.contains_key(&gaps[index]));
            tree.diagnostic_search(k, |step| {
                if step.depth > 0 {
                    assert!(step.entries >= d - 1);
                }
                if step.leaf {
                    assert_eq!(step.depth, s.height);
                }
                assert!(step.slot <= step.entries);
                if step.found {
                    depth += step.depth;
                    seen += 1;
                }
            });
            if index + 8 < pairs.len() {
                let from = pairs[index].0;
                let to = pairs[index + 8].0;
                assert!(
                    tree.try_range(from..to)
                        .unwrap()
                        .eq(pairs[index..index + 8].iter().map(|(k, v)| (k, v)))
                );
            }
        }
        assert_eq!(seen, tree.len());
        let live = a.bytes.get();
        let calls = a.requests.get();
        let iter = size_of_val(&tree.iter());
        let peak = a.peak.get();
        for &index in order {
            let (k, v) = &pairs[index];
            assert_eq!(tree.remove(k).as_ref(), Some(v));
        }
        assert!(tree.is_empty());
        assert_eq!(a.requests.get(), calls);
        a.empty();
        let c = BTreeDiagnostics::snapshot();
        println!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            s.height,
            s.leaf_count,
            s.internal_count,
            s.leaf_entries,
            live,
            peak,
            iter,
            depth,
            c.splits,
            c.borrows,
            c.merges,
            leaf.size(),
            inner.size(),
            fit::<K, V>(512),
            fit::<K, V>(1024)
        );
    }

    // Probe every vacant insertion rank of a full root leaf. Then generate
    // a full internal root and force a split through each of its child edges.
    pub fn check(d: usize) {
        assert!((2..=128).contains(&d));
        let a = Self::default();
        for gap in 0..2 * d {
            let mut tree = BTreeMap::new_in(&a);
            for i in (0..2 * d).filter(|&i| i != gap) {
                tree.try_insert(i, i).unwrap();
            }
            a.split(&mut tree, gap, 2);
            assert_eq!(tree.diagnostic_structure().height, 1);
            assert!(tree.keys().copied().eq(0..2 * d));
        }
        a.empty();
        let stride = 2 * d + 8;
        let mut full = BTreeMap::new_in(&a);
        for k in (0..2 * d * d + d - 1).map(|i| i * stride) {
            full.try_insert(k, k).unwrap();
        }
        assert_eq!(full.diagnostic_structure().height, 1);
        assert_eq!(full.diagnostic_structure().internal_entries, 2 * d - 1);
        for child in 0..2 * d {
            let mut tree = full.try_clone_in(&a).unwrap();
            let pivot = (child * d + d - 2) * stride;
            if child < 2 * d - 1 {
                for j in 1..=d {
                    let x = pivot + 2 * j;
                    tree.try_insert(x, x).unwrap();
                }
            }
            a.split(&mut tree, pivot + 1, 3);
            assert_eq!(tree.diagnostic_structure().height, 2);
            let mut cursor = tree.try_range_mut(0..=usize::MAX).unwrap();
            let mut retained = Vec::new();
            while let Some(kv) = cursor.next() {
                retained.push(kv);
                if let Some(kv) = cursor.next_back() {
                    retained.push(kv);
                }
            }
            for (k, v) in retained {
                *v = *k + 1;
            }
            let mut previous = None;
            for (&k, &v) in &tree {
                assert!(previous.is_none_or(|p| p < k));
                assert_eq!(v, k + 1);
                assert_eq!(tree.get(&k), Some(&v));
                previous = Some(k);
            }
        }
        drop(full);
        a.empty();
        a.edits(d);
        a.empty();
        println!(
            "degree={d},leaf_gaps={},child_edges={},rollbacks={}",
            2 * d,
            2 * d,
            10 * d
        );
    }

    fn split(&self, tree: &mut BTreeMap<usize, usize, &Self>, k: usize, count: usize) {
        let shape = tree.diagnostic_structure();
        let blocks = self.live.borrow().clone();
        let snapshot: Vec<_> = tree.iter().map(|(k, v)| (*k, *v)).collect();
        for fault in 0..count {
            self.refuse.set(Some(self.requests.get() + fault));
            let err = tree.try_insert(k, k).unwrap_err();
            self.refuse.set(None);
            assert_eq!(err.into_inputs(), (k, k));
            assert_eq!(*self.live.borrow(), blocks);
            assert_eq!(tree.diagnostic_structure(), shape);
            assert!(
                tree.iter()
                    .map(|(k, v)| (*k, *v))
                    .eq(snapshot.iter().copied())
            );
        }
        let before = self.requests.get();
        let Entry::Vacant(entry) = tree.try_entry(k).unwrap() else {
            panic!("duplicate gap")
        };
        *entry.try_insert(k).unwrap() = k + 1;
        assert_eq!(tree.get(&k), Some(&(k + 1)));
        assert_eq!(self.requests.get() - before, count);
        assert_eq!(tree.len(), snapshot.len() + 1);
        assert!(
            tree.iter()
                .filter(|(x, _)| **x != k)
                .map(|(k, v)| (*k, *v))
                .eq(snapshot)
        );
    }

    fn edits(&self, d: usize) {
        let mut m = BTreeMap::new_in(self);
        let mut r = Reference::new();
        let mut set = BTreeSet::new_in(self);
        let mut seed = 0xa43b_87ed_2315_05d9_u64;
        for step in 0..8192 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let k = seed as usize % (32 * d);
            if seed >> 63 == 0 {
                m.try_insert(k, Box::new(step)).unwrap();
                r.insert(k, Box::new(step));
                set.try_insert(k).unwrap();
            } else {
                let removed = m.remove(&k);
                assert_eq!(removed, r.remove(&k));
                assert_eq!(set.remove(&k), removed.is_some());
            }
            assert_eq!(m.len(), r.len());
            if step % 97 == 0 {
                assert!(m.iter().eq(r.iter()));
                assert!(set.iter().eq(r.keys()));
            }
        }
        set.retain(|k| k % 5 != 0);
        m.retain(|k, _| k % 5 != 0);
        r.retain(|k, _| k % 5 != 0);
        assert!(set.iter().eq(r.keys()));
        assert!(m.iter().eq(r.iter()));
        let mut owned = m.into_iter();
        drop(owned.next());
        drop(owned.next_back());
    }
}

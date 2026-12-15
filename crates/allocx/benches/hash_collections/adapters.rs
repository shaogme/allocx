use crate::traces::{Build, Case, Generator, Trace};
use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use allocx_hash::{HashMap, HashSet, InsertOutcome, SetInsertOutcome};
use std::{
    alloc::{alloc, dealloc},
    collections::{HashMap as Map, HashSet as Set},
    ptr::NonNull,
};

#[cfg(feature = "hash-diagnostics")]
use allocx_hash::{Diagnostics, Probe};

#[cfg(feature = "hash-tpht")]
use allocx_hash::TphtChained as BackendImpl;

#[cfg(not(feature = "hash-tpht"))]
use allocx_hash::Swiss as BackendImpl;

pub(crate) type XMap<K = u64, V = u64, S = Build> = HashMap<K, V, Heap, S, BackendImpl>;
pub(crate) type XSet<K = u64, S = Build> = HashSet<K, Heap, S, BackendImpl>;

#[derive(Clone, Copy, Default)]
pub(crate) struct Heap;

pub(crate) struct StdMap(Map<u64, u64, Build>);

pub(crate) struct StdSet(Set<u64, Build>);

pub(crate) struct LocalMap(XMap);

pub(crate) struct LocalSet(XSet);

// SAFETY: AllocRequest always has a non-zero layout. Both sides reach
// the same process allocator; no adjacent header or hidden size class.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, req: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Checked non-zero layout, null is returned as exhaustion.
        NonNull::new(unsafe { alloc(*req.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: The table returns ownership once, with its original exact request.
unsafe impl Release for Heap {
    unsafe fn release(&self, ptr: NonNull<u8>, req: AllocRequest) {
        // SAFETY: Forward that unchanged layout to the same global domain.
        unsafe { dealloc(ptr.as_ptr(), *req.layout()) }
    }
}

pub(crate) trait Table: Sized {
    const KIND: &'static str;
    const SET: bool;

    fn empty(h: Build) -> Self;

    fn reserve(&mut self, n: usize);

    fn put(&mut self, k: u64, v: u64) -> Option<u64>;

    fn get(&self, k: u64) -> Option<u64>;

    fn erase(&mut self, k: u64) -> Option<u64>;

    fn sum(&self) -> u64;

    fn len(&self) -> usize;

    #[cfg(feature = "hash-diagnostics")]
    fn clear(&mut self);

    #[cfg(feature = "hash-diagnostics")]
    fn capacity(&self) -> usize;

    #[cfg(feature = "hash-diagnostics")]
    fn diagnostics(&self) -> Option<Diagnostics> {
        None
    }

    #[cfg(feature = "hash-diagnostics")]
    fn probe(&self, _: &u64) -> Option<Probe> {
        None
    }

    fn build(tr: &Trace, reserve: bool) -> Self {
        let mut t = Self::empty(tr.builder);
        if reserve {
            t.reserve(tr.keys.len());
        }
        for &k in &tr.keys {
            let _ = t.put(k, Generator::value(k));
        }
        t
    }

    fn queries(&self, keys: &[u64]) -> u64 {
        keys.iter()
            .fold(0_u64, |a, &k| a.wrapping_add(self.get(k).unwrap_or(17)))
    }

    fn edits(&mut self, tr: &Trace, c: Case) -> u64 {
        let mut acc = 0_u64;
        if c == Case::Repeat {
            for &k in &tr.hits {
                acc = acc.wrapping_add(self.put(k, !Generator::value(k)).unwrap_or(17));
            }
        } else {
            for (i, &k) in tr.hits.iter().enumerate() {
                let f = tr.fresh[i];
                acc = acc.wrapping_add(self.erase(k).unwrap_or(17));
                acc = acc.wrapping_add(self.put(f, Generator::value(f)).unwrap_or(17));
                acc = acc.wrapping_add(self.get(f).unwrap_or(17));
                acc = acc.wrapping_add(self.get(tr.miss[i]).unwrap_or(17));
            }
        }
        acc
    }

    fn verify(tr: &Trace, c: Case) -> u64 {
        let mut t = Self::empty(tr.builder);
        let n = tr.keys.len();
        if c != Case::Grow {
            t.reserve(n);
        }
        for (i, &k) in tr.keys.iter().enumerate() {
            assert_eq!(t.put(k, Generator::value(k)), None);
            assert_eq!(t.len(), i + 1);
        }
        let value = |key| {
            if Self::SET {
                key
            } else {
                Generator::value(key)
            }
        };
        let mut expected = 0_u64;
        let mut input = 0_u64;
        let mut edits = 0_u64;
        for (i, &k) in tr.hits.iter().enumerate() {
            let f = tr.fresh[i];
            assert_eq!(t.get(k), Some(value(k)));
            assert_eq!(t.get(tr.miss[i]), None);
            assert_eq!(t.get(f), None);
            input = input.wrapping_add(value(k));
            edits = edits.wrapping_add(value(k));
            let (final_key, final_value) = match c {
                Case::Repeat => {
                    assert_eq!(t.put(k, !Generator::value(k)), Some(value(k)));
                    (k, if Self::SET { k } else { !value(k) })
                }
                Case::Churn => {
                    assert_eq!(t.erase(k), Some(value(k)));
                    assert_eq!(t.len(), n - 1);
                    assert_eq!(t.put(f, Generator::value(f)), None);
                    assert_eq!(t.get(k), None);
                    assert_eq!(t.get(tr.miss[i]), None);
                    edits = edits.wrapping_add(34).wrapping_add(value(f));
                    (f, value(f))
                }
                _ => (k, value(k)),
            };
            assert_eq!(t.len(), n);
            assert_eq!(t.get(final_key), Some(final_value));
            expected = expected.wrapping_add(final_value);
            if !Self::SET {
                expected = expected.wrapping_add(final_key)
            }
        }
        assert_eq!(t.sum(), expected);
        for (i, &k) in tr.keys.iter().enumerate() {
            match c {
                Case::Churn => {
                    assert_eq!(t.get(k), None);
                    assert_eq!(t.get(tr.fresh[i]), Some(value(tr.fresh[i])));
                }
                Case::Repeat if !Self::SET => assert_eq!(t.get(k), Some(!value(k))),
                _ => assert_eq!(t.get(k), Some(value(k))),
            }
        }
        // Also exercise the exact timed kernels, independently of the checked
        // interpreter above. Keep their assertions out of the clock.
        if matches!(c, Case::Repeat | Case::Churn) {
            drop(t);
            let mut trial = Self::build(tr, true);
            assert_eq!(trial.edits(tr, c), edits);
            assert_eq!(trial.len(), n);
            assert_eq!(trial.sum(), expected);
        } else {
            assert_eq!(t.queries(&tr.hits), input);
            assert_eq!(t.queries(&tr.miss), 17 * n as u64);
        }
        expected
    }
}

macro_rules! shared {
    () => {
        fn reserve(&mut self, n: usize) {
            self.0.try_reserve(n).expect("reservation")
        }

        fn len(&self) -> usize {
            self.0.len()
        }

        fn get(&self, k: u64) -> Option<u64> {
            self.0.get(&k).copied()
        }

        #[cfg(feature = "hash-diagnostics")]
        fn clear(&mut self) {
            self.0.clear();
        }

        #[cfg(feature = "hash-diagnostics")]
        fn capacity(&self) -> usize {
            self.0.capacity()
        }
    };
}

macro_rules! local {
    ($table:ty) => {
        fn empty(h: Build) -> Self {
            Self(<$table>::with_hasher_in(h, Heap))
        }

        #[cfg(feature = "hash-diagnostics")]
        fn diagnostics(&self) -> Option<Diagnostics> {
            Some(self.0.diagnostics())
        }

        #[cfg(feature = "hash-diagnostics")]
        fn probe(&self, k: &u64) -> Option<Probe> {
            Some(self.0.probe(k))
        }
    };
}

macro_rules! map {
    () => {
        const KIND: &'static str = "map";
        const SET: bool = false;

        fn erase(&mut self, k: u64) -> Option<u64> {
            self.0.remove(&k)
        }

        fn sum(&self) -> u64 {
            self.0
                .iter()
                .fold(0_u64, |a, (&k, &v)| a.wrapping_add(k.wrapping_add(v)))
        }
    };
}

macro_rules! set {
    () => {
        const KIND: &'static str = "set";
        const SET: bool = true;

        fn erase(&mut self, k: u64) -> Option<u64> {
            self.0.take(&k)
        }

        fn sum(&self) -> u64 {
            self.0.iter().fold(0_u64, |a, &k| a.wrapping_add(k))
        }
    };
}

impl Table for StdMap {
    shared!();
    map!();

    fn empty(h: Build) -> Self {
        Self(Map::with_hasher(h))
    }

    fn put(&mut self, k: u64, v: u64) -> Option<u64> {
        self.0.insert(k, v)
    }
}

impl Table for LocalMap {
    shared!();
    map!();
    local!(XMap);

    fn put(&mut self, k: u64, v: u64) -> Option<u64> {
        match self.0.try_insert(k, v).expect("map insert") {
            InsertOutcome::Inserted => None,
            InsertOutcome::Replaced { old_value, .. } => Some(old_value),
        }
    }
}

impl Table for StdSet {
    shared!();
    set!();

    fn empty(h: Build) -> Self {
        Self(Set::with_hasher(h))
    }

    fn put(&mut self, k: u64, _: u64) -> Option<u64> {
        (!self.0.insert(k)).then_some(k)
    }
}

impl Table for LocalSet {
    shared!();
    set!();
    local!(XSet);

    fn put(&mut self, k: u64, _: u64) -> Option<u64> {
        match self.0.try_insert(k).expect("set insert") {
            SetInsertOutcome::Inserted => None,
            SetInsertOutcome::AlreadyPresent(x) => Some(x),
        }
    }
}

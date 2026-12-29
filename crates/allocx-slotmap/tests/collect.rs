use allocx_bench::HostSystem;
use allocx_core::{AllocError, ReserveError, TryFromIterIn};
use allocx_slotmap::{DefaultTag, MapKey, SlotKey, SlotMap};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use core::{cell::Cell, iter, num::NonZeroUsize, ptr};

#[derive(Clone, Copy)]
struct Ticket(SlotKey);

impl MapKey for Ticket {
    type Tag = DefaultTag;

    fn from_slot(key: SlotKey) -> Self {
        Self(key)
    }

    fn into_slot(self) -> SlotKey {
        self.0
    }
}

struct Exaggerated<I>(I);

impl<I: Iterator> Iterator for Exaggerated<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (usize::MAX, None)
    }
}

struct Once<'a, I> {
    calls: &'a Cell<usize>,
    iter: I,
}

impl<I: Iterator> IntoIterator for Once<'_, I> {
    type Item = I::Item;
    type IntoIter = Exaggerated<I>;

    fn into_iter(self) -> Self::IntoIter {
        self.calls.set(self.calls.get() + 1);
        Exaggerated(self.iter)
    }
}

struct Watched<'a>(&'a Cell<usize>);

impl Drop for Watched<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn constructs_once_stops_on_first_none_and_issues_custom_keys() {
    let domain = FaultInjectingAllocator::new(HostSystem, None);
    let empty = SlotMap::<u32, _, Ticket>::try_from_iter_in(Exaggerated(iter::empty()), &domain)
        .unwrap_or_else(|_| panic!("empty"));
    assert!(empty.is_empty());
    assert_eq!(domain.requests_seen(), 0);

    let consumed = Cell::new(0usize);
    let calls = Cell::new(0);
    let table = SlotMap::<_, _, Ticket>::try_from_iter_in(
        Once {
            calls: &calls,
            iter: iter::from_fn(|| {
                let i = consumed.replace(consumed.get() + 1);
                if i == 1 { None } else { Some(i) }
            }),
        },
        &domain,
    )
    .unwrap_or_else(|_| panic!("single value"));
    assert_eq!(calls.get(), 1);
    assert_eq!(consumed.get(), 2);
    assert_eq!(table.len(), 1);
    let issued = table.keys().next().expect("fresh key");
    assert_eq!(table.get(issued), Some(&0));
}

#[test]
fn rejected_none_is_an_item_not_an_unread_position() {
    let mut probe = SlotMap::new_in(HostSystem);
    probe.try_insert(Some(0u32)).expect("capacity probe");
    let n = probe.usable_slot_capacity();
    let domain = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let input = (0..n).map(|_| Some(7u32)).chain([None, Some(9)]);
    let err = SlotMap::<_, _, Ticket>::try_from_iter_in(Exaggerated(input), &domain)
        .err()
        .expect("next growth refused");
    let mut parts = err.into_parts();
    assert_eq!(parts.error, ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(parts.partial.len(), n);
    assert!(ptr::eq(*parts.partial.allocator(), &domain));
    assert!(parts.partial.values().all(|v| *v == Some(7)));
    assert_eq!(parts.failed, None);
    let retried = parts.partial.try_insert(parts.failed).expect("retry");
    assert_eq!(parts.partial.get(retried), Some(&None));
    assert_eq!(parts.remaining.next(), Some(Some(9)));
    assert!(parts.remaining.next().is_none());
}

#[test]
fn abandoned_error_drops_each_noncopy_value_once_and_releases_prefix() {
    let domain = ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 64,
        max_metadata_records: 8,
    })
    .expect("domain");
    let endpoint = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(2));
    let drops = [const { Cell::new(0) }; 32];
    let input: Vec<_> = drops.iter().map(Watched).collect();
    let err = SlotMap::<_, _, Ticket>::try_from_iter_in(input, &endpoint)
        .err()
        .expect("next growth refused");
    assert!(!err.partial().is_empty() && !err.remaining().as_slice().is_empty());
    assert!(drops.iter().all(|n| n.get() == 0));
    assert_eq!(domain.inspect_stats().live_blocks(), Some(1));
    drop(err);
    assert!(drops.iter().all(|n| n.get() == 1));
    assert_eq!(domain.inspect_stats().live_blocks(), Some(0));
}

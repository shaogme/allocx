use std::{cell::Cell, num::NonZeroUsize};

use allocx_btree::{BTreeMap as OrderedBTreeMap, Classic, Entry};

use allocx_core::AllocRequest;
use allocx_testkit::{
    FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent,
    TracingAllocator,
};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;

#[derive(Debug)]
struct Payload<'a>(usize, &'a Cell<usize>);

impl Drop for Payload<'_> {
    fn drop(&mut self) {
        self.1.set(self.1.get() + 1);
    }
}

fn allocated(event: TraceEvent) -> AllocRequest {
    let TraceEvent::Allocate {
        request,
        result: Ok(()),
        ..
    } = event
    else {
        panic!("expected successful allocation");
    };
    request
}

#[test]
fn split_guards_release_only_the_reserved_prefix_and_transfer_retry_once() {
    // The first root split leaves 7 keys on the left and 8 on the
    // right. Subsequent splits are 9 inserts apart descending, 8 ascending.
    for (count, reverse) in [(135, false), (150, true)] {
        for offset in 1..=3 {
            let model = ModelAllocator::new(ModelConfig {
                region_bytes: 32_768,
                max_alignment: 64,
                max_metadata_records: 32,
            })
            .expect("model");
            let drops = Cell::new(0);
            let fault = FaultInjectingAllocator::new(&model, NonZeroUsize::new(17 + offset));
            let trace = TracingAllocator::new(fault, 64).expect("trace");
            let mut map = BTreeMap::with_backend_in(&trace);
            let key = |i| if reverse { count - i } else { i };
            for i in 0..count {
                map.try_insert(key(i), Payload(i, &drops)).expect("fill");
            }
            let before = trace.try_snapshot().expect("initial tree").events;
            assert_eq!(before.len(), 17); // 16 leaves and one full root.
            let leaf = allocated(before[0]);
            let internal = allocated(before[2]);
            assert_ne!(leaf, internal);
            let expected = [leaf, internal, internal];
            let error = map
                .try_insert(key(count), Payload(count, &drops))
                .expect_err("injected");
            let (k, v) = error.into_inputs();
            assert_eq!((k, v.0), (key(count), count));
            assert_eq!(drops.get(), 0);
            assert_eq!(model.inspect_stats().live_blocks(), Some(17));
            assert!(map.iter().all(|(&k, v)| k == key(v.0)));
            assert_eq!(map.len(), count);
            let failed = trace.try_snapshot().expect("rollback").events;
            let attempts = &failed[before.len()..];
            assert_eq!(attempts.len(), offset + offset - 1);
            for i in 0..offset - 1 {
                assert_eq!(allocated(attempts[i]), expected[i]);
                assert!(
                    matches!(attempts[offset + i], TraceEvent::Release { request, .. } if request == expected[i])
                );
            }
            assert!(
                matches!(attempts[offset-1], TraceEvent::Allocate {request, result: Err(_), ..} if request == expected[offset - 1])
            );

            let Entry::Vacant(entry) = map.try_entry(k).expect("retry") else {
                panic!("failed input is still vacant");
            };
            assert_eq!(entry.try_insert(v).expect("cascade").0, count);
            let retry = trace.try_snapshot().expect("committed").events;
            assert!(
                retry[failed.len()..]
                    .iter()
                    .copied()
                    .map(allocated)
                    .eq(expected)
            );
            assert_eq!(model.inspect_stats().live_blocks(), Some(20));
            assert_eq!(drops.get(), 0);
            drop(map);
            assert_eq!(drops.get(), count + 1);
            assert_eq!(model.inspect_stats().live_blocks(), Some(0));
            assert!(!trace.is_overflowed());
        }
    }
}

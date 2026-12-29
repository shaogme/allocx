#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_bitvec::{BitVec, ReservePolicy};
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn iterator_and_growth_count_logical_bits_across_a_machine_word() {
    let w = usize::BITS as usize;
    for n in [0, 1, w - 1, w, w + 1] {
        let b: BitVec<HostSystem> = (0..n).map(|i| i % 3 == 0).collect();
        assert_eq!(b.len(), n);
        assert!(b.iter().eq((0..n).map(|i| i % 3 == 0)));
    }
    let endpoint = GrantRecorder::<_, 1>::new(HostSystem);
    let mut v = BitVec::with_capacity_bits_in(w, &endpoint);
    v.reserve_bits(w);
    v.resize_bits(w - 1, true, ReservePolicy::grow());
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(catch_unwind(AssertUnwindSafe(|| v.extend([false, true]))).is_err());
    assert_eq!(v.len(), w);
    assert_eq!(v.count_ones(), w - 1);
    v.push(false);
    assert_eq!(v.len(), w + 1);
    drop(v);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

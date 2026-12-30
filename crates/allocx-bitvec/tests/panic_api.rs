#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_bitvec::{BitVec, GrantPolicy, Growth, ReservePolicy};
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use core::mem::size_of;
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

#[test]
fn bit_resize_reports_the_underlying_ceiling_in_bytes_not_bits() {
    let mut bits = BitVec::new_in(HostSystem);
    let policy = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 1 });
    let err = catch_unwind(AssertUnwindSafe(|| bits.resize_bits(9, true, policy)))
        .expect_err("ceiling too small for one word");
    let msg = err.downcast_ref::<String>().expect("formatted panic");
    assert!(msg.contains("BitVec::resize_bits"));
    assert!(msg.contains(&format!("requested_bytes={}", size_of::<usize>())));
    assert!(msg.contains("max_bytes=1"));
    assert!(bits.is_empty());
}

#[test]
fn panic_adapters_report_real_failures_and_do_not_expose_the_payload() {
    let allocator = GrantRecorder::<_, 2>::new(HostSystem);
    let mut left = BitVec::from_elem_in(usize::BITS as usize, false, &allocator);
    let right = BitVec::from_lsb0_bytes_in(&[1], 1, &allocator);
    allocator.inject(GrantFault::Refuse(AllocError::exhausted()));
    let panic = catch_unwind(AssertUnwindSafe(|| {
        left.extend_bits_from(&right, ReservePolicy::exact());
    }))
    .expect_err("renewal is refused");
    assert!(
        panic
            .downcast_ref::<String>()
            .expect("formatted panic")
            .contains("BitVec::extend_bits_from")
    );
    assert_eq!(left.count_ones(), 0);
    assert_eq!(right.len(), 1);
    for ((bytes, bits), cause) in [
        ((&[15][..], 0), "byte-length-mismatch expected=0 actual=1"),
        ((&[253][..], 1), "nonzero-padding"),
    ] {
        let panic = catch_unwind(AssertUnwindSafe(|| {
            BitVec::from_lsb0_bytes_in(bytes, bits, &allocator);
        }))
        .expect_err("invalid portable representation");
        let msg = panic.downcast_ref::<String>().expect("formatted panic");
        assert!(msg.contains("BitVec::from_lsb0_bytes_in"));
        assert!(msg.contains(cause), "{msg}");
    }
    drop((left, right));
    assert_eq!((allocator.live(), allocator.mismatches()), (0, 0));
}

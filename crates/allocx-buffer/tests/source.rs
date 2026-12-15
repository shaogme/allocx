use core::{alloc::Layout, mem::MaybeUninit};

use allocx_buffer::BufferSource;
use allocx_core::AllocRequest;
use allocx_source::{BoundedExtentSource, ExtentOffer, ExtentSource, SourceError};

fn request(size: usize, align: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    }
}

#[test]
fn empty_and_short_slices_fail_without_leasing_storage() {
    let mut empty: [MaybeUninit<u8>; 0] = [];
    let mut empty_source = BufferSource::new(&mut empty);
    assert_eq!(
        empty_source.try_acquire(request(1, 1)).err(),
        Some(SourceError::Exhausted)
    );
    assert!(!empty_source.is_leased());

    let mut short = [const { MaybeUninit::uninit() }; 3];
    let mut source = BufferSource::new(&mut short);
    assert_eq!(
        source.try_acquire(request(8, 1)).err(),
        Some(SourceError::Exhausted)
    );
    assert!(!source.is_leased());
    assert_eq!(source.capacity(), 3);
    assert!(source.try_acquire(request(2, 1)).is_ok());
}

#[test]
fn lease_is_exclusive_aligned_and_reusable_after_exact_return() {
    let mut storage = [const { MaybeUninit::uninit() }; 160];
    let bytes = match storage.get_mut(1..) {
        Some(bytes) => bytes,
        None => panic!("the test slice must have an offset suffix"),
    };
    let mut source = BufferSource::new(bytes);
    let r = request(24, 64);
    let bound = source.max_extent_len(r).expect("aligned remainder");
    let offer = ExtentOffer::prepare(&mut source, r).expect("no effect");
    assert_eq!(offer.max_len(), bound);
    let extent = match offer.take() {
        Ok(extent) => extent,
        Err(_) => panic!("the aligned request must fit"),
    };
    assert_eq!(extent.base().as_ptr().align_offset(64), 0);
    assert!(extent.len() >= 24);
    assert_eq!(extent.len(), bound);
    assert_eq!(source.max_extent_len(r), Err(SourceError::Exhausted));
    assert_eq!(
        source.try_acquire(request(1, 1)).err(),
        Some(SourceError::Exhausted)
    );
    assert!(source.is_leased());

    // SAFETY: This is the exact unique extent returned by this still-live source.
    unsafe { source.release_extent(extent) };
    assert!(!source.is_leased());
    assert!(source.try_acquire(request(24, 64)).is_ok());
}

#[test]
fn failed_alignment_request_does_not_poison_a_later_request() {
    #[repr(align(64))]
    struct Storage([MaybeUninit<u8>; 18]);

    let mut storage = Storage([const { MaybeUninit::uninit() }; 18]);
    let bytes = match storage.0.get_mut(1..) {
        Some(bytes) => bytes,
        None => panic!("the test slice must have an offset suffix"),
    };
    let mut source = BufferSource::new(bytes);
    let before = source.capacity();
    let _ = source.try_acquire(request(16, 64));
    assert!(!source.is_leased());
    assert_eq!(source.capacity(), before);
    assert!(source.try_acquire(request(8, 1)).is_ok());
}
